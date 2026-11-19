package team

import (
	"encoding/json"
	"fmt"
	"sort"
	"strings"

	"infinite-canvas/backend/internal/artcritique"
	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

const artCritiqueEmptyScene = `{"imageType":"other","style":[],"subjects":[],"intendedFocus":"未确定","compositionType":[],"lightingType":[],"mood":"未确定","estimatedIntent":"未确定","sceneDepth":"medium"}`

func artCritiqueSourceTitle(document []byte, sourceID string) (string, error) {
	var doc struct {
		Nodes []struct {
			ID    string `json:"id"`
			Title string `json:"title"`
		} `json:"nodes"`
	}
	if json.Unmarshal(document, &doc) != nil {
		return "", ErrGenerationChanged
	}
	for _, node := range doc.Nodes {
		if node.ID == sourceID {
			if node.Title == "" {
				return "未命名图片", nil
			}
			return node.Title, nil
		}
	}
	return "", ErrGenerationChanged
}

func artCritiqueContextParts(text, prefix, marker string) (json.RawMessage, json.RawMessage, bool) {
	if !strings.HasPrefix(text, prefix) {
		return nil, nil, false
	}
	parts := strings.SplitN(strings.TrimPrefix(text, prefix), marker, 2)
	if len(parts) != 2 || !json.Valid([]byte(parts[0])) || !json.Valid([]byte(parts[1])) {
		return nil, nil, false
	}
	return json.RawMessage(parts[0]), json.RawMessage(parts[1]), true
}

func artCritiquePriorPayloads(tx *gorm.DB, member model.TeamMember, request ArtCritiqueStageRequest, index int, status string) (map[string]json.RawMessage, error) {
	var run artcritique.Run
	if tx.Where("team_id = ? AND member_id = ? AND client_run_id = ? AND status = ?", member.TeamID, member.ID, artCritiqueRunID(request.OperationID, request.Stage), status).First(&run).Error != nil || run.CanvasID != request.CanvasID || run.CanvasRevision != request.CanvasRevision || run.NodeID != request.NodeID || run.SourceNodeID != request.SourceNodeID || run.ModelKey != request.ModelKey {
		return nil, ErrGenerationReview
	}
	var stages []artcritique.Stage
	if err := tx.Where("team_id = ? AND run_id = ? AND name IN ?", run.TeamID, run.ID, artCritiqueStageOrder[:index]).Find(&stages).Error; err != nil {
		return nil, err
	}
	if len(stages) != index {
		return nil, ErrGenerationReview
	}
	payloads := make(map[string]json.RawMessage, index)
	for _, stage := range stages {
		if stage.State != "received" || payloads[stage.Name] != nil {
			return nil, ErrGenerationReview
		}
		if _, err := artCritiqueReceipt(tx, run, stage); err != nil {
			return nil, err
		}
		payload, err := artCritiqueResponsePayload(stage)
		if err != nil {
			return nil, err
		}
		payloads[stage.Name] = payload
	}
	for _, name := range artCritiqueStageOrder[:index] {
		if payloads[name] == nil {
			return nil, ErrGenerationReview
		}
	}
	return payloads, nil
}

func artCritiqueContextCandidates(payloads map[string]json.RawMessage, imageType string) (json.RawMessage, map[string]artCritiqueVerifiedCandidate, error) {
	ordered, verified, err := artCritiqueCandidatesOrdered(payloads, imageType)
	if err != nil || len(ordered) == 0 {
		return nil, nil, ErrGenerationReview
	}
	encoded, err := json.Marshal(ordered)
	return encoded, verified, err
}

type artCritiqueContextIssueValue struct {
	fields    map[string]json.RawMessage
	id        string
	category  string
	sourceIDs []string
	topic     string
	score     float64
}

func artCritiqueIssueTopic(title, explanation, description string) string {
	text := strings.ToLower(title + " " + explanation + " " + description)
	contains := func(words ...string) bool {
		for _, word := range words {
			if strings.Contains(text, word) {
				return true
			}
		}
		return false
	}
	subject := contains("主体", "人物", "女性", "脸", "面部", "人像", "subject", "person", "face")
	lighting := contains("受光", "暗部", "阴影", "亮度", "曝光", "轮廓光", "分离", "融入背景", "冷影", "lighting", "shadow")
	foreground := contains("前景", "近景", "背影", "foreground")
	focus := contains("焦点", "动线", "注意力", "视觉阅读", "视觉重量", "压过", "抢走", "focus", "attention")
	saturated := contains("高饱和", "饱和度", "亮点", "光点", "霓虹", "色彩焦点", "saturation", "highlight", "hotspot")
	space := contains("留白", "拥挤", "切线", "裁切", "边缘", "间距", "轮廓贴近", "negative space", "crop")
	switch {
	case subject && lighting:
		return "subject-lighting"
	case foreground && focus:
		return "foreground-focus"
	case saturated && focus:
		return "saturated-focus"
	case subject && space:
		return "subject-space"
	default:
		return ""
	}
}

func artCritiqueContextIssues(payloads map[string]json.RawMessage, candidates map[string]artCritiqueVerifiedCandidate) ([]artCritiqueContextIssueValue, error) {
	var aggregate struct {
		Issues  []json.RawMessage `json:"issues"`
		Options []json.RawMessage `json:"options"`
	}
	if json.Unmarshal(payloads["aggregate_art_critique"], &aggregate) != nil || len(aggregate.Issues) < 1 || len(aggregate.Issues) > 5 || aggregate.Options == nil {
		return nil, ErrGenerationReview
	}
	options, err := json.Marshal(aggregate.Options)
	if err != nil {
		return nil, err
	}
	if _, _, err := artCritiqueVerifiedOptions(options, candidates); err != nil {
		return nil, err
	}
	base := []string{"id", "category", "title", "explanation", "severity", "confidence", "targetDescription", "suggestion", "sourceCandidateIds"}
	items := make([]artCritiqueContextIssueValue, 0, len(aggregate.Issues))
	ids := map[string]bool{}
	for _, raw := range aggregate.Issues {
		fields, ok := artCritiqueJSONFields(raw, base...)
		if !ok {
			return nil, ErrGenerationReview
		}
		var item struct {
			ID, Category, Title, Explanation, Severity, TargetDescription string
			Confidence                                                    float64
			SourceIDs                                                     []string `json:"sourceCandidateIds"`
		}
		if json.Unmarshal(raw, &item) != nil || !artCritiqueCleanText(item.ID, 80) || !artCritiqueCleanText(item.Title, 180) || !artCritiqueCleanText(item.Explanation, 1000) || !artCritiqueCleanText(item.TargetDescription, 300) || !artCritiqueValidSuggestion(fields["suggestion"]) || item.Confidence < 0.68 || item.Confidence > 1 || len(item.SourceIDs) < 1 || len(item.SourceIDs) > 8 || ids[item.ID] {
			return nil, ErrGenerationReview
		}
		weight := map[string]float64{"high": 3, "medium": 2, "low": 1}[item.Severity]
		if weight == 0 {
			return nil, ErrGenerationReview
		}
		ids[item.ID] = true
		seen := map[string]bool{}
		for _, id := range item.SourceIDs {
			candidate, found := candidates[id]
			if !found || seen[id] || candidate.Kind != "issue" || candidate.Category != item.Category {
				return nil, ErrGenerationReview
			}
			seen[id] = true
		}
		topic := artCritiqueIssueTopic(item.Title, item.Explanation, item.TargetDescription)
		for _, previous := range items {
			if previous.category != item.Category {
				continue
			}
			if topic != "" && topic == previous.topic {
				return nil, ErrGenerationReview
			}
			for _, id := range previous.sourceIDs {
				if seen[id] {
					return nil, ErrGenerationReview
				}
			}
		}
		fields["target"] = json.RawMessage(`{"type":"global","points":[]}`)
		fields["targetSource"] = json.RawMessage(`"global"`)
		items = append(items, artCritiqueContextIssueValue{fields: fields, id: item.ID, category: item.Category, sourceIDs: item.SourceIDs, topic: topic, score: weight*0.7 + item.Confidence*0.3})
	}
	sort.SliceStable(items, func(i, j int) bool { return items[i].score > items[j].score })
	return items, nil
}

func artCritiqueContextGround(items []artCritiqueContextIssueValue, payload json.RawMessage) error {
	var output struct {
		Targets []struct {
			IssueID    string          `json:"issueId"`
			Target     json.RawMessage `json:"target"`
			Confidence *float64        `json:"groundingConfidence"`
		} `json:"targets"`
	}
	if json.Unmarshal(payload, &output) != nil || len(output.Targets) != len(items) {
		return ErrGenerationReview
	}
	byID := make(map[string]int, len(items))
	for index, item := range items {
		byID[item.id] = index
	}
	seen := map[string]bool{}
	for _, target := range output.Targets {
		index, found := byID[target.IssueID]
		if !found || seen[target.IssueID] || target.Confidence == nil || *target.Confidence < 0 || *target.Confidence > 1 {
			return ErrGenerationReview
		}
		seen[target.IssueID] = true
		source, ok := artCritiqueVerifiedTarget(target.Target)
		if !ok || (source == "model" && *target.Confidence < 0.65) {
			return ErrGenerationReview
		}
		items[index].fields["target"] = target.Target
		items[index].fields["targetSource"], _ = json.Marshal(source)
		items[index].fields["groundingConfidence"], _ = json.Marshal(*target.Confidence)
	}
	return nil
}

func verifyArtCritiqueStoredRequests(tx *gorm.DB, run artcritique.Run, stages []artcritique.Stage, document []byte, status string) error {
	member := model.TeamMember{ID: run.MemberID, TeamID: run.TeamID}
	for _, stage := range stages {
		var request ArtCritiqueStageRequest
		if json.Unmarshal([]byte(stage.RequestJSON), &request) != nil || !validArtCritiqueRequest(request) || !validArtCritiqueContract(request) {
			return ErrGenerationReview
		}
		storedRun, storedStage, err := artCritiqueStoredStage(tx, member, request)
		if err != nil || storedRun.ID != run.ID || storedStage.ID != stage.ID {
			return ErrGenerationReview
		}
		if err := validateArtCritiquePrompt(tx, member, request, document, status); err != nil {
			return err
		}
	}
	return nil
}

func validateArtCritiquePrompt(tx *gorm.DB, member model.TeamMember, request ArtCritiqueStageRequest, document []byte, status string) error {
	title, err := artCritiqueSourceTitle(document, request.SourceNodeID)
	if err != nil {
		return err
	}
	if request.Stage == artCritiqueStageOrder[0] {
		if request.Text != "请理解这张图片的场景上下文，不要寻找缺陷。图片名称："+title {
			return ErrInvalid
		}
		return nil
	}
	index := -1
	for position, name := range artCritiqueStageOrder {
		if request.Stage == name {
			index = position
			break
		}
	}
	if index > 0 && index < 5 {
		expected := "请只检查你负责的维度。图片名称：" + title + "\n\n场景上下文（只作为参考，不要盲从）：\n\n" + artCritiqueEmptyScene
		if request.Text != expected {
			return ErrInvalid
		}
		return nil
	}
	if index < 5 {
		return ErrInvalid
	}
	payloads, err := artCritiquePriorPayloads(tx, member, request, index, status)
	if err != nil {
		return err
	}
	var sceneOutput struct {
		Scene json.RawMessage `json:"scene"`
	}
	var scene struct {
		ImageType string `json:"imageType"`
	}
	if json.Unmarshal(payloads["analyze_art_scene"], &sceneOutput) != nil || !artCritiqueValidScene(sceneOutput.Scene) || json.Unmarshal(sceneOutput.Scene, &scene) != nil {
		return ErrGenerationReview
	}
	candidatesJSON, candidates, err := artCritiqueContextCandidates(payloads, scene.ImageType)
	if err != nil {
		return err
	}
	var prefix, marker string
	var expected json.RawMessage
	switch index {
	case 5:
		prefix = "请聚合这张图片的批改结果。图片名称：" + title
		marker = "\n\nReviewer 候选：\n\n"
		expected = candidatesJSON
	case 6, 7, 8:
		issues, err := artCritiqueContextIssues(payloads, candidates)
		if err != nil {
			return err
		}
		if index >= 7 {
			if err := artCritiqueContextGround(issues, payloads["ground_art_critique_issues"]); err != nil {
				return err
			}
		}
		values := make([]map[string]json.RawMessage, 0, len(issues))
		for _, issue := range issues {
			values = append(values, issue.fields)
		}
		expected, err = json.Marshal(values)
		if err != nil {
			return err
		}
		switch index {
		case 6:
			prefix, marker = "请定位这张图片中的已有批改问题。图片名称："+title, "\n\n已有问题（只能处理这些）：\n\n"
		case 7:
			prefix, marker = "请复核这张图片的批改结果。图片名称："+title, "\n\n待复核问题：\n\n"
		case 8:
			prefix, marker = "请为以下已定位的批改问题生成局部编辑提示词。图片名称："+title, "\n\n问题与已定位区域（只能处理这些问题）：\n\n"
		}
	default:
		return ErrInvalid
	}
	sceneText, provided, ok := artCritiqueContextParts(request.Text, prefix+"\n\n场景上下文：\n\n", marker)
	if !ok || !artCritiqueSameJSON(sceneText, sceneOutput.Scene) || !artCritiqueSameJSON(provided, expected) {
		return fmt.Errorf("%w：批改阶段上下文与原模型结果不一致", ErrGenerationReview)
	}
	return nil
}
