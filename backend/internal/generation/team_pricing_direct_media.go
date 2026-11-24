package generation

import (
	"bytes"
	"context"
	"encoding/json"
	"io"
	"mime"
	"mime/multipart"
	"net/http"
	"net/url"
	"strconv"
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
	mediaType, params, err := mime.ParseMediaType(contentType)
	if err != nil {
		return nil, errTeamPricingMismatch
	}
	u, err := url.Parse(target)
	if err != nil {
		return nil, errTeamPricingMismatch
	}
	path := "/v1/audio/speech"
	if kind == "video" {
		path = teamDirectVideoPath(model.ChannelInterfaceType(input.Config.InterfaceType))
	}
	if (input.Config.InterfaceType == string(model.ChannelInterfaceNewAPIVideoReferences) && u.RawQuery != "") || path == "" || !strings.HasSuffix(u.Path, strings.TrimPrefix(path, "/v1")) {
		return nil, errTeamPricingMismatch
	}
	spec := protocol.RequestSpec{Method: http.MethodPost, Path: path, ContentType: mediaType}
	if kind == "video" && input.Config.InterfaceType == string(model.ChannelInterfaceNewAPIVideo) && mediaType == "multipart/form-data" {
		if u.RawQuery != "" {
			return nil, errTeamPricingMismatch
		}
		if err := readOpenAIVideoForm(&spec, body, params["boundary"]); err != nil {
			return nil, err
		}
	} else {
		var payload map[string]any
		if mediaType != "application/json" || json.Unmarshal(body, &payload) != nil || payload == nil {
			return nil, errTeamPricingMismatch
		}
		spec.Body = payload
	}
	if err := g.CheckSpec(WithRequestKind(ctx, "create"), input.Config, &spec); err != nil {
		return nil, err
	}
	return charge, nil
}

func readOpenAIVideoForm(spec *protocol.RequestSpec, body []byte, boundary string) error {
	form := multipart.NewReader(bytes.NewReader(body), boundary)
	fields := make(map[string]any)
	for {
		part, err := form.NextRawPart()
		if err == io.EOF {
			break
		}
		if err != nil || part.FormName() == "" {
			return errTeamPricingMismatch
		}
		name := part.FormName()
		if part.FileName() != "" {
			if name != "input_reference" || len(spec.Files) != 0 {
				return errTeamPricingMismatch
			}
			if size, err := io.Copy(io.Discard, part); err != nil || size == 0 {
				return errTeamPricingMismatch
			}
			spec.Files = append(spec.Files, protocol.RequestFilePart{Name: name})
			continue
		}
		if _, exists := fields[name]; exists {
			return errTeamPricingMismatch
		}
		value, err := io.ReadAll(io.LimitReader(part, 1<<20+1))
		if err != nil || len(value) > 1<<20 {
			return errTeamPricingMismatch
		}
		fields[name] = string(value)
	}
	spec.Body = fields
	return nil
}

func openAIVideoPricingBody(spec *protocol.RequestSpec) map[string]any {
	if spec.ContentType != "multipart/form-data" || len(spec.Files) > 1 || len(spec.Query) != 0 {
		return nil
	}
	body := make(map[string]any)
	fields := ProtocolBodyObject(spec.Body)
	aspect, ok := fields["aspect_ratio"].(string)
	if !ok || fields["size"] != aspect {
		return nil
	}
	for name, value := range fields {
		if value == nil {
			continue
		}
		switch name {
		case "model", "prompt", "seconds", "aspect_ratio", "resolution_name":
			text, ok := value.(string)
			if !ok {
				return nil
			}
			if name == "resolution_name" {
				name = "resolution"
			}
			body[name] = text
		case "size":
		case "generate_audio":
			switch value {
			case true, "true":
				body[name] = true
			case false, "false":
				body[name] = false
			default:
				return nil
			}
		default:
			return nil
		}
	}
	if len(spec.Files) == 1 {
		if spec.Files[0].Name != "input_reference" {
			return nil
		}
		body["image_urls"] = []any{"input_reference"}
	}
	return body
}

// Map the documented JSON envelope to the fields verified against the frozen quote.
func newAPIVideoReferencePricingBody(body map[string]any) map[string]any {
	metadata, ok := body["metadata"].(map[string]any)
	seconds, numeric := body["seconds"].(float64)
	if !ok || !numeric || len(metadata) != 3 {
		return nil
	}
	for key := range body {
		switch key {
		case "model", "prompt", "seconds", "images", "metadata":
		default:
			return nil
		}
	}
	result := map[string]any{
		"model": body["model"], "prompt": body["prompt"], "seconds": strconv.FormatFloat(seconds, 'f', -1, 64),
		"aspect_ratio": metadata["ratio"], "resolution": metadata["resolution"], "generate_audio": metadata["generate_audio"],
	}
	if images, exists := body["images"]; exists {
		result["image_urls"] = images
	}
	return result
}
