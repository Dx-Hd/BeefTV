package team

import (
	"encoding/json"
	"fmt"
	"math"
	"reflect"
	"sort"
	"strings"
	"time"
	"unicode/utf16"

	"infinite-canvas/backend/internal/artcritique"
)

type artCritiqueVerifiedCandidate struct {
	ID                string   `json:"id"`
	CheckID           string   `json:"checkId"`
	Kind              string   `json:"kind"`
	Category          string   `json:"category"`
	Title             string   `json:"title"`
	Observation       string   `json:"observation"`
	Reason            string   `json:"reason"`
	Evidence          []string `json:"evidence"`
	Severity          float64  `json:"severity"`
	Confidence        float64  `json:"confidence"`
	TargetDescription string   `json:"targetDescription"`
	Reviewer          string   `json:"reviewer"`
}

func artCritiqueSameJSON(left, right json.RawMessage) bool {
	a, err := artCritiqueValue(left)
	if err != nil {
		return false
	}
	b, err := artCritiqueValue(right)
	return err == nil && reflect.DeepEqual(a, b)
}

func artCritiqueBoundedText(value string, limit int) bool {
	return value == strings.TrimSpace(value) && len(utf16.Encode([]rune(value))) <= limit
}

func artCritiqueCleanText(value string, limit int) bool {
	return value != "" && artCritiqueBoundedText(value, limit)
}

func artCritiqueValidScene(raw json.RawMessage) bool {
	if _, ok := artCritiqueJSONFields(raw, "imageType", "style", "subjects", "intendedFocus", "compositionType", "lightingType", "mood", "estimatedIntent", "sceneDepth"); !ok {
		return false
	}
	var scene struct {
		ImageType       string            `json:"imageType"`
		Style           []string          `json:"style"`
		Subjects        []json.RawMessage `json:"subjects"`
		IntendedFocus   *string           `json:"intendedFocus"`
		CompositionType []string          `json:"compositionType"`
		LightingType    []string          `json:"lightingType"`
		Mood            *string           `json:"mood"`
		EstimatedIntent *string           `json:"estimatedIntent"`
		SceneDepth      string            `json:"sceneDepth"`
	}
	if json.Unmarshal(raw, &scene) != nil || scene.Style == nil || scene.Subjects == nil || scene.CompositionType == nil || scene.LightingType == nil || scene.IntendedFocus == nil || scene.Mood == nil || scene.EstimatedIntent == nil || len(scene.Subjects) > 8 || !artCritiqueBoundedText(*scene.IntendedFocus, 300) || !artCritiqueBoundedText(*scene.Mood, 180) || !artCritiqueBoundedText(*scene.EstimatedIntent, 300) {
		return false
	}
	if !map[string]bool{"portrait": true, "landscape": true, "product": true, "illustration": true, "concept-art": true, "architecture": true, "still-life": true, "other": true}[scene.ImageType] || !map[string]bool{"flat": true, "shallow": true, "medium": true, "deep": true}[scene.SceneDepth] {
		return false
	}
	for _, values := range [][]string{scene.Style, scene.CompositionType, scene.LightingType} {
		if len(values) > 8 {
			return false
		}
		for _, value := range values {
			if !artCritiqueCleanText(value, 100) {
				return false
			}
		}
	}
	for _, rawSubject := range scene.Subjects {
		if _, ok := artCritiqueJSONFields(rawSubject, "id", "description", "importance"); !ok {
			return false
		}
		var subject struct {
			ID          *string `json:"id"`
			Description *string `json:"description"`
			Importance  string  `json:"importance"`
		}
		if json.Unmarshal(rawSubject, &subject) != nil || subject.ID == nil || subject.Description == nil || !artCritiqueBoundedText(*subject.ID, 80) || !artCritiqueBoundedText(*subject.Description, 240) || (subject.Importance != "primary" && subject.Importance != "secondary" && subject.Importance != "background") {
			return false
		}
	}
	return true
}

