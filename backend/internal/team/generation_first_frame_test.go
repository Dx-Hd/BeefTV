package team

import (
	"encoding/json"
	"errors"
	"testing"

	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/operations"
)

func firstFrameDocument(t *testing.T) map[string]any {
	t.Helper()
	var document map[string]any
	if err := json.Unmarshal([]byte(`{"nodes":[{"id":"script","type":"script","metadata":{"storyboard":{"rows":[{"id":"row-1","imageNodeId":"frame","videoNodeId":"shot"}]}}},{"id":"frame","type":"image","metadata":{"storageKey":"resource:frame","status":"success"}},{"id":"other","type":"image","metadata":{"storageKey":"resource:other"}},{"id":"shot","type":"video","metadata":{"videoEditOperation":"image_to_video","videoStartFrameNodeId":"frame"}}],"connections":[{"fromNodeId":"script","fromHandleId":"row:row-1","toNodeId":"shot"},{"fromNodeId":"other","toNodeId":"shot"},{"fromNodeId":"frame","toNodeId":"shot"}]}`), &document); err != nil {
		t.Fatal(err)
	}
	return document
}

func firstFrameTarget() operations.GenerationTarget {
	return operations.GenerationTarget{NodeID: "shot", Kind: "video", Parameters: map[string]string{"videoStartFrameNodeId": "frame"}, Metadata: map[string]any{"videoEditOperation": "image_to_video"}, ReferenceNodeIDs: []string{"other", "frame"}}
}

func TestTeamStoryboardFirstFrameBindsRowAndAdmittedReferences(t *testing.T) {
	document, target := firstFrameDocument(t), firstFrameTarget()
	frame, err := inspectTeamVideoFirstFrame(document, target)
	if err != nil || frame != "frame" {
		t.Fatalf("valid row rejected: %q %v", frame, err)
	}
	snapshot, err := teamVideoFirstFrameSnapshot(document, target, nil)
	if err != nil {
		t.Fatal(err)
	}
	input := generation.Input{Mode: "video", Metadata: map[string]any{"videoEditOperation": "image_to_video", "videoStartFrameNodeId": "frame"}, ReferenceImages: []generation.Media{{ID: "other", StorageKey: "resource:other"}, {ID: "frame", StorageKey: "resource:frame"}}}
	admitted, err := generation.TeamVideoFirstFrameInputSnapshot(input)
	if err != nil || admitted != snapshot {
		t.Fatalf("task differs from quote: %q %q %v", snapshot, admitted, err)
	}
	input.ReferenceImages[0], input.ReferenceImages[1] = input.ReferenceImages[1], input.ReferenceImages[0]
	changed, err := generation.TeamVideoFirstFrameInputSnapshot(input)
	if err != nil || changed == snapshot {
		t.Fatalf("reference order not bound: %q %v", changed, err)
	}
}

func TestTeamCanvasFirstFrameWithoutStoryboard(t *testing.T) {
	document, target := firstFrameDocument(t), firstFrameTarget()
	document["nodes"] = arrayValues(document["nodes"])[1:]
	document["connections"] = arrayValues(document["connections"])[1:]
	frame, err := inspectTeamVideoFirstFrame(document, target)
	if err != nil || frame != "frame" {
		t.Fatalf("ordinary connected first frame rejected: %q %v", frame, err)
	}
	if _, err := teamVideoFirstFrameSnapshot(document, target, nil); err != nil {
		t.Fatalf("ordinary first frame cannot be frozen: %v", err)
	}
}

func TestTeamStoryboardFirstFrameRejectsAmbiguousRowsAndSources(t *testing.T) {
	for name, mutate := range map[string]func(map[string]any, *operations.GenerationTarget){
		"different row frame": func(doc map[string]any, _ *operations.GenerationTarget) { firstFrameRow(doc)["imageNodeId"] = "other" },
		"missing row binding": func(doc map[string]any, _ *operations.GenerationTarget) {
			firstFrameRow(doc)["videoNodeId"] = "other-shot"
		},
		"missing script edge": func(doc map[string]any, _ *operations.GenerationTarget) {
			doc["connections"] = arrayValues(doc["connections"])[1:]
		},
		"missing frame edge": func(doc map[string]any, _ *operations.GenerationTarget) {
			doc["connections"] = arrayValues(doc["connections"])[:2]
		},
		"duplicate frame edge": func(doc map[string]any, _ *operations.GenerationTarget) {
			doc["connections"] = append(arrayValues(doc["connections"]), map[string]any{"fromNodeId": "frame", "toNodeId": "shot"})
		},
		"unreferenced frame": func(_ map[string]any, target *operations.GenerationTarget) {
			target.ReferenceNodeIDs = []string{"other"}
		},
		"unfinished frame": func(doc map[string]any, _ *operations.GenerationTarget) {
			firstFrameNode(doc, "frame")["metadata"].(map[string]any)["status"] = "loading"
		},
		"character card with cached image": func(doc map[string]any, _ *operations.GenerationTarget) {
			firstFrameNode(doc, "frame")["metadata"].(map[string]any)["workflowKind"] = "character"
		},
		"nonteam frame": func(doc map[string]any, _ *operations.GenerationTarget) {
			firstFrameNode(doc, "frame")["metadata"].(map[string]any)["storageKey"] = "https://fixture.invalid/image"
		},
		"extra video options": func(_ map[string]any, target *operations.GenerationTarget) {
			target.Metadata["providerOptions"] = map[string]any{}
		},
		"tail frame": func(_ map[string]any, target *operations.GenerationTarget) {
			target.Parameters["videoEndFrameNodeId"] = "other"
		},
		"duplicate node": func(doc map[string]any, _ *operations.GenerationTarget) {
			doc["nodes"] = append(arrayValues(doc["nodes"]), firstFrameNode(doc, "frame"))
		},
	} {
		t.Run(name, func(t *testing.T) {
			document, target := firstFrameDocument(t), firstFrameTarget()
			mutate(document, &target)
			if _, err := inspectTeamVideoFirstFrame(document, target); !errors.Is(err, ErrGenerationMode) {
				t.Fatalf("invalid first frame accepted: %v", err)
			}
		})
	}
}

func firstFrameNode(document map[string]any, id string) map[string]any {
	for _, value := range arrayValues(document["nodes"]) {
		node, _ := value.(map[string]any)
		if node["id"] == id {
			return node
		}
	}
	return nil
}

func firstFrameRow(document map[string]any) map[string]any {
	metadata := firstFrameNode(document, "script")["metadata"].(map[string]any)
	storyboard := metadata["storyboard"].(map[string]any)
	return arrayValues(storyboard["rows"])[0].(map[string]any)
}
