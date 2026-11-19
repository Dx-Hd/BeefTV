package team

import (
	"encoding/json"
	"errors"
	"testing"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"

	"gorm.io/gorm"
)

func TestEmotionSourceBoundToOwnedCanvasAndRechecked(t *testing.T) {
	g, _, db, group, _, editor, _, binder := upscaleFixture(t)
	source := binder.data["source"]
	if err := db.Model(&model.Resource{}).Where("id = ?", "source").Update("size", len(source)).Error; err != nil {
		t.Fatal(err)
	}
	asset := model.Asset{ID: "source-asset", UserID: group.ID, Kind: "image", PayloadJSON: `{"data":{"storageKey":"resource:source"}}`}
	if err := db.Create(&asset).Error; err != nil {
		t.Fatal(err)
	}
	document := map[string]any{"id": "canvas", "revision": 1, "nodes": []any{
		map[string]any{"id": "source-node", "type": "image", "metadata": map[string]any{"storageKey": "resource:source", "assetId": "source-asset"}},
		map[string]any{"id": "crop", "type": "image"}, map[string]any{"id": "character", "type": "image"},
		map[string]any{"id": "target", "type": "image", "metadata": map[string]any{"emotionEdit": map[string]any{"sourceNodeId": "source-node", "cropNodeId": "crop", "characterNodeId": "character", "editMode": "local-composite", "sourceWidth": 3, "sourceHeight": 2, "editRegion": map[string]any{"x": 0, "y": 0, "width": 3, "height": 2}, "faceBox": map[string]any{"x": 1, "y": 0, "width": 1, "height": 1}}}},
	}}
	raw, _ := json.Marshal(document)
	if err := db.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ?", "canvas", group.ID).Update("payload_json", string(raw)).Error; err != nil {
		t.Fatal(err)
	}
	verified, err := g.preinspectEmotion(editor, "canvas", "target")
	if err != nil || verified == nil || verified.Spec.SourceWidth != 3 || verified.Spec.SourceHeight != 2 || verified.Spec.SourceBytes != int64(len(source)) {
		t.Fatalf("invalid source inspection: %+v %v", verified, err)
	}
	member, err := generationMember(db, editor)
	if err != nil {
		t.Fatal(err)
	}
	var parsed map[string]any
	if err := json.Unmarshal(raw, &parsed); err != nil {
		t.Fatal(err)
	}
	target := operations.GenerationTarget{NodeID: "target", Kind: "image", ReferenceNodeIDs: []string{"character", "crop"}}
	check := func() error {
		return db.Transaction(func(tx *gorm.DB) error { return g.verifyEmotion(tx, member, parsed, 1, &target, verified) })
	}
	if err := check(); err != nil || target.Metadata["emotionComposite"] != verified.Spec {
		t.Fatalf("source not bound: %v", err)
	}
	if target.ReferenceNodeIDs[0] != "crop" || target.ReferenceNodeIDs[1] != "character" {
		t.Fatalf("edit target and identity reference reversed: %v", target.ReferenceNodeIDs)
	}
	changed := append([]byte(nil), source...)
	changed[len(changed)-1] ^= 1
	binder.data["source"] = changed
	if err := check(); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("changed bytes accepted: %v", err)
	}
	binder.data["source"] = source
	if err := db.Model(&model.Asset{}).Where("id = ?", asset.ID).Update("payload_json", `{"data":{"storageKey":"resource:other"}}`).Error; err != nil {
		t.Fatal(err)
	}
	if err := check(); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("mismatched source asset accepted: %v", err)
	}
	if err := db.Model(&model.Asset{}).Where("id = ?", asset.ID).Update("payload_json", asset.PayloadJSON).Error; err != nil {
		t.Fatal(err)
	}
	target.ReferenceNodeIDs = []string{"crop", "other"}
	if err := check(); !errors.Is(err, ErrGenerationMode) {
		t.Fatalf("changed references accepted: %v", err)
	}
	if err := db.Model(&model.Resource{}).Where("id = ?", "source").Update("user_id", "other-team").Error; err != nil {
		t.Fatal(err)
	}
	if _, err := g.preinspectEmotion(editor, "canvas", "target"); !errors.Is(err, ErrGenerationMode) {
		t.Fatalf("foreign source accepted: %v", err)
	}
}
