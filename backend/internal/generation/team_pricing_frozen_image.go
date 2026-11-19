package generation

import (
	"context"
	"encoding/json"
	"mime"
	"net/http"
	"net/url"
	"strings"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/protocol"
)

// TeamTaskCharge uses the same team/route ownership rules as fresh sends.
func (g *TeamPricingGuard) TeamTaskCharge(ctx context.Context) (*model.TeamGenerationCharge, error) {
	return g.charge(ctx)
}

// VerifyFrozenImage applies the existing direct-image guard to the actual wire.
func (g *TeamPricingGuard) VerifyFrozenImage(ctx context.Context, input Input, channelID, target, contentType string, body []byte) (*model.TeamGenerationCharge, error) {
	charge, err := g.charge(ctx)
	if err != nil || charge == nil {
		return charge, err
	}
	channel, _ := modelcatalog.SplitModelKey(charge.ModelKey)
	if charge.Kind != "image" || channel == "" || channel != channelID {
		return nil, errTeamPricingMismatch
	}
	input.Config.BaseURL = target
	if err := g.CheckMode(ctx, input); err != nil {
		return nil, err
	}
	if err := g.checkEmotionSource(ctx, charge); err != nil {
		return nil, err
	}
	mediaType, _, err := mime.ParseMediaType(contentType)
	if err != nil {
		return nil, errTeamPricingMismatch
	}
	u, err := url.Parse(target)
	if err != nil {
		return nil, errTeamPricingMismatch
	}
	if charge.MediaCharacterProofHash != "" || input.TeamCharacterContext != nil {
		if input.TeamCharacterContext == nil || charge.MediaCharacterProofHash == "" || input.TeamCharacterContext.ProofHash != charge.MediaCharacterProofHash || !strings.HasSuffix(u.Path, "/images/edits") {
			return nil, errTeamPricingMismatch
		}
	}
	switch {
	case strings.HasSuffix(u.Path, "/images/generations") && mediaType == "application/json":
		var payload map[string]any
		if json.Unmarshal(body, &payload) != nil || payload == nil {
			return nil, errTeamPricingMismatch
		}
		spec := protocol.RequestSpec{Method: http.MethodPost, Path: "/images/generations", ContentType: mediaType, Body: payload}
		err = g.CheckSpec(WithRequestKind(ctx, "create"), input.Config, &spec)
	case strings.HasSuffix(u.Path, "/images/edits") && mediaType == "multipart/form-data":
		err = g.CheckImageEdit(ctx, input.Config, contentType, body)
	default:
		err = errTeamPricingMismatch
	}
	if err != nil {
		return nil, err
	}
	return charge, nil
}