func artCritiqueUniqueID(value string, used map[string]bool) string {
	candidate := value
	for suffix := 2; used[candidate]; suffix++ {
		candidate = fmt.Sprintf("%s-%d", value, suffix)
	}
	used[candidate] = true
	return candidate
}

func artCritiqueCandidatesOrdered(payloads map[string]json.RawMessage, imageType string) ([]artCritiqueVerifiedCandidate, map[string]artCritiqueVerifiedCandidate, error) {
	checks := map[string]string{
		"subject-placement": "composition", "visual-balance": "composition", "negative-space": "composition", "visual-flow": "composition", "composition-pattern": "composition", "crop-and-depth": "composition",
		"palette": "color", "temperature": "color", "value-and-saturation": "color", "color-separation": "color",
		"light-direction": "lighting", "exposure": "lighting", "volume": "lighting", "subject-separation": "lighting",
		"human-proportion": "proportion", "object-scale": "proportion", "perspective": "proportion", "detail-consistency": "proportion",
	}
	ordered := []artCritiqueVerifiedCandidate{}
	result := map[string]artCritiqueVerifiedCandidate{}
	globalIDs := map[string]bool{}
	for _, reviewer := range []struct{ Stage, Category, Name string }{{"review_art_composition", "composition", "composition"}, {"review_art_color", "color", "color"}, {"review_art_lighting", "lighting", "lighting"}, {"review_art_structure", "proportion", "structure"}} {
		var output struct {
			Candidates []json.RawMessage `json:"candidates"`
		}
		if json.Unmarshal(payloads[reviewer.Stage], &output) != nil || output.Candidates == nil {
			return nil, nil, ErrGenerationReview
		}
		localIDs := map[string]bool{}
		for index, raw := range output.Candidates {
			if index >= 8 {
				break
			}
			var item struct {
				ID                json.RawMessage `json:"id"`
				CheckID           json.RawMessage `json:"checkId"`
				Kind              json.RawMessage `json:"kind"`
				Category          *string         `json:"category"`
				Title             *string         `json:"title"`
				Observation       *string         `json:"observation"`
				Reason            *string         `json:"reason"`
				Evidence          json.RawMessage `json:"evidence"`
				Severity          *float64        `json:"severity"`
				Confidence        *float64        `json:"confidence"`
				TargetDescription *string         `json:"targetDescription"`
			}
			if json.Unmarshal(raw, &item) != nil || item.Category == nil || !map[string]bool{"composition": true, "color": true, "lighting": true, "proportion": true, "other": true}[*item.Category] || item.Title == nil || item.Observation == nil || item.Reason == nil || item.TargetDescription == nil || item.Severity == nil || item.Confidence == nil {
				return nil, nil, ErrGenerationReview
			}
			var candidate artCritiqueVerifiedCandidate
			candidate.Category, candidate.Reviewer = *item.Category, reviewer.Name
			candidate.Title, candidate.Observation, candidate.Reason, candidate.TargetDescription = strings.TrimSpace(*item.Title), strings.TrimSpace(*item.Observation), strings.TrimSpace(*item.Reason), strings.TrimSpace(*item.TargetDescription)
			if !artCritiqueBoundedText(candidate.Title, 180) || !artCritiqueBoundedText(candidate.Observation, 600) || !artCritiqueBoundedText(candidate.Reason, 800) || !artCritiqueBoundedText(candidate.TargetDescription, 300) {
				return nil, nil, ErrGenerationReview
			}
			_ = json.Unmarshal(item.CheckID, &candidate.CheckID)
			candidate.CheckID = strings.TrimSpace(candidate.CheckID)
			if !artCritiqueBoundedText(candidate.CheckID, 80) {
				return nil, nil, ErrGenerationReview
			}
			_ = json.Unmarshal(item.Kind, &candidate.Kind)
			if candidate.Kind != "issue" && candidate.Kind != "option" {
				candidate.Kind = "issue"
			}
			candidate.Evidence = []string{}
			var evidence []json.RawMessage
			if json.Unmarshal(item.Evidence, &evidence) == nil {
				for evidenceIndex, value := range evidence {
					if evidenceIndex >= 4 {
						break
					}
					var text string
					if json.Unmarshal(value, &text) != nil || strings.TrimSpace(text) == "" {
						continue
					}
					text = strings.TrimSpace(text)
					if !artCritiqueBoundedText(text, 300) {
						return nil, nil, ErrGenerationReview
					}
					candidate.Evidence = append(candidate.Evidence, text)
				}
			}
			candidate.Severity = math.Min(1, math.Max(0, *item.Severity))
			candidate.Confidence = math.Min(1, math.Max(0, *item.Confidence))
			threshold := 0.68
			if candidate.CheckID == "human-proportion" {
				threshold = 0.7
			}
			if checks[candidate.CheckID] != candidate.Category || candidate.Category != reviewer.Category || candidate.Title == "" || candidate.Observation == "" || candidate.Reason == "" || candidate.TargetDescription == "" || len(candidate.Evidence) == 0 || candidate.Confidence < threshold {
				continue
			}
			_ = json.Unmarshal(item.ID, &candidate.ID)
			candidate.ID = strings.TrimSpace(candidate.ID)
			if candidate.ID == "" {
				candidate.ID = fmt.Sprintf("candidate-%d", index+1)
			}
			if !artCritiqueBoundedText(candidate.ID, 80) {
				return nil, nil, ErrGenerationReview
			}
			candidate.ID = artCritiqueUniqueID(candidate.ID, localIDs)
			if candidate.CheckID == "human-proportion" && imageType != "portrait" {
				continue
			}
			candidate.ID = artCritiqueUniqueID(candidate.ID, globalIDs)
			ordered = append(ordered, candidate)
			result[candidate.ID] = candidate
		}
	}
	return ordered, result, nil
}

