package team

import (
	"errors"
	"testing"

	"infinite-canvas/backend/internal/operations"
)

func advancedFrameFixture(t *testing.T) (map[string]any, operations.GenerationTarget) {
	document, target := firstFrameDocument(t), firstFrameTarget()
	metadata := firstFrameNode(document, "shot")["metadata"].(map[string]any)
	metadata["videoEndFrameNodeId"], metadata["videoMiddleFrameNodeId"] = "frame", "other"
	metadata["videoMiddleFrameTime"] = 1.5
	metadata["videoReferenceOrder"] = []any{"frame", "other"}
	target.Parameters["videoEndFrameNodeId"], target.Parameters["videoMiddleFrameNodeId"] = "frame", "other"
	target.Metadata["videoMiddleFrameTime"] = 1.5
	target.Metadata["videoReferenceOrder"] = []any{"frame", "other"}
	return document, target
}

func TestTeamVideoReferencesDoNotRequireSelectedFrames(t *testing.T) {
	document := map[string]any{"nodes": []any{map[string]any{"id": "target", "type": "video", "metadata": map[string]any{"videoEditOperation": "reference_to_video"}}, map[string]any{"id": "image", "type": "image", "metadata": map[string]any{"storageKey": "resource:image"}}, map[string]any{"id": "video", "type": "video", "metadata": map[string]any{"storageKey": "resource:video"}}}, "connections": []any{map[string]any{"fromNodeId": "image", "toNodeId": "target"}, map[string]any{"fromNodeId": "video", "toNodeId": "target"}}}
	target := operations.GenerationTarget{NodeID: "target", Kind: "video", Parameters: map[string]string{}, Metadata: map[string]any{"videoEditOperation": "reference_to_video", "videoReferenceOrder": []any{"video", "image"}}, ReferenceNodeIDs: []string{"image", "video"}}
	advanced, err := inspectTeamVideoAdvancedFrames(document, target)
	if err != nil || !advanced {
		t.Fatalf("reference operation rejected: %v", err)
	}
	plan, err := teamVideoFramePlan(document, target, nil)
	if err != nil || plan.FrameRoles != "" || len(plan.References) != 2 || plan.References[0].NodeID != "video" || plan.References[1].NodeID != "image" {
		t.Fatalf("wrong ordered reference plan: %+v %v", plan, err)
	}
	target.ReferenceNodeIDs = nil
	if _, err := inspectTeamVideoAdvancedFrames(document, target); !errors.Is(err, ErrGenerationMode) {
		t.Fatalf("reference operation without sources accepted: %v", err)
	}
}

func TestTeamVideoFramesBindStoryboardAndEverySelectedSource(t *testing.T) {
	document, target := advancedFrameFixture(t)
	advanced, err := inspectTeamVideoAdvancedFrames(document, target)
	if err != nil || !advanced {
		t.Fatalf("valid frame selection rejected: %v", err)
	}
	plan, err := teamVideoFramePlan(document, target, nil)
	if err != nil || plan.FrameRoles != "first,last,middle" || teamVideoFrameCounts(plan) != [3]int{3, 0, 0} {
		t.Fatalf("wrong expanded reference plan: %+v %v", plan, err)
	}
	for name, mutate := range map[string]func(map[string]any, *operations.GenerationTarget){
		"wrong storyboard": func(doc map[string]any, _ *operations.GenerationTarget) { firstFrameRow(doc)["imageNodeId"] = "other" },
		"missing frame edge": func(doc map[string]any, _ *operations.GenerationTarget) {
			doc["connections"] = arrayValues(doc["connections"])[:2]
		},
		"duplicate middle edge": func(doc map[string]any, _ *operations.GenerationTarget) {
			doc["connections"] = append(arrayValues(doc["connections"]), map[string]any{"fromNodeId": "other", "toNodeId": "shot"})
		},
		"unfinished frame": func(doc map[string]any, _ *operations.GenerationTarget) {
			firstFrameNode(doc, "other")["metadata"].(map[string]any)["status"] = "loading"
		},
		"character first and last frame": func(doc map[string]any, _ *operations.GenerationTarget) {
			firstFrameNode(doc, "frame")["metadata"].(map[string]any)["workflowKind"] = "character"
		},
		"character middle frame": func(doc map[string]any, _ *operations.GenerationTarget) {
			firstFrameNode(doc, "other")["metadata"].(map[string]any)["workflowKind"] = "character"
		},
		"unknown selected frame": func(_ map[string]any, target *operations.GenerationTarget) {
			target.ReferenceNodeIDs = []string{"frame"}
		},
		"unsupported setting": func(_ map[string]any, target *operations.GenerationTarget) {
			target.Metadata["providerOptions"] = map[string]any{}
		},
	} {
		t.Run(name, func(t *testing.T) {
			document, target := advancedFrameFixture(t)
			mutate(document, &target)
			if _, err := inspectTeamVideoAdvancedFrames(document, target); !errors.Is(err, ErrGenerationMode) {
				t.Fatalf("invalid frame selection accepted: %v", err)
			}
		})
	}
}
