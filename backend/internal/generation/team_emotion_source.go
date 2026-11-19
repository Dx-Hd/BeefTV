package generation

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"io"

	"infinite-canvas/backend/internal/emotion"
	"infinite-canvas/backend/internal/model"
)

// checkEmotionSource rechecks the source bound to a paid task before a create
// request. Existing provider tasks remain retrievable if their source is gone.
func (g *TeamPricingGuard) checkEmotionSource(ctx context.Context, charge *model.TeamGenerationCharge) error {
	var task model.Task
	if err := g.repo.DB().WithContext(ctx).Select("input_json").Where("id = ? AND user_id = ?", charge.TaskID, charge.TeamID).First(&task).Error; err != nil {
		return err
	}
	var input struct {
		Metadata map[string]json.RawMessage `json:"metadata"`
	}
	if json.Unmarshal([]byte(task.InputJSON), &input) != nil {
		return errTeamPricingMismatch
	}
	raw, exists := input.Metadata["emotionComposite"]
	if !exists {
		return nil
	}
	var spec emotion.Spec
	if charge.Kind != "image" || json.Unmarshal(raw, &spec) != nil || spec.Validate() != nil {
		return errTeamPricingMismatch
	}
	runtime, ok := RuntimeFromContext(ctx)
	if !ok || runtime.Resources == nil || runtime.Call.UserID != charge.TeamID {
		return errTeamPricingMismatch
	}
	resource, body, err := runtime.Resources.Open(charge.TeamID, spec.SourceResourceID)
	if err != nil {
		return errTeamPricingMismatch
	}
	defer body.Close()
	if resource.ID != spec.SourceResourceID || resource.UserID != charge.TeamID || resource.Kind != "image" || resource.Status != string(model.ResourceStatusReady) || resource.Size != spec.SourceBytes {
		return errTeamPricingMismatch
	}
	hash := sha256.New()
	size, err := io.Copy(hash, io.LimitReader(body, spec.SourceBytes+1))
	if err != nil || size != spec.SourceBytes || hex.EncodeToString(hash.Sum(nil)) != spec.SourceSHA256 {
		return errTeamPricingMismatch
	}
	return nil
}
