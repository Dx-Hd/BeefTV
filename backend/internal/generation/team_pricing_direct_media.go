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

// VerifyDirectMedia checks the exact create payload with the existing pricing guard.
func (g *TeamPricingGuard) VerifyDirectMedia(ctx context.Context, input Input, kind, channelID, target, contentType string, body []byte) (*model.TeamGenerationCharge, error) {
	if kind == "image" {
		return g.VerifyFrozenImage(ctx, input, channelID, target, contentType, body)
	}
	charge, err := g.charge(ctx)
	if err != nil || charge == nil {
		return charge, err
	}
	channel, _ := modelcatalog.SplitModelKey(charge.ModelKey)
	if charge.Kind != kind || channel == "" || channel != channelID {
		return nil, errTeamPricingMismatch
	}
	input.Config.BaseURL = target
	if err := g.CheckMode(ctx, input); err != nil {
		return nil, err
	}
	mediaType, _, err := mime.ParseMediaType(contentType)
	if err != nil || mediaType != "application/json" {
		return nil, errTeamPricingMismatch
	}
	u, err := url.Parse(target)
	if err != nil {
		return nil, errTeamPricingMismatch
	}
	path := ""
	switch {
	case kind == "audio" && strings.HasSuffix(u.Path, "/audio/speech"):
		path = "/v1/audio/speech"
	case kind == "video" && strings.HasSuffix(u.Path, "/video/generations"):
		path = "/v1/video/generations"
	default:
		return nil, errTeamPricingMismatch
	}
	var payload map[string]any
	if json.Unmarshal(body, &payload) != nil || payload == nil {
		return nil, errTeamPricingMismatch
	}
	spec := protocol.RequestSpec{Method: http.MethodPost, Path: path, ContentType: mediaType, Body: payload}
	if err := g.CheckSpec(WithRequestKind(ctx, "create"), input.Config, &spec); err != nil {
		return nil, err
	}
	return charge, nil
}
