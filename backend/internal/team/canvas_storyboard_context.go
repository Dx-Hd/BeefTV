package team

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"regexp"
	"strconv"
	"strings"

	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/prompts"
)

type storyboardCanvas struct {
	Revision    int64                  `json:"revision"`
	Nodes       []storyboardCanvasNode `json:"nodes"`
	Connections []struct {
		From string `json:"fromNodeId"`
		To   string `json:"toNodeId"`
	} `json:"connections"`
}

type storyboardCanvasNode struct {
	ID       string         `json:"id"`
	Type     string         `json:"type"`
	Title    string         `json:"title"`
	Metadata map[string]any `json:"metadata"`
}

type storyboardContext struct {
	Prompt            string
	ContextHash       string
	RowsHash          string
	Rows              int
	ShotCount         int
	ShotDuration      int
	ConnectedAssetIDs map[string]bool
}

var storyboardMention = regexp.MustCompile(`@\[(node|asset|skill):([^\]]+)\]|@(文本|图片|视频|音频|角色|绘图|技能)\s*([0-9]+)`)
var unsupportedStoryboardMention = regexp.MustCompile(`@(图片|视频|音频|角色|绘图|技能)\s*[0-9]+`)

func storyboardDigest(value any) (string, error) {
	encoded, err := json.Marshal(value)
	if err != nil {
		return "", err
	}
	sum := sha256.Sum256(encoded)
	return hex.EncodeToString(sum[:]), nil
}

func storyboardString(value any) string {
	result, _ := value.(string)
	return strings.TrimSpace(result)
}

func storyboardText(meta map[string]any, keys ...string) string {
	for _, key := range keys {
		if value := storyboardString(meta[key]); value != "" {
			return value
		}
	}
	return ""
}

func storyboardConnectedKind(node storyboardCanvasNode) string {
	if storyboardString(node.Metadata["workflowKind"]) == "character" && storyboardString(node.Metadata["characterAssetId"]) != "" {
		return "character"
	}
	switch node.Type {
	case "text":
		if storyboardText(node.Metadata, "content", "prompt") != "" {
			return "text"
		}
	case "markdown", "svg", "html", "panorama":
		if storyboardText(node.Metadata, "content") != "" {
			return "text"
		}
	case "image", "video":
		if storyboardText(node.Metadata, "content", "storageKey") != "" {
			return node.Type
		}
	case "audio":
		if storyboardText(node.Metadata, "content") != "" {
			return node.Type
		}
	case "drawing":
		if storyboardText(node.Metadata, "drawingId") != "" {
			return node.Type
		}
	case "skill":
		if node.Metadata["skillSnapshot"] != nil || storyboardText(node.Metadata, "content") != "" {
			return "skill"
		}
	case "media-conversion", "color-grade":
		return "unsupported"
	}
	return ""
}

