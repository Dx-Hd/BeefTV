package generation

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"testing"

	"infinite-canvas/backend/internal/emotion"
	"infinite-canvas/backend/internal/model"
)

func TestTeamEmotionSourceRecheckedBeforeManagedSend(t *testing.T) {
	f := managedImagePricingFixture(t)
	source := fixturePNG(t, 8, 8)
	f.resources.data["original"] = source
	digest := sha256.Sum256(source)
	spec := emotion.Spec{SourceResourceID: "original", SourceSHA256: hex.EncodeToString(digest[:]), SourceBytes: int64(len(source)), SourceWidth: 8, SourceHeight: 8, Region: emotion.Rectangle{X: 1, Y: 1, Width: 6, Height: 6}, Face: emotion.Rectangle{X: 2, Y: 2, Width: 4, Height: 4}}
	f.input.Metadata["emotionComposite"] = spec
	raw, err := json.Marshal(f.input)
	if err != nil {
		t.Fatal(err)
	}
	if err := f.db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", string(raw)).Error; err != nil {
		t.Fatal(err)
	}
	validated := &teamManagedImageReferences{}
	ctx := context.WithValue(f.ctx, teamManagedImageReferencesKey{}, validated)
	if err := f.guard.checkManagedImage(ctx, f.config, f.request, f.refs); err != nil {
		t.Fatal(err)
	}
	if validated.revalidate == nil {
		t.Fatal("send-time validation missing")
	}
	changed := append([]byte(nil), source...)
	changed[len(changed)-1] ^= 1
	f.resources.change["original"] = changed
	if err := validated.revalidate(ctx); !errors.Is(err, errTeamPricingMismatch) {
		t.Fatalf("changed original accepted: %v", err)
	}
}