func artCritiqueCandidates(payloads map[string]json.RawMessage, imageType string) (map[string]artCritiqueVerifiedCandidate, error) {
	_, result, err := artCritiqueCandidatesOrdered(payloads, imageType)
	return result, err
}

func artCritiqueValidSuggestion(raw json.RawMessage) bool {
	if _, ok := artCritiqueJSONFields(raw, "goal", "actions", "preserve", "expectedEffect"); !ok {
		return false
	}
	var suggestion struct {
		Goal           *string  `json:"goal"`
		Actions        []string `json:"actions"`
		Preserve       []string `json:"preserve"`
		ExpectedEffect *string  `json:"expectedEffect"`
	}
	if json.Unmarshal(raw, &suggestion) != nil || suggestion.Goal == nil || suggestion.ExpectedEffect == nil || suggestion.Actions == nil || suggestion.Preserve == nil || len(suggestion.Actions) > 6 || len(suggestion.Preserve) > 6 || !artCritiqueBoundedText(*suggestion.Goal, 500) || !artCritiqueBoundedText(*suggestion.ExpectedEffect, 500) {
		return false
	}
	for _, group := range [][]string{suggestion.Actions, suggestion.Preserve} {
		for _, item := range group {
			if !artCritiqueCleanText(item, 500) {
				return false
			}
		}
	}
	return true
}