func buildTeamStoryboardContextWithSkills(raw json.RawMessage, canvasID, nodeID, modelKey string, resolve storyboardReferenceResolver, resolveSkills storyboardSkillResolver, nodeResolvers ...storyboardNodeReferenceResolver) (storyboardContext, error) {
	var document storyboardCanvas
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.UseNumber()
	if decoder.Decode(&document) != nil || document.Revision < 1 || len(document.Nodes) > 10000 || len(document.Connections) > 50000 {
		return storyboardContext{}, ErrInvalid
	}
	nodes := make(map[string]storyboardCanvasNode, len(document.Nodes))
	for _, node := range document.Nodes {
		if node.ID == "" || nodes[node.ID].ID != "" {
			return storyboardContext{}, ErrInvalid
		}
		nodes[node.ID] = node
	}
	script, ok := nodes[nodeID]
	if !ok || script.Type != "script" || script.Metadata == nil || strings.TrimSpace(canvasID) == "" || strings.TrimSpace(modelKey) == "" {
		return storyboardContext{}, ErrGenerationMode
	}
	if configured := storyboardString(script.Metadata["model"]); configured != "" && configured != modelKey {
		return storyboardContext{}, ErrGenerationChanged
	}
	for _, key := range []string{"providerOptions", "textOptions", "systemPrompt", "skillSnapshot", "agentRequests", "referenceImages", "referenceVideos", "referenceAudios", "promptTemplateOperation"} {
		if script.Metadata[key] != nil {
			return storyboardContext{}, kernel.BadAuthRequest("当前分镜高级参数暂不支持团队积分生成")
		}
	}
	for _, key := range []string{"skillIds", "skillVersions", "skillFiles", "references"} {
		if value := script.Metadata[key]; value != nil {
			list, ok := value.([]any)
			if !ok || len(list) > 0 {
				return storyboardContext{}, kernel.BadAuthRequest("素材和技能引用暂不支持团队分镜生成")
			}
		}
	}
	prompt := storyboardText(script.Metadata, "composerContent", "prompt")
	if prompt == "" || len(prompt) > 256*1024 {
		return storyboardContext{}, kernel.BadAuthRequest("请填写有效的分镜剧情内容")
	}
	count := storyboardText(script.Metadata, "storyboardShotCount")
	if count == "" {
		count = "auto"
	}
	if count != "auto" {
		value, err := strconv.Atoi(count)
		if err != nil || value < 1 || value > 10 || strconv.Itoa(value) != count {
			return storyboardContext{}, ErrInvalid
		}
	}
	duration := storyboardText(script.Metadata, "storyboardShotDuration")
	if duration == "" {
		duration = "auto"
	}
	if duration != "auto" && duration != "5" && duration != "10" && duration != "15" && duration != "30" {
		return storyboardContext{}, ErrInvalid
	}
	var style map[string]any
	var styleProfile map[string]any
	characters := make([]map[string]any, 0)
	assets := make([]map[string]any, 0)
	for _, node := range document.Nodes {
		meta := node.Metadata
		if storyboardString(meta["workflowKind"]) == "styleboard" && style == nil {
			style = map[string]any{"id": node.ID, "title": node.Title, "presetId": storyboardString(meta["stylePresetId"]), "prompt": storyboardText(meta, "content", "prompt")}
			if profile := storyboardString(meta["styleProfileJson"]); profile != "" {
				profileHash, err := storyboardDigest(profile)
				if err != nil {
					return storyboardContext{}, err
				}
				var details prompts.StyleProfileDocument
				if json.Unmarshal([]byte(profile), &details) != nil {
					return storyboardContext{}, kernel.BadAuthRequest("项目画风详情无效，请重新设置画风")
				}
				style["profileHash"] = profileHash
				styleProfile = map[string]any{"description": details.Description, "tags": details.Tags, "prompt": details.Prompt, "negativePrompt": details.NegativePrompt, "selection": details.Selection}
			}
		}
		if storyboardString(meta["workflowKind"]) == "character" && storyboardString(meta["characterAssetId"]) != "" {
			if len(nodeResolvers) == 0 || nodeResolvers[0] == nil {
				return storyboardContext{}, kernel.BadAuthRequest("无法确认团队角色版本")
			}
			if _, err := nodeResolvers[0](node, "character"); err != nil {
				return storyboardContext{}, err
			}
			assetID, versionID := storyboardString(meta["characterAssetId"]), storyboardString(meta["characterVersionId"])
			name := storyboardText(meta, "characterName")
			if name == "" {
				name = strings.TrimSpace(node.Title)
			}
			if versionID == "" || name == "" {
				return storyboardContext{}, kernel.BadAuthRequest("角色版本尚未同步，请刷新后再生成分镜")
			}
			definition := meta["characterDefinition"]
			if definition == nil {
				definition = map[string]any{"prompt": storyboardString(meta["characterPrompt"])}
			}
			characters = append(characters, map[string]any{"assetId": assetID, "versionId": versionID, "name": name, "definition": definition})
		}
		kind := node.Type
		if storyboardString(meta["workflowKind"]) == "character" && storyboardString(meta["characterAssetId"]) != "" && storyboardString(meta["characterVersionId"]) != "" {
			kind = "character"
		} else if kind == "drawing" {
			kind = "image"
		}
		workflow := storyboardString(meta["workflowKind"])
		if len(assets) >= 60 || (kind != "image" && kind != "video" && kind != "audio" && kind != "character") || workflow == "shot" || workflow == "action_board" || workflow == "final" {
			continue
		}
		if kind != "character" && storyboardString(meta["content"]) == "" && storyboardString(meta["storageKey"]) == "" && storyboardString(meta["assetId"]) == "" {
			continue
		}
		mediaHash, err := storyboardDigest([]any{meta["storageKey"], meta["content"], meta["assetId"], meta["drawingId"], meta["drawingRevision"], meta["characterVersionId"]})
		if err != nil {
			return storyboardContext{}, err
		}
		assets = append(assets, map[string]any{"id": node.ID, "title": node.Title, "type": kind, "category": meta["assetCategory"], "tags": meta["assetTags"], "prompt": storyboardText(meta, "prompt", "workflowDescription", "characterPrompt"), "characterAssetId": meta["characterAssetId"], "characterVersionId": meta["characterVersionId"], "contentHash": mediaHash})
	}
	if style == nil || style["presetId"] == "" || style["prompt"] == "" {
		return storyboardContext{}, kernel.BadAuthRequest("请先设置项目画风，再生成分镜")
	}
	connected := make([]map[string]string, 0)
	media := make([]map[string]any, 0)
	byID := make(map[string]map[string]string)
	byLabel := make(map[string]map[string]string)
	counts := map[string]int{}
	receiver := nodeID
	for _, edge := range document.Connections {
		if edge.From != nodeID || nodes[edge.To].Type != "config" {
			continue
		}
		for _, candidate := range document.Connections {
			if candidate.To == edge.To && candidate.From != nodeID && storyboardConnectedKind(nodes[candidate.From]) != "" {
				receiver = edge.To
				break
			}
		}
		break
	}
	for _, edge := range document.Connections {
		if edge.To != receiver || edge.From == nodeID {
			continue
		}
		source, exists := nodes[edge.From]
		if !exists {
			return storyboardContext{}, ErrInvalid
		}
		kind := storyboardConnectedKind(source)
		if kind == "" {
			continue
		}
		if kind == "unsupported" {
			return storyboardContext{}, kernel.BadAuthRequest("连接的节点暂不支持团队分镜生成")
		}
		if kind == "skill" {
			return storyboardContext{}, kernel.BadAuthRequest("技能引用暂不支持团队分镜生成")
		}
		if kind == "text" {
			text := storyboardText(source.Metadata, "content")
			if source.Type == "text" && text == "" {
				text = storyboardText(source.Metadata, "prompt")
			}
			if text == "" {
				continue
			}
			counts[kind]++
			entry := map[string]string{"id": source.ID, "title": source.Title, "text": text, "kind": kind}
			connected = append(connected, map[string]string{"id": source.ID, "title": source.Title, "text": text})
			byID[source.ID], byLabel[fmt.Sprintf("文本%d", counts[kind])] = entry, entry
			continue
		}
		if len(media) >= 60 {
			return storyboardContext{}, kernel.BadAuthRequest("每次最多连接 60 个媒体素材")
		}
		if len(nodeResolvers) == 0 || nodeResolvers[0] == nil {
			return storyboardContext{}, kernel.BadAuthRequest("无法确认连接的团队素材版本")
		}
		proof, err := nodeResolvers[0](source, kind)
		if err != nil {
			return storyboardContext{}, err
		}
		labelKind := kind
		if source.Type == "drawing" && kind == "character" {
			drawingProof, err := nodeResolvers[0](source, "drawing")
			if err != nil {
				return storyboardContext{}, err
			}
			proof, err = storyboardDigest([]string{proof, drawingProof})
			if err != nil {
				return storyboardContext{}, err
			}
			labelKind = "drawing"
		}
		counts[labelKind]++
		label := fmt.Sprintf("%s%d", map[string]string{"image": "图片", "video": "视频", "audio": "音频", "character": "角色", "drawing": "绘图"}[labelKind], counts[labelKind])
		entry := map[string]string{"id": source.ID, "title": source.Title, "kind": kind, "label": label}
		byID[source.ID], byLabel[label] = entry, entry
		media = append(media, map[string]any{"id": source.ID, "label": label, "kind": kind, "title": source.Title, "category": source.Metadata["assetCategory"], "tags": source.Metadata["assetTags"], "description": storyboardText(source.Metadata, "prompt", "workflowDescription", "characterPrompt"), "proof": proof})
	}
	var referenceErr error
	references := make([]storyboardLibraryReference, 0)
	libraryByID := make(map[string]storyboardLibraryReference)
	expanded := storyboardMention.ReplaceAllStringFunc(prompt, func(token string) string {
		parts := storyboardMention.FindStringSubmatch(token)
		var entry map[string]string
		if parts[1] == "node" {
			entry = byID[parts[2]]
		} else if parts[1] == "asset" && resolve != nil {
			reference, exists := libraryByID[parts[2]]
			if !exists {
				if len(references) >= 60 {
					referenceErr = kernel.BadAuthRequest("每次最多引用 60 个团队素材")
					return token
				}
				var err error
				reference, err = resolve(parts[2])
				if err != nil {
					referenceErr = err
					return token
				}
				libraryByID[parts[2]] = reference
				references = append(references, reference)
			}
			return reference.Text
		} else if parts[1] == "skill" && resolveSkills != nil {
			return token
		} else if parts[1] != "" {
			referenceErr = kernel.BadAuthRequest("技能引用暂不支持团队分镜生成")
			return token
		} else {
			index, _ := strconv.Atoi(parts[4])
			if index > 0 {
				entry = byLabel[fmt.Sprintf("%s%d", parts[3], index)]
			}
		}
		if entry == nil {
			referenceErr = kernel.BadAuthRequest("请先将引用的素材连接到分镜节点")
			return token
		}
		if entry["kind"] != "text" {
			return token
		}
		return "【项目设定：" + entry["title"] + "】\n" + entry["text"]
	})
	if referenceErr != nil {
		return storyboardContext{}, referenceErr
	}
	var skillProofs []storyboardSkillProof
	if resolveSkills != nil {
		var err error
		expanded, skillProofs, err = resolveSkills(expanded)
		if err != nil {
			return storyboardContext{}, err
		}
	}
	board, _ := script.Metadata["storyboard"].(map[string]any)
	rows, _ := board["rows"].([]any)
	if rows == nil {
		rows = []any{}
	}
	rowsHash, err := storyboardDigest(rows)
	if err != nil {
		return storyboardContext{}, err
	}
	frozen := map[string]any{"canvasId": canvasID, "nodeId": nodeID, "modelKey": modelKey, "prompt": prompt, "style": style, "characters": characters, "assets": assets, "connected": connected, "shotCount": count, "shotDuration": duration}
	if len(references) > 0 {
		frozen["libraryReferences"] = references
	}
	if len(media) > 0 {
		frozen["connectedMedia"] = media
	}
	if len(skillProofs) > 0 {
		frozen["skillReferences"] = skillProofs
	}
	contextHash, err := storyboardDigest(frozen)
	if err != nil {
		return storyboardContext{}, err
	}
	modelAssets := make([]map[string]any, len(assets))
	for index, asset := range assets {
		modelAssets[index] = make(map[string]any, len(asset))
		for key, value := range asset {
			if key != "contentHash" {
				modelAssets[index][key] = value
			}
		}
	}
	styleForPrompt := map[string]any{"title": style["title"], "presetId": style["presetId"], "prompt": style["prompt"]}
	if styleProfile != nil {
		styleForPrompt["profile"] = styleProfile
	}
	styleJSON, _ := json.Marshal(styleForPrompt)
	characterJSON, _ := json.Marshal(characters)
	assetJSON, _ := json.Marshal(modelAssets)
	countRule := "根据剧情自动决定镜头数量，最多 100 镜"
	if count != "auto" {
		countRule = fmt.Sprintf("严格生成 %s 个镜头", count)
	}
	durationRule := "单镜时长按剧情自动选择，范围 1 至 60 秒"
	if duration != "auto" {
		durationRule = fmt.Sprintf("每个镜头时长固定 %s 秒", duration)
	}
	sections := []string{
		prompts.DefaultStoryboardPromptTemplate(),
		"【剧情与要求】\n" + expanded,
		"【项目画风】\n" + string(styleJSON),
		"【角色版本】\n" + string(characterJSON),
		"【画布资产】\n" + string(assetJSON),
	}
	if len(media) > 0 {
		descriptions := make([]map[string]any, 0, len(media))
		for _, item := range media {
			descriptions = append(descriptions, map[string]any{"id": item["id"], "label": item["label"], "kind": item["kind"], "title": item["title"], "category": item["category"], "tags": item["tags"], "description": item["description"]})
		}
		encoded, err := json.Marshal(descriptions)
		if err != nil {
			return storyboardContext{}, err
		}
		sections = append(sections, "【连接素材的文字信息，模型不可读取媒体内容】\n"+string(encoded))
	}
	sections = append(sections,
		"【镜头约束】\n"+countRule+"；"+durationRule,
		`【输出契约】只返回 JSON 对象 {"title":"标题","rows":[{"shotNumber":1,"durationSeconds":6,"plotDescription":"","dialogue":"","characters":[],"narrativeIntent":"","viewerPOV":"","performanceBlocking":"","shotSize":"","emotion":"","lightingAndAtmosphere":"","audioEffects":"","camera":"","motion":"","timeBeats":"","imageGenerationPrompt":"","videoMotionPrompt":"","mustHave":[],"optionalDetails":[],"continuityOut":"","negativePrompt":"","assetBindings":[]}]}；rows 按剧情排序，characters 为角色名称数组，assetBindings 只能引用画布资产的 id，包含 nodeId、role、priority；不要 Markdown 或说明。`,
	)
	compiled := strings.Join(sections, "\n\n")
	if len(compiled) > 900*1024 {
		return storyboardContext{}, kernel.BadAuthRequest("分镜上下文过大，请精简后重试")
	}
	shotCount, _ := strconv.Atoi(count)
	shotDuration, _ := strconv.Atoi(duration)
	connectedAssetIDs := make(map[string]bool, len(media))
	for _, item := range media {
		connectedAssetIDs[item["id"].(string)] = true
	}
	return storyboardContext{Prompt: compiled, ContextHash: contextHash, RowsHash: rowsHash, Rows: len(rows), ShotCount: shotCount, ShotDuration: shotDuration, ConnectedAssetIDs: connectedAssetIDs}, nil
}
