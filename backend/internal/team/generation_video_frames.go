package team

import (
	"strings"

	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/operations"
)

// Advanced frame requests use a separate snapshot so existing first-frame
// receipts retain their original representation and recovery behavior.
func inspectTeamVideoAdvancedFrames(document map[string]any, target operations.GenerationTarget) (bool, error) {
	if target.Kind != "video" {
		return false, nil
	}
	advanced := target.Parameters["videoEndFrameNodeId"] != "" || target.Parameters["videoMiddleFrameNodeId"] != "" || target.Metadata["videoMiddleFrameTime"] != nil || target.Metadata["videoReferenceOrder"] != nil || target.Metadata["videoEditOperation"] == "reference_to_video"
	// Character first frames also require the advanced operation/role contract;
	// ordinary first-frame receipts keep their legacy snapshot.
	advanced = advanced || (target.Parameters["videoStartFrameNodeId"] != "" && hasSelectedCharacter(document, target))
	if !advanced {
		return false, nil
	}
	for key := range target.Metadata {
		if key != "videoEditOperation" && key != "videoMiddleFrameTime" && key != "videoReferenceOrder" {
			return false, ErrGenerationMode
		}
	}
	if target.Metadata["videoEditOperation"] != "image_to_video" && target.Metadata["videoEditOperation"] != "reference_to_video" {
		return false, ErrGenerationMode
	}
	nodes := make(map[string]map[string]any)
	for _, value := range arrayValues(document["nodes"]) {
		node, _ := value.(map[string]any)
		id, _ := node["id"].(string)
		if id == "" || nodes[id] != nil {
			return false, ErrGenerationMode
		}
		nodes[id] = node
	}
	video := nodes[target.NodeID]
	videoMeta, _ := video["metadata"].(map[string]any)
	if video["type"] != "video" || videoMeta["videoEditOperation"] != target.Metadata["videoEditOperation"] {
		return false, ErrGenerationMode
	}
	selected := make(map[string]bool)
	for _, field := range []string{"videoStartFrameNodeId", "videoEndFrameNodeId", "videoMiddleFrameNodeId"} {
		id := target.Parameters[field]
		if id == "" {
			if raw := videoMeta[field]; raw != nil && raw != "" {
				return false, ErrGenerationMode
			}
			continue
		}
		node := nodes[id]
		metadata, _ := node["metadata"].(map[string]any)
		key, _ := metadata["storageKey"].(string)
		if id != strings.TrimSpace(id) || videoMeta[field] != id || node["type"] != "image" || metadata["workflowKind"] == "character" || !strings.HasPrefix(key, "resource:") || strings.TrimPrefix(key, "resource:") == "" || metadata["status"] == "loading" || metadata["taskStatus"] == "queued" || metadata["taskStatus"] == "running" || metadata["generationSubmissionState"] == "submitting" || metadata["generationSubmissionState"] == "unknown" {
			return false, ErrGenerationMode
		}
		found := false
		for _, reference := range target.ReferenceNodeIDs {
			if reference == id {
				found = true
			}
		}
		if !found {
			return false, ErrGenerationMode
		}
		selected[id] = true
	}
	if len(selected) == 0 && (target.Metadata["videoEditOperation"] != "reference_to_video" || len(target.ReferenceNodeIDs) == 0) {
		return false, ErrGenerationMode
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
			name, _ := row["id"].(string)
			if scriptID != "" || name == "" || target.Parameters["videoStartFrameNodeId"] == "" || row["imageNodeId"] != target.Parameters["videoStartFrameNodeId"] {
				return false, ErrGenerationMode
			}
			scriptID, rowID = id, name
		}
	}
	frameEdges := make(map[string]int, len(selected))
	rowEdges, matchingRows := 0, 0
	for _, value := range arrayValues(document["connections"]) {
		edge, _ := value.(map[string]any)
		if edge["toNodeId"] != target.NodeID {
			continue
		}
		from, _ := edge["fromNodeId"].(string)
		if selected[from] {
			frameEdges[from]++
		}
		if handle, _ := edge["fromHandleId"].(string); strings.HasPrefix(handle, "row:") {
			rowEdges++
			if from == scriptID && handle == "row:"+rowID {
				matchingRows++
			}
		}
	}
	for id := range selected {
		if frameEdges[id] != 1 {
			return false, ErrGenerationMode
		}
	}
	if (scriptID == "" && rowEdges != 0) || (scriptID != "" && (rowEdges != 1 || matchingRows != 1)) {
		return false, ErrGenerationMode
	}
	return true, nil
}

func teamVideoFramePlan(document map[string]any, target operations.GenerationTarget, resolved map[string]string) (generation.TeamVideoFramePlan, error) {
	nodes := make(map[string]map[string]any)
	for _, value := range arrayValues(document["nodes"]) {
		node, _ := value.(map[string]any)
		id, _ := node["id"].(string)
		nodes[id] = node
	}
	input := generation.Input{Mode: "video", Metadata: make(map[string]any)}
	for key, value := range target.Metadata {
		input.Metadata[key] = value
	}
	for _, key := range []string{"videoStartFrameNodeId", "videoEndFrameNodeId", "videoMiddleFrameNodeId"} {
		if value := target.Parameters[key]; value != "" {
			input.Metadata[key] = value
		}
	}
	for _, id := range target.ReferenceNodeIDs {
		node := nodes[id]
		metadata, _ := node["metadata"].(map[string]any)
		key, _ := metadata["storageKey"].(string)
		kind, _ := node["type"].(string)
		if special := resolved[id]; special != "" {
			if kind != "drawing" && kind != "media-conversion" {
				return generation.TeamVideoFramePlan{}, ErrGenerationMode
			}
			key, kind = special, "image"
		}
		media := generation.Media{ID: id, StorageKey: key}
		switch kind {
		case "image":
			input.ReferenceImages = append(input.ReferenceImages, media)
		case "video":
			input.ReferenceVideos = append(input.ReferenceVideos, media)
		case "audio":
			input.ReferenceAudios = append(input.ReferenceAudios, media)
		default:
			return generation.TeamVideoFramePlan{}, ErrGenerationMode
		}
	}
	plan, err := generation.TeamVideoFrameInputPlan(input)
	if err != nil {
		return generation.TeamVideoFramePlan{}, ErrGenerationMode
	}
	return plan, nil
}

func teamVideoFrameCounts(plan generation.TeamVideoFramePlan) (counts [3]int) {
	for _, ref := range plan.References {
		switch ref.Kind {
		case "image":
			counts[0]++
		case "video":
			counts[1]++
		case "audio":
			counts[2]++
		}
	}
	return counts
}