func artCritiqueVerifiedOptions(raw json.RawMessage, candidates map[string]artCritiqueVerifiedCandidate) (json.RawMessage, int, error) {
	var options []json.RawMessage
	if json.Unmarshal(raw, &options) != nil || options == nil || len(options) > 4 {
		return nil, 0, ErrGenerationReview
	}
	type optionValue struct {
		fields     map[string]json.RawMessage
		confidence float64
	}
	values := make([]optionValue, 0, len(options))
	used := map[string]bool{}
	for _, rawOption := range options {
		fields, ok := artCritiqueJSONFields(rawOption, "id", "category", "title", "explanation", "confidence", "suggestion", "sourceCandidateIds")
		if !ok {
			return nil, 0, ErrGenerationReview
		}
		var option struct {
			ID, Category, Title, Explanation string
			Confidence                       *float64 `json:"confidence"`
			SourceIDs                        []string `json:"sourceCandidateIds"`
		}
		if json.Unmarshal(rawOption, &option) != nil || !artCritiqueCleanText(option.ID, 80) || used[option.ID] || !artCritiqueCleanText(option.Title, 180) || !artCritiqueCleanText(option.Explanation, 1000) || !artCritiqueValidSuggestion(fields["suggestion"]) || option.Confidence == nil || *option.Confidence < 0.68 || *option.Confidence > 1 || len(option.SourceIDs) < 1 || len(option.SourceIDs) > 8 {
			return nil, 0, ErrGenerationReview
		}
		used[option.ID] = true
		for _, id := range option.SourceIDs {
			candidate, found := candidates[id]
			if !found || candidate.Kind != "option" || candidate.Category != option.Category {
				return nil, 0, ErrGenerationReview
			}
		}
		values = append(values, optionValue{fields: fields, confidence: *option.Confidence})
	}
	sort.SliceStable(values, func(i, j int) bool { return values[i].confidence > values[j].confidence })
	ordered := make([]map[string]json.RawMessage, 0, len(values))
	for _, value := range values {
		ordered = append(ordered, value.fields)
	}
	encoded, err := json.Marshal(ordered)
	return encoded, len(ordered), err
}

func artCritiqueVerifiedTarget(raw json.RawMessage) (string, bool) {
	if _, ok := artCritiqueJSONFields(raw, "type", "points"); !ok {
		return "", false
	}
	var target struct {
		Type   string                   `json:"type"`
		Points []struct{ X, Y float64 } `json:"points"`
	}
	var pointRecords struct {
		Points []json.RawMessage `json:"points"`
	}
	if json.Unmarshal(raw, &target) != nil || json.Unmarshal(raw, &pointRecords) != nil || target.Points == nil || len(target.Points) > 12 {
		return "", false
	}
	for index, point := range target.Points {
		var coordinates struct {
			X *float64 `json:"x"`
			Y *float64 `json:"y"`
		}
		if _, ok := artCritiqueJSONFields(pointRecords.Points[index], "x", "y"); !ok || json.Unmarshal(pointRecords.Points[index], &coordinates) != nil || coordinates.X == nil || coordinates.Y == nil || point.X < 0 || point.X > 1 || point.Y < 0 || point.Y > 1 {
			return "", false
		}
	}
	switch target.Type {
	case "global":
		return "global", len(target.Points) == 0
	case "point", "points":
		return "model", len(target.Points) >= 1
	case "box":
		return "model", len(target.Points) >= 2 && math.Abs(target.Points[0].X-target.Points[1].X) >= 0.025 && math.Abs(target.Points[0].Y-target.Points[1].Y) >= 0.025
	case "polygon":
		if len(target.Points) < 3 {
			return "", false
		}
		area := 0.0
		for index, point := range target.Points {
			next := target.Points[(index+1)%len(target.Points)]
			area += point.X*next.Y - next.X*point.Y
		}
		return "model", math.Abs(area)/2 >= 0.025*0.025
	default:
		return "", false
	}
}

