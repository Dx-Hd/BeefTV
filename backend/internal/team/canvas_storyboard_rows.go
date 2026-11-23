package team

import (
	"bytes"
	"encoding/json"
	"strconv"
	"strings"

	"infinite-canvas/backend/internal/kernel"
)

var storyboardResultFields = []string{"plotDescription", "dialogue", "narrativeIntent", "viewerPOV", "performanceBlocking", "shotSize", "emotion", "lightingAndAtmosphere", "audioEffects", "camera", "motion", "timeBeats", "imageGenerationPrompt", "videoMotionPrompt", "continuityOut", "negativePrompt"}
var storyboardResultRoles = map[string]bool{"character": true, "environment": true, "wardrobe": true, "prop": true, "weapon": true, "style": true, "motion": true, "audio": true}

func storyboardResultRows(text string, document map[string]any, context storyboardContext) ([]any, error) {
	if len(text) > 2<<20 {
		return nil, kernel.BadAuthRequest("分镜结果过大，未写入画布")
	}
	text = strings.TrimSpace(text)
	start, end := strings.IndexByte(text, '{'), strings.LastIndexByte(text, '}')
	if start < 0 || end <= start {
		return nil, kernel.BadAuthRequest("分镜结果不是有效的镜头表，原始结果已保留")
	}
	var result struct {
		Rows []map[string]any `json:"rows"`
	}
	decoder := json.NewDecoder(bytes.NewBufferString(text[start : end+1]))
	decoder.UseNumber()
	if decoder.Decode(&result) != nil || len(result.Rows) < 1 || len(result.Rows) > 100 || (context.ShotCount > 0 && len(result.Rows) != context.ShotCount) {
		return nil, kernel.BadAuthRequest("分镜结果的镜头数量无效，原始结果已保留")
	}
	assets := make(map[string]bool)
	characters := make(map[string]map[string]string)
	nodes, _ := document["nodes"].([]any)
	for _, value := range nodes {
		node, _ := value.(map[string]any)
		id, kind := storyboardString(node["id"]), storyboardString(node["type"])
		meta, _ := node["metadata"].(map[string]any)
		workflow := storyboardString(meta["workflowKind"])
		if workflow == "character" && storyboardString(meta["characterAssetId"]) != "" && storyboardString(meta["characterVersionId"]) != "" {
			kind = "character"
			name := storyboardText(meta, "characterName")
			if name == "" {
				name = storyboardString(node["title"])
			}
			if name != "" {
				characters[name] = map[string]string{"characterName": name, "characterAssetId": storyboardString(meta["characterAssetId"]), "characterVersionId": storyboardString(meta["characterVersionId"]), "characterImageNodeId": id}
			}
		}
		isVerifiedDrawing := kind == "drawing" && context.ConnectedAssetIDs[id]
		if kind == "drawing" {
			kind = "image"
		}
		if id != "" && (kind == "character" || kind == "image" || kind == "video" || kind == "audio") && workflow != "shot" && workflow != "action_board" && workflow != "final" && (kind == "character" || isVerifiedDrawing || storyboardText(meta, "content", "storageKey", "assetId") != "") {
			assets[id] = true
		}
	}
	rows := make([]any, 0, len(result.Rows))
	for index, source := range result.Rows {
		if source == nil {
			return nil, kernel.BadAuthRequest("分镜结果包含无效镜头，原始结果已保留")
		}
		seconds := 6
		if context.ShotDuration > 0 {
			seconds = context.ShotDuration
		}
		if value, exists := source["durationSeconds"]; exists && value != nil {
			var err error
			seconds, err = strconv.Atoi(storyboardNumber(value))
			if err != nil || seconds < 1 || seconds > 60 || (context.ShotDuration > 0 && seconds != context.ShotDuration) {
				return nil, kernel.BadAuthRequest("分镜结果的镜头时长无效，原始结果已保留")
			}
		}
		row := map[string]any{"id": "shot-" + kernel.NewID(), "shotNumber": index + 1, "durationSeconds": seconds, "status": "idle"}
		for _, field := range storyboardResultFields {
			value := ""
			if source[field] != nil {
				var ok bool
				value, ok = source[field].(string)
				if !ok || len(value) > 20000 {
					return nil, kernel.BadAuthRequest("分镜结果的文本字段无效，原始结果已保留")
				}
			}
			row[field] = value
		}
		for _, field := range []string{"mustHave", "optionalDetails"} {
			items := []string{}
			if source[field] != nil {
				list, ok := source[field].([]any)
				if !ok || len(list) > 50 {
					return nil, kernel.BadAuthRequest("分镜结果的列表字段无效，原始结果已保留")
				}
				for _, item := range list {
					value, ok := item.(string)
					if !ok || len(value) > 20000 {
						return nil, kernel.BadAuthRequest("分镜结果的列表字段无效，原始结果已保留")
					}
					items = append(items, value)
				}
			}
			row[field] = items
		}
		people := []map[string]string{}
		if source["characters"] != nil {
			list, ok := source["characters"].([]any)
			if !ok || len(list) > 100 {
				return nil, kernel.BadAuthRequest("分镜结果的角色字段无效，原始结果已保留")
			}
			for _, item := range list {
				name := storyboardString(item)
				if object, ok := item.(map[string]any); ok {
					name = storyboardString(object["characterName"])
				}
				if len(name) > 240 {
					return nil, kernel.BadAuthRequest("分镜结果的角色名称过长，原始结果已保留")
				}
				if name == "" {
					continue
				}
				person := characters[name]
				if person == nil {
					person = map[string]string{"characterName": name}
				}
				people = append(people, person)
			}
		}
		row["characters"] = people
		bindings := []map[string]any{}
		seen := map[string]bool{}
		if source["assetBindings"] != nil {
			list, ok := source["assetBindings"].([]any)
			if !ok || len(list) > 100 {
				return nil, kernel.BadAuthRequest("分镜结果的素材字段无效，原始结果已保留")
			}
			for _, item := range list {
				binding, _ := item.(map[string]any)
				id, role := storyboardString(binding["nodeId"]), storyboardString(binding["role"])
				if !assets[id] || !storyboardResultRoles[role] || seen[id] {
					continue
				}
				priority, _ := strconv.Atoi(storyboardNumber(binding["priority"]))
				if priority < 0 {
					priority = 0
				}
				if priority > 100 {
					priority = 100
				}
				bindings = append(bindings, map[string]any{"nodeId": id, "role": role, "priority": priority})
				seen[id] = true
			}
		}
		row["assetBindings"] = bindings
		rows = append(rows, row)
	}
	return rows, nil
}

