package team

import (
	"strings"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
)

func inspectTeamVideoFirstFrame(document map[string]any, target operations.GenerationTarget) (string, error) {
	if target.Kind != "video" || target.Metadata["videoEditOperation"] != "image_to_video" {
		return "", nil
	}
	first := target.Parameters["videoStartFrameNodeId"]
	if first == "" || first != strings.TrimSpace(first) || len(target.Metadata) != 1 || target.Parameters["videoEndFrameNodeId"] != "" || target.Parameters["videoMiddleFrameNodeId"] != "" {
		return "", ErrGenerationMode
	}
	nodes := map[string]map[string]any{}
	for _, value := range arrayValues(document["nodes"]) {
		node, _ := value.(map[string]any)
		id, _ := node["id"].(string)
		if id == "" || nodes[id] != nil {
			return "", ErrGenerationMode
		}
		nodes[id] = node
	}
	video, image := nodes[target.NodeID], nodes[first]
	videoMeta, _ := video["metadata"].(map[string]any)
	imageMeta, _ := image["metadata"].(map[string]any)
	if video["type"] != "video" || videoMeta["videoEditOperation"] != "image_to_video" || videoMeta["videoStartFrameNodeId"] != first || image["type"] != "image" || imageMeta == nil || imageMeta["workflowKind"] == "character" || imageMeta["status"] == "loading" || imageMeta["taskStatus"] == "queued" || imageMeta["taskStatus"] == "running" || imageMeta["generationSubmissionState"] == "submitting" || imageMeta["generationSubmissionState"] == "unknown" {
		return "", ErrGenerationMode
	}
	key, _ := imageMeta["storageKey"].(string)
	if !strings.HasPrefix(key, "resource:") || strings.TrimPrefix(key, "resource:") == "" {
		return "", ErrGenerationMode
	}
	matchedReferences := 0
	for _, id := range target.ReferenceNodeIDs {
		if id == first {
			matchedReferences++
		}
	}
	if matchedReferences != 1 {
		return "", ErrGenerationMode
	}
	var scriptID, rowID string
	for id, node := range nodes {
		if node["type"] != "script" {
			continue
		}
		metadata, _ := node["metadata"].(map[string]any)
		storyboard, _ := metadata["storyboard"].(map[string]any)
		for _, value := range arrayValues(storyboard["rows"]) {
			row, _ := value.(map[string]any)
			if row["videoNodeId"] != target.NodeID {
				continue
			}
			rowName, _ := row["id"].(string)
			if scriptID != "" || rowName == "" || row["imageNodeId"] != first {
				return "", ErrGenerationMode
			}
			scriptID, rowID = id, rowName
		}
	}
	scriptEdges, frameEdges, storyboardEdges := 0, 0, 0
	for _, value := range arrayValues(document["connections"]) {
		edge, _ := value.(map[string]any)
		if edge["toNodeId"] != target.NodeID {
			continue
		}
		if edge["fromNodeId"] == scriptID && edge["fromHandleId"] == "row:"+rowID {
			scriptEdges++
		}
		if handle, _ := edge["fromHandleId"].(string); strings.HasPrefix(handle, "row:") {
			storyboardEdges++
		}
		if edge["fromNodeId"] == first {
			frameEdges++
		}
	}
	if frameEdges != 1 || (scriptID == "" && storyboardEdges != 0) || (scriptID != "" && (scriptEdges != 1 || storyboardEdges != 1)) {
		return "", ErrGenerationMode
	}
	return first, nil
}

func teamVideoFirstFrameSnapshot(document map[string]any, target operations.GenerationTarget, resolved map[string]string) (string, error) {
	first, err := inspectTeamVideoFirstFrame(document, target)
	if err != nil || first == "" {
		return "", ErrGenerationMode
	}
	nodes := map[string]map[string]any{}
	for _, value := range arrayValues(document["nodes"]) {
		node, _ := value.(map[string]any)
		id, _ := node["id"].(string)
		nodes[id] = node
	}
	references := make([]model.TeamVideoFirstFrameReference, 0, len(target.ReferenceNodeIDs))
	for _, id := range target.ReferenceNodeIDs {
		node := nodes[id]
		kind, _ := node["type"].(string)
		metadata, _ := node["metadata"].(map[string]any)
		key, _ := metadata["storageKey"].(string)
		if resolved[id] != "" {
			if kind != "drawing" && kind != "media-conversion" {
				return "", ErrGenerationMode
			}
			kind, key = "image", resolved[id]
		}
		references = append(references, model.TeamVideoFirstFrameReference{NodeID: id, Kind: kind, StorageKey: key})
	}
	snapshot, err := model.TeamVideoFirstFrameSnapshot(first, references)
	if err != nil {
		return "", ErrGenerationMode
	}
	return snapshot, nil
}

func arrayValues(value any) []any {
	values, _ := value.([]any)
	return values
}
