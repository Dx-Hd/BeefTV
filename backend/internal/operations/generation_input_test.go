package operations

import (
	"encoding/json"
	"fmt"
	"testing"

	"infinite-canvas/backend/internal/model"
)

func TestGenerationTaskInputRequiresServerResolvedSpecialReferences(t *testing.T) {
	var target GenerationTarget
	if err := json.Unmarshal([]byte(`{"nodeId":"target","kind":"video","referenceNodeIds":["draw"],"resolvedReferenceKeys":{"draw":"resource:render"}}`), &target); err != nil {
		t.Fatal(err)
	}
	nodes := map[string]map[string]any{"draw": {"id": "draw", "type": "drawing", "metadata": map[string]any{}}}
	read := func(id string) (*model.Resource, error) {
		return &model.Resource{ID: id, UserID: "team", Kind: "image", Status: "ready", MimeType: "image/png"}, nil
	}
	if _, err := BuildGenerationTaskInput("team", target, nodes, nil, read); err == nil {
		t.Fatal("client-supplied reference override was accepted")
	}
	target.ResolvedReferenceKeys = map[string]string{"draw": "resource:render"}
	input, err := BuildGenerationTaskInput("team", target, nodes, nil, read)
	if err != nil {
		t.Fatal(err)
	}
	images, _ := input["referenceImages"].([]any)
	if len(images) != 1 || images[0].(map[string]any)["id"] != "draw" || images[0].(map[string]any)["storageKey"] != "resource:render" {
		t.Fatalf("resolved reference changed: %+v", input)
	}
	if _, err := BuildGenerationTaskInput("foreign-team", target, nodes, nil, read); err == nil {
		t.Fatal("foreign team accepted resolved reference")
	}
}

func TestGenerationTaskInputBindsOwnedMaskAndReferenceOrder(t *testing.T) {
	base := GenerationTarget{NodeID: "output", Kind: "image", Prompt: "scene", ReferenceNodeIDs: []string{"b", "a"}, MaskNodeID: "mask"}
	for _, name := range []string{"valid", "foreign mask", "pending mask", "wrong mask kind", "wrong mask format", "wrong mask dimensions", "missing mask", "no source", "wrong generation kind", "foreign source", "running mask"} {
		t.Run(name, func(t *testing.T) {
			nodes := map[string]map[string]any{}
			resources := map[string]*model.Resource{}
			for _, id := range []string{"a", "b", "mask"} {
				nodes[id] = map[string]any{"id": id, "type": "image", "metadata": map[string]any{"storageKey": "resource:" + id}}
				resources[id] = &model.Resource{ID: id, UserID: "team", Kind: "image", Status: "ready", MimeType: "image/png", Width: 2, Height: 2}
			}
			resources["a"].Width, resources["a"].Height = 4, 4
			target := base
			switch name {
			case "foreign mask":
				resources["mask"].UserID = "other"
			case "pending mask":
				resources["mask"].Status = "pending"
			case "wrong mask kind":
				resources["mask"].Kind = "video"
			case "wrong mask format":
				resources["mask"].MimeType = "image/jpeg"
			case "wrong mask dimensions":
				resources["mask"].Width = 1
			case "missing mask":
				target.MaskNodeID = "missing"
			case "no source":
				target.ReferenceNodeIDs = nil
			case "wrong generation kind":
				target.Kind = "video"
			case "foreign source":
				resources["b"].UserID = "other"
			case "running mask":
				nodes["mask"]["metadata"].(map[string]any)["taskStatus"] = "running"
			}
			read := func(id string) (*model.Resource, error) {
				resource, ok := resources[id]
				if !ok {
					return nil, fmt.Errorf("resource unavailable")
				}
				return resource, nil
			}
			input, err := BuildGenerationTaskInput("team", target, nodes, map[string]any{"model": "fixture"}, read)
			if name != "valid" {
				if err == nil {
					t.Fatalf("invalid mask input accepted: %+v", input)
				}
				return
			}
			if err != nil {
				t.Fatal(err)
			}
			images, ok := input["referenceImages"].([]any)
			if !ok || len(images) != 2 || images[0].(map[string]any)["id"] != "b" || images[1].(map[string]any)["id"] != "a" || input["mask"].(map[string]any)["storageKey"] != "resource:mask" {
				t.Fatalf("mask or reference order changed: %+v", input)
			}
		})
	}
}