func verifyExtendedArtCritiqueReport(run artcritique.Run, stages []artcritique.Stage, state []byte) error {
	stateFields, ok := artCritiqueJSONFields(state, "schemaVersion", "status", "sourceNodeId", "sourceFingerprint", "lastRunId", "lastRunModel", "analysisStage", "report", "updatedAt")
	if !ok {
		return ErrGenerationReview
	}
	var saved struct{ LastRunModel, AnalysisStage, UpdatedAt string }
	if json.Unmarshal(state, &saved) != nil || saved.LastRunModel != run.ModelKey || saved.AnalysisStage != "completed" {
		return ErrGenerationReview
	}
	if _, err := time.Parse(time.RFC3339Nano, saved.UpdatedAt); err != nil {
		return ErrGenerationReview
	}
	names := []string{"schemaVersion", "rubricVersion", "summary", "strengths", "issues", "sourceFingerprint", "createdAt", "scene"}
	var suppliedReport map[string]json.RawMessage
	if json.Unmarshal(stateFields["report"], &suppliedReport) != nil {
		return ErrGenerationReview
	}
	if _, exists := suppliedReport["options"]; exists {
		names = append(names, "options")
	}
	if len(stages) == 9 {
		names = append(names, "verificationSummary")
	}
	report, ok := artCritiqueJSONFields(stateFields["report"], names...)
	if !ok {
		return ErrGenerationReview
	}
	var metadata struct{ RubricVersion, CreatedAt string }
	if json.Unmarshal(stateFields["report"], &metadata) != nil || metadata.RubricVersion != "2026-08-v1" {
		return ErrGenerationReview
	}
	if _, err := time.Parse(time.RFC3339Nano, metadata.CreatedAt); err != nil {
		return ErrGenerationReview
	}
	payloads := make(map[string]json.RawMessage, len(stages))
	for _, stage := range stages {
		payload, err := artCritiqueResponsePayload(stage)
		if err != nil {
			return err
		}
		payloads[stage.Name] = payload
	}
	var sceneResult struct {
		Scene json.RawMessage `json:"scene"`
	}
	if json.Unmarshal(payloads["analyze_art_scene"], &sceneResult) != nil || !artCritiqueSameJSON(sceneResult.Scene, report["scene"]) {
		return ErrGenerationReview
	}
	var scene struct {
		ImageType string `json:"imageType"`
	}
	if !artCritiqueValidScene(sceneResult.Scene) || json.Unmarshal(sceneResult.Scene, &scene) != nil {
		return ErrGenerationReview
	}
	candidates, err := artCritiqueCandidates(payloads, scene.ImageType)
	if err != nil || len(candidates) == 0 {
		return ErrGenerationReview
	}
	aggregate, ok := artCritiqueJSONFields(payloads["aggregate_art_critique"], "summary", "strengths", "issues", "options")
	if !ok || !artCritiqueSameJSON(aggregate["summary"], report["summary"]) || !artCritiqueSameJSON(aggregate["strengths"], report["strengths"]) {
		return ErrGenerationReview
	}
	var output struct {
		Summary   string            `json:"summary"`
		Strengths []string          `json:"strengths"`
		Issues    []json.RawMessage `json:"issues"`
		Options   []json.RawMessage `json:"options"`
	}
	if json.Unmarshal(payloads["aggregate_art_critique"], &output) != nil || !artCritiqueCleanText(output.Summary, 1600) || output.Strengths == nil || len(output.Strengths) > 8 || output.Issues == nil || output.Options == nil {
		return ErrGenerationReview
	}
	options, count, err := artCritiqueVerifiedOptions(aggregate["options"], candidates)
	if err != nil {
		return err
	}
	if count == 0 {
		if _, exists := report["options"]; exists {
			return ErrGenerationReview
		}
	} else if !artCritiqueSameJSON(options, report["options"]) {
		return ErrGenerationReview
	}
	for _, strength := range output.Strengths {
		if !artCritiqueCleanText(strength, 500) {
			return ErrGenerationReview
		}
	}
	var delivered []json.RawMessage
	if json.Unmarshal(report["issues"], &delivered) != nil || delivered == nil {
		return ErrGenerationReview
	}
	if len(stages) == 6 {
		if len(output.Issues) != 0 || len(delivered) != 0 {
			return ErrGenerationReview
		}
		return nil
	}
	if len(stages) != 9 || len(output.Issues) < 1 || len(output.Issues) > 5 || len(delivered) != len(output.Issues) {
		return ErrGenerationReview
	}
	if len(output.Issues) == 1 {
		return verifySingleArtCritiqueIssue(output.Issues[0], delivered[0], report["verificationSummary"], payloads, candidates)
	}
	return verifyMultipleArtCritiqueIssues(delivered, report["verificationSummary"], payloads, candidates)
}

