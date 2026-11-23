package team

import (
	"bytes"
	"encoding/json"
	"errors"
	"strings"
	"testing"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

func TestArtCritiqueDeliveryDigestPreservesNumbersAndIgnoresKeyOrder(t *testing.T) {
	first := ArtCritiqueDeliveryRequest{RunID: "run", SourceNodeID: "source", State: json.RawMessage(`{"schemaVersion":1,"status":"completed","sourceNodeId":"source","sourceFingerprint":"fixture","lastRunId":"run","report":{"schemaVersion":1,"sourceFingerprint":"fixture","summary":"报告","strengths":[],"issues":[],"extra":{"large":9007199254740993,"name":"a"}}}`)}
	second := first
	second.State = json.RawMessage(`{"report":{"extra":{"name":"a","large":9007199254740993},"issues":[],"strengths":[],"summary":"报告","sourceFingerprint":"fixture","schemaVersion":1},"lastRunId":"run","sourceFingerprint":"fixture","sourceNodeId":"source","status":"completed","schemaVersion":1}`)
	a, err := artCritiqueDeliveryState(first)
	if err != nil {
		t.Fatal(err)
	}
	b, err := artCritiqueDeliveryState(second)
	if err != nil || !bytes.Equal(a, b) || !bytes.Contains(a, []byte("9007199254740993")) {
		t.Fatalf("canonical report changed: %s %s %v", a, b, err)
	}
	second.State = bytes.Replace(second.State, []byte("9007199254740993"), []byte("9007199254740992"), 1)
	changed, err := artCritiqueDeliveryState(second)
	if err != nil || bytes.Equal(a, changed) {
		t.Fatalf("different large integer was not detected: %s %v", changed, err)
	}
}

func TestArtCritiqueDeliveryRequiresEvidenceAndPreservesLaterEdits(t *testing.T) {
	service, db, group, owner := fixture(t)
	member, token := workflowRunMember(t, service, group.ID, owner, "delivery-editor", RoleEditor)
	_, other := workflowRunMember(t, service, group.ID, owner, "delivery-other", RoleEditor)
	_, viewer := workflowRunMember(t, service, group.ID, owner, "delivery-viewer", RoleViewer)
	local := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	workspace := NewCanvasWorkspace(db, local.CanvasService(), local.ResourceService(), local)
	imageBytes := artCritiqueTestPNG(t, 12)
	resource, err := local.ResourceService().UploadLocalFile(group.ID, "fixture.png", int64(len(imageBytes)), "image", 2, 2, 0, bytes.NewReader(imageBytes))
	if err != nil {
		t.Fatal(err)
	}
	asset, _ := json.Marshal(map[string]any{"id": "delivery-asset", "kind": "image", "title": "测试", "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + resource.ID, "width": 2, "height": 2, "bytes": len(imageBytes), "mimeType": "image/png"}})
	if _, err := workspace.CreateAsset(token, asset); err != nil {
		t.Fatal(err)
	}
	document, _ := json.Marshal(map[string]any{"id": "delivery-canvas", "revision": 0, "title": "测试", "nodes": []any{
		map[string]any{"id": "source", "type": "image", "metadata": map[string]any{"storageKey": "resource:" + resource.ID, "assetId": "delivery-asset"}},
		map[string]any{"id": "critique", "type": "ai-art-critique", "metadata": map[string]any{"custom": "retain"}},
		map[string]any{"id": "unrelated", "type": "text", "metadata": map[string]any{"large": json.Number("9007199254740993")}},
	}, "connections": []any{map[string]any{"id": "edge", "fromNodeId": "source", "toNodeId": "critique"}}})
	created, err := workspace.CreateCanvas(token, document)
	if err != nil {
		t.Fatal(err)
	}
	state := json.RawMessage(`{"schemaVersion":1,"status":"completed","sourceNodeId":"source","sourceFingerprint":"fixture-fingerprint","lastRunId":"run","report":{"schemaVersion":1,"sourceFingerprint":"fixture-fingerprint","summary":"原始报告","strengths":[],"issues":[]}}`)
	input := ArtCritiqueDeliveryRequest{RunID: "run", CanvasID: "delivery-canvas", CanvasRevision: created.Revision, NodeID: "critique", SourceNodeID: "source", ResourceID: resource.ID, ContentSHA256: artCritiqueDigest(imageBytes), State: state}
	guardCalls := 0
	guard := func(_ *gorm.DB, caller model.TeamMember, got ArtCritiqueDeliveryRequest, stateDigest string) error {
		guardCalls++
		if caller.ID != member.ID || got.RunID != input.RunID || got.ResourceID != input.ResourceID || len(stateDigest) != 64 {
			return ErrGenerationReview
		}
		return nil
	}
	if _, err := workspace.applyArtCritiqueDelivery(token, input, nil); !errors.Is(err, ErrInvalid) {
		t.Fatalf("missing evidence guard: %v", err)
	}
	if _, err := workspace.applyArtCritiqueDelivery(viewer, input, guard); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer applied: %v", err)
	}
	if _, err := workspace.applyArtCritiqueDelivery(other, input, guard); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("other member applied: %v", err)
	}
	wrong := input
	wrong.ContentSHA256 = strings.Repeat("a", 64)
	before := guardCalls
	if _, err := workspace.applyArtCritiqueDelivery(token, wrong, guard); !errors.Is(err, ErrGenerationChanged) || guardCalls != before {
		t.Fatalf("wrong source was delivered: %v", err)
	}
	if _, err := workspace.applyArtCritiqueDelivery(token, input, func(*gorm.DB, model.TeamMember, ArtCritiqueDeliveryRequest, string) error { return ErrGenerationReview }); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("unsettled run delivered: %v", err)
	}
	applied, err := workspace.applyArtCritiqueDelivery(token, input, guard)
	if err != nil || applied.Revision != input.CanvasRevision+1 {
		t.Fatalf("apply: %+v %v", applied, err)
	}
	raw, err := workspace.Canvas(token, input.CanvasID)
	if err != nil || !strings.Contains(string(raw), `"large":9007199254740993`) || !strings.Contains(string(raw), `"custom":"retain"`) || !strings.Contains(string(raw), "原始报告") {
		t.Fatalf("delivery lost canvas data: %s %v", raw, err)
	}
	var doc struct {
		Revision int64             `json:"revision"`
		Nodes    []json.RawMessage `json:"nodes"`
	}
	if err := json.Unmarshal(raw, &doc); err != nil {
		t.Fatal(err)
	}
	for index, rawNode := range doc.Nodes {
		var node map[string]json.RawMessage
		if err := json.Unmarshal(rawNode, &node); err != nil {
			t.Fatal(err)
		}
		var id string
		if err := json.Unmarshal(node["id"], &id); err != nil {
			t.Fatal(err)
		}
		if id != input.NodeID {
			continue
		}
		var metadata map[string]json.RawMessage
		if err := json.Unmarshal(node["metadata"], &metadata); err != nil {
			t.Fatal(err)
		}
		metadata["custom"] = json.RawMessage(`"后来编辑的数据"`)
		node["metadata"], _ = json.Marshal(metadata)
		doc.Nodes[index], _ = json.Marshal(node)
	}
	patch, _ := json.Marshal(map[string]any{"nodes": doc.Nodes})
	if _, _, err := workspace.CommitCanvas(other, input.CanvasID, doc.Revision, patch); err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.applyArtCritiqueDelivery(token, input, guard); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("stale delivery overwrote edit: %v", err)
	}
	latest, err := workspace.Canvas(token, input.CanvasID)
	if err != nil || !strings.Contains(string(latest), "后来编辑的数据") || !strings.Contains(string(latest), `"large":9007199254740993`) {
		t.Fatalf("later edit was lost: %s %v", latest, err)
	}
}