func storyboardNumber(value any) string {
	switch value := value.(type) {
	case json.Number:
		return value.String()
	case string:
		return value
	default:
		return ""
	}
}

func replaceStoryboardDocumentRows(document map[string]any, nodeID string, rows []any) error {
	nodes, _ := document["nodes"].([]any)
	var node map[string]any
	for _, value := range nodes {
		current, _ := value.(map[string]any)
		if current["id"] == nodeID && current["type"] == "script" {
			node = current
			break
		}
	}
	metadata, _ := node["metadata"].(map[string]any)
	if metadata == nil {
		return ErrGenerationChanged
	}
	board, _ := metadata["storyboard"].(map[string]any)
	if board == nil {
		board = map[string]any{}
		metadata["storyboard"] = board
	}
	removed := map[string]bool{}
	old, _ := board["rows"].([]any)
	for _, value := range old {
		row, _ := value.(map[string]any)
		if id := storyboardString(row["id"]); id != "" {
			removed[id] = true
		}
	}
	board["rows"] = rows
	connections, _ := document["connections"].([]any)
	kept := make([]any, 0, len(connections))
	for _, value := range connections {
		edge, _ := value.(map[string]any)
		from, to := edge["fromNodeId"] == nodeID, edge["toNodeId"] == nodeID
		rowID := storyboardString(edge["storyboardRowId"])
		fromHandle, toHandle := storyboardString(edge["fromHandleId"]), storyboardString(edge["toHandleId"])
		if ((from || to) && removed[rowID]) || (from && strings.HasPrefix(fromHandle, "row:") && removed[strings.TrimPrefix(fromHandle, "row:")]) || (to && strings.HasPrefix(toHandle, "row:") && removed[strings.TrimPrefix(toHandle, "row:")]) {
			continue
		}
		kept = append(kept, value)
	}
	document["connections"] = kept
	return nil
}