func verifySingleArtCritiqueIssue(original, delivered, summary json.RawMessage, payloads map[string]json.RawMessage, candidates map[string]artCritiqueVerifiedCandidate) error {
	base := []string{"id", "category", "title", "explanation", "severity", "confidence", "targetDescription", "suggestion", "sourceCandidateIds"}
	issue, ok := artCritiqueJSONFields(original, base...)
	if !ok {
		return ErrGenerationReview
	}
	fields := append(append([]string{}, base...), "target", "targetSource", "groundingConfidence", "verification", "editPrompt")
	result, ok := artCritiqueJSONFields(delivered, fields...)
	if !ok {
		return ErrGenerationReview
	}
	for _, name := range base {
		if !artCritiqueSameJSON(issue[name], result[name]) {
			return ErrGenerationReview
		}
	}
	var item struct {
		ID, Category, Title, Explanation, Severity, TargetDescription string
		Confidence                                                    float64
		SourceCandidateIDs                                            []string `json:"sourceCandidateIds"`
	}
	if json.Unmarshal(original, &item) != nil || !artCritiqueCleanText(item.ID, 80) || !artCritiqueCleanText(item.Title, 180) || !artCritiqueCleanText(item.Explanation, 1000) || !artCritiqueCleanText(item.TargetDescription, 300) || !artCritiqueValidSuggestion(issue["suggestion"]) || (item.Severity != "low" && item.Severity != "medium" && item.Severity != "high") || item.Confidence < 0.68 || item.Confidence > 1 || len(item.SourceCandidateIDs) < 1 || len(item.SourceCandidateIDs) > 8 {
		return ErrGenerationReview
	}
	seen := map[string]bool{}
	for _, id := range item.SourceCandidateIDs {
		candidate, found := candidates[id]
		if !found || seen[id] || candidate.Kind != "issue" || candidate.Category != item.Category {
			return ErrGenerationReview
		}
		seen[id] = true
	}
	var grounding struct {
		Targets []struct {
			IssueID    string          `json:"issueId"`
			Target     json.RawMessage `json:"target"`
			Confidence *float64        `json:"groundingConfidence"`
		} `json:"targets"`
	}
	if json.Unmarshal(payloads["ground_art_critique_issues"], &grounding) != nil || len(grounding.Targets) != 1 || grounding.Targets[0].IssueID != item.ID || grounding.Targets[0].Confidence == nil || *grounding.Targets[0].Confidence < 0 || *grounding.Targets[0].Confidence > 1 {
		return ErrGenerationReview
	}
	target := grounding.Targets[0]
	source, valid := artCritiqueVerifiedTarget(target.Target)
	var deliveredSource string
	var deliveredConfidence *float64
	if !valid || (source == "model" && *target.Confidence < 0.65) || !artCritiqueSameJSON(target.Target, result["target"]) || json.Unmarshal(result["targetSource"], &deliveredSource) != nil || deliveredSource != source || json.Unmarshal(result["groundingConfidence"], &deliveredConfidence) != nil || deliveredConfidence == nil || *deliveredConfidence != *target.Confidence {
		return ErrGenerationReview
	}
	var verification struct {
		Decisions []struct {
			IssueID    string   `json:"issueId"`
			Verdict    string   `json:"verdict"`
			Confidence *float64 `json:"confidence"`
			Reason     string   `json:"reason"`
		} `json:"decisions"`
	}
	if json.Unmarshal(payloads["verify_art_critique"], &verification) != nil || len(verification.Decisions) != 1 {
		return ErrGenerationReview
	}
	decision := verification.Decisions[0]
	if decision.IssueID != item.ID || (decision.Verdict != "confirmed" && decision.Verdict != "uncertain") || decision.Confidence == nil || *decision.Confidence < 0 || *decision.Confidence > 1 || !artCritiqueCleanText(decision.Reason, 500) {
		return ErrGenerationReview
	}
	expectedVerification, _ := json.Marshal(map[string]any{"verdict": decision.Verdict, "confidence": *decision.Confidence, "reason": decision.Reason})
	expectedSummary, _ := json.Marshal(map[string]int{"checked": 1, "confirmed": boolInt(decision.Verdict == "confirmed"), "uncertain": boolInt(decision.Verdict == "uncertain"), "rejected": 0})
	if !artCritiqueSameJSON(expectedVerification, result["verification"]) || !artCritiqueSameJSON(expectedSummary, summary) {
		return ErrGenerationReview
	}
	var edits struct {
		Prompts []struct{ IssueID, EditPrompt string } `json:"prompts"`
	}
	var editPrompt string
	if json.Unmarshal(payloads["generate_art_edit_prompts"], &edits) != nil || len(edits.Prompts) != 1 || edits.Prompts[0].IssueID != item.ID || !artCritiqueCleanText(edits.Prompts[0].EditPrompt, 2400) || json.Unmarshal(result["editPrompt"], &editPrompt) != nil || editPrompt != edits.Prompts[0].EditPrompt {
		return ErrGenerationReview
	}
	return nil
}

func verifyMultipleArtCritiqueIssues(delivered []json.RawMessage, summary json.RawMessage, payloads map[string]json.RawMessage, candidates map[string]artCritiqueVerifiedCandidate) error {
	issues, err := artCritiqueContextIssues(payloads, candidates)
	if err != nil || len(issues) != len(delivered) {
		return ErrGenerationReview
	}
	if err := artCritiqueContextGround(issues, payloads["ground_art_critique_issues"]); err != nil {
		return err
	}
	byID := make(map[string]int, len(issues))
	for index, issue := range issues {
		byID[issue.id] = index
	}
	var verification struct {
		Decisions []struct {
			IssueID    string   `json:"issueId"`
			Verdict    string   `json:"verdict"`
			Confidence *float64 `json:"confidence"`
			Reason     string   `json:"reason"`
		} `json:"decisions"`
	}
	if json.Unmarshal(payloads["verify_art_critique"], &verification) != nil || len(verification.Decisions) != len(issues) {
		return ErrGenerationReview
	}
	counts := map[string]int{"checked": len(issues), "confirmed": 0, "uncertain": 0, "rejected": 0}
	seen := map[string]bool{}
	for _, decision := range verification.Decisions {
		index, found := byID[decision.IssueID]
		if !found || seen[decision.IssueID] || (decision.Verdict != "confirmed" && decision.Verdict != "uncertain") || decision.Confidence == nil || *decision.Confidence < 0 || *decision.Confidence > 1 || !artCritiqueCleanText(decision.Reason, 500) {
			return ErrGenerationReview
		}
		seen[decision.IssueID] = true
		counts[decision.Verdict]++
		issues[index].fields["verification"], _ = json.Marshal(map[string]any{"verdict": decision.Verdict, "confidence": *decision.Confidence, "reason": decision.Reason})
	}
	expectedSummary, _ := json.Marshal(counts)
	if !artCritiqueSameJSON(expectedSummary, summary) {
		return ErrGenerationReview
	}
	var edits struct {
		Prompts []struct {
			IssueID    string `json:"issueId"`
			EditPrompt string `json:"editPrompt"`
		} `json:"prompts"`
	}
	if json.Unmarshal(payloads["generate_art_edit_prompts"], &edits) != nil || len(edits.Prompts) != len(issues) {
		return ErrGenerationReview
	}
	seen = map[string]bool{}
	for _, edit := range edits.Prompts {
		index, found := byID[edit.IssueID]
		if !found || seen[edit.IssueID] || !artCritiqueCleanText(edit.EditPrompt, 2400) {
			return ErrGenerationReview
		}
		seen[edit.IssueID] = true
		issues[index].fields["editPrompt"], _ = json.Marshal(edit.EditPrompt)
	}
	values := make([]map[string]json.RawMessage, 0, len(issues))
	for _, issue := range issues {
		values = append(values, issue.fields)
	}
	expected, err := json.Marshal(values)
	if err != nil {
		return err
	}
	actual, err := json.Marshal(delivered)
	if err != nil || !artCritiqueSameJSON(expected, actual) {
		return ErrGenerationReview
	}
	return nil
}

func boolInt(value bool) int {
	if value {
		return 1
	}
	return 0
}
