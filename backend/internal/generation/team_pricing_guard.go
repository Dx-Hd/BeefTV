package generation

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"math"
	"net/http"
	"reflect"
	"strconv"
	"strings"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/protocol"
	"infinite-canvas/backend/internal/providerpreset"
	"infinite-canvas/backend/internal/repository"
)

var errTeamPricingMismatch = errors.New("团队生成请求与已确认积分参数不一致，未发送上游")

type teamImageEditKey struct{}

func teamImageEdit(ctx context.Context) bool {
	value, _ := ctx.Value(teamImageEditKey{}).(bool)
	return value
}

type TeamPricingGuard struct{ repo *repository.Repository }

func (g *TeamPricingGuard) isImageEdit(ctx context.Context) (bool, error) {
	charge, err := g.charge(ctx)
	if err != nil || charge == nil {
		return false, err
	}
	return charge.Kind == "image" && charge.ImageReferenceSnapshot != "", nil
}

func NewTeamPricingGuard(repo *repository.Repository) *TeamPricingGuard {
	if repo == nil || repo.DB() == nil {
		return nil
	}
	return &TeamPricingGuard{repo: repo}
}

func (g *TeamPricingGuard) charge(ctx context.Context) (*model.TeamGenerationCharge, error) {
	call := CanonicalCallMeta(ctx)
	if strings.TrimSpace(call.TaskID) == "" || strings.TrimSpace(call.UserID) == "" {
		return nil, nil
	}
	db := g.repo.DB().WithContext(ctx)
	var tables int64
	if err := db.Raw("SELECT COUNT(*) FROM sqlite_master WHERE type = ? AND name IN ?", "table", []string{"dxtv_teams", "dxtv_team_generation_charges"}).Scan(&tables).Error; err != nil {
		return nil, err
	}
	if tables != 2 {
		return nil, errTeamPricingMismatch
	}
	var charge model.TeamGenerationCharge
	found := db.Where("task_id = ? AND team_id = ?", call.TaskID, call.UserID).Limit(1).Find(&charge)
	if found.Error != nil {
		return nil, found.Error
	}
	if found.RowsAffected == 0 {
		var count int64
		if err := db.Model(&model.Team{}).Where("id = ?", call.UserID).Count(&count).Error; err != nil {
			return nil, err
		}
		if count > 0 {
			return nil, errTeamPricingMismatch
		}
		return nil, nil
	}
	var task model.Task
	if err := db.Select("route_run").Where("id = ? AND user_id = ?", call.TaskID, call.UserID).First(&task).Error; err != nil {
		return nil, err
	}
	if charge.RouteRun != task.RouteRun {
		return nil, errTeamPricingMismatch
	}
	return &charge, nil
}

func (g *TeamPricingGuard) rejectManagedFallback(ctx context.Context) error {
	charge, err := g.charge(ctx)
	if err != nil {
		return err
	}
	if charge != nil {
		return errTeamPricingMismatch
	}
	return nil
}

// An opaque frozen request cannot safely be rebuilt as a new send.
func (g *TeamPricingGuard) checkManagedFrozenRequest(ctx context.Context, charge *model.TeamGenerationCharge) error {
	var frozen int64
	if err := g.repo.DB().WithContext(ctx).Model(&model.ImageSubmission{}).Where("task_id = ? AND user_id = ?", charge.TaskID, charge.TeamID).Count(&frozen).Error; err != nil {
		return err
	}
	if frozen != 0 {
		return SubmissionUnknownError{Cause: errTeamPricingMismatch}
	}
	return nil
}

func (g *TeamPricingGuard) protectManagedRequest(ctx context.Context, client *beeftv.MediaClient) error {
	charge, err := g.charge(ctx)
	if err != nil || charge == nil {
		return err
	}
	if err := g.checkManagedFrozenRequest(ctx, charge); err != nil {
		return err
	}
	client.State = teamManagedMediaState{state: client.State}
	return nil
}

// The send fence can restore an older request body.
type teamManagedMediaState struct {
	state             beeftv.MediaStatePort
	validate          func(context.Context) error
	chargeFingerprint string
}

func (s teamManagedMediaState) Sent(ctx context.Context) (bool, error) {
	return s.state.Sent(ctx)
}

func (s teamManagedMediaState) Begin(req *http.Request) (bool, error) {
	if req == nil || req.URL == nil || req.Body == nil || req.ContentLength < 0 || req.ContentLength == math.MaxInt64 {
		return false, errTeamPricingMismatch
	}
	if s.validate != nil {
		if err := s.validate(req.Context()); err != nil {
			return false, err
		}
	}
	original, err := io.ReadAll(io.LimitReader(req.Body, req.ContentLength+1))
	_ = req.Body.Close()
	if err != nil || int64(len(original)) != req.ContentLength {
		return false, errTeamPricingMismatch
	}
	method, target, headers := req.Method, req.URL.String(), req.Header.Clone()
	req.Body = io.NopCloser(bytes.NewReader(original))
	if s.chargeFingerprint != "" {
		*req = *req.WithContext(context.WithValue(req.Context(), teamManagedChargeFingerprintKey{}, s.chargeFingerprint))
	}
	already, err := s.state.Begin(req)
	if err != nil || already {
		return already, err
	}
	if req.URL == nil || req.Method != method || req.URL.String() != target || !reflect.DeepEqual(req.Header, headers) || req.Body == nil {
		return false, errTeamPricingMismatch
	}
	actual, err := io.ReadAll(io.LimitReader(req.Body, int64(len(original))+1))
	_ = req.Body.Close()
	if err != nil || !bytes.Equal(actual, original) {
		return false, errTeamPricingMismatch
	}
	req.Body = io.NopCloser(bytes.NewReader(actual))
	req.ContentLength = int64(len(actual))
	return false, nil
}

func (g *TeamPricingGuard) CheckMode(ctx context.Context, input Input) error {
	charge, err := g.charge(ctx)
	if err != nil || charge == nil {
		return err
	}
	if input.Upscale != nil {
		_, err := g.teamUpscaleBinding(ctx, input, charge)
		return err
	}
	config := input.Config
	channelID, modelID := modelcatalog.SplitModelKey(charge.ModelKey)
	if input.Mode != charge.Kind || config.Model != modelID {
		return errTeamPricingMismatch
	}
	if managedConnection(config) {
		if (charge.Kind != "audio" && charge.Kind != "video" && charge.Kind != "image") || channelID != beeftv.ChannelID || config.MediaProtocolVersion != beeftv.MediaProtocolVersion {
			return errTeamPricingMismatch
		}
		return nil
	}
	if channelID == beeftv.ChannelID || config.CredentialRef != "" || providerpreset.IsBeefTVEndpoint(config.BaseURL) {
		return errTeamPricingMismatch
	}
	if !TeamDirectProtocolSupported(charge.Kind, model.ChannelInterfaceType(config.InterfaceType)) {
		return errTeamPricingMismatch
	}
	return nil
}

func (g *TeamPricingGuard) CheckSpec(ctx context.Context, config Config, spec *protocol.RequestSpec) error {
	if CanonicalCallMeta(ctx).RequestKind != "create" {
		return nil
	}
	charge, err := g.charge(ctx)
	if err != nil || charge == nil {
		return err
	}
	_, modelID := modelcatalog.SplitModelKey(charge.ModelKey)
	if charge.Status != "reserved" || config.CredentialRef != "" || providerpreset.IsBeefTVEndpoint(config.BaseURL) || config.Model != modelID || spec == nil || spec.Method != http.MethodPost {
		return errTeamPricingMismatch
	}
	var body map[string]any
	if charge.Kind == "video" && config.InterfaceType == string(model.ChannelInterfaceNewAPIVideo) {
		body = openAIVideoPricingBody(spec)
	} else {
		if strings.TrimSpace(spec.ContentType) != "application/json" || len(spec.Files) != 0 {
			return errTeamPricingMismatch
		}
		raw, err := json.Marshal(spec.Body)
		if err != nil || json.Unmarshal(raw, &body) != nil {
			return errTeamPricingMismatch
		}
		if config.InterfaceType == string(model.ChannelInterfaceNewAPIVideoReferences) {
			if len(spec.Query) != 0 {
				return errTeamPricingMismatch
			}
			body = newAPIVideoReferencePricingBody(body)
		}
	}
	if body["model"] != modelID {
		return errTeamPricingMismatch
	}
	if charge.Kind == "audio" {
		return g.checkAudioSpec(ctx, config, spec, body, charge)
	}
	if charge.Kind == "image" {
		if charge.ImageReferenceSnapshot != "" || charge.HasMask || (config.TransparentBackground == "true") != charge.TransparentBackground || config.InterfaceType != string(model.ChannelInterfaceOpenAIImage) || (spec.Path != "/images/generations" && spec.Path != "/v1/images/generations") || body["size"] != charge.Resolution || body["quality"] != charge.Quality || body["n"] != float64(1) {
			return errTeamPricingMismatch
		}
		var task model.Task
		if err := g.repo.DB().WithContext(ctx).Select("input_json").Where("id = ? AND user_id = ?", charge.TaskID, charge.TeamID).First(&task).Error; err != nil {
			return err
		}
		var admitted struct {
			Prompt string `json:"prompt"`
			Config struct {
				SystemPrompt string `json:"systemPrompt"`
			} `json:"config"`
		}
		if json.Unmarshal([]byte(task.InputJSON), &admitted) != nil || config.SystemPrompt != admitted.Config.SystemPrompt || body["prompt"] != WithSystemPrompt(config, admitted.Prompt) {
			return errTeamPricingMismatch
		}
		for key, value := range body {
			switch key {
			case "model", "prompt", "size", "quality", "n":
			case "response_format":
				if value != "b64_json" && value != "url" {
					return errTeamPricingMismatch
				}
			case "output_format":
				if value != "png" {
					return errTeamPricingMismatch
				}
			case "background":
				if !charge.TransparentBackground || value != "transparent" {
					return errTeamPricingMismatch
				}
			default:
				return errTeamPricingMismatch
			}
		}
		if charge.TransparentBackground && body["background"] != "transparent" {
			return errTeamPricingMismatch
		}
		return nil
	}
	path := teamDirectVideoPath(model.ChannelInterfaceType(config.InterfaceType))
	if charge.Kind != "video" || path == "" || spec.Path != path || body["generate_audio"] != charge.GenerateAudio {
		return errTeamPricingMismatch
	}
	for key := range body {
		switch key {
		case "model", "prompt", "seconds", "aspect_ratio", "resolution", "generate_audio", "image_urls", "video_urls", "audio_urls":
		default:
			return errTeamPricingMismatch
		}
	}
	var task model.Task
	if err := g.repo.DB().WithContext(ctx).Select("input_json").Where("id = ? AND user_id = ?", charge.TaskID, charge.TeamID).First(&task).Error; err != nil {
		return err
	}
	var admitted struct {
		model.TeamMediaReferences
		Prompt string `json:"prompt"`
		Config struct {
			Size          string `json:"size"`
			GenerateAudio string `json:"videoGenerateAudio"`
		} `json:"config"`
	}
	if json.Unmarshal([]byte(task.InputJSON), &admitted) != nil || body["prompt"] != admitted.Prompt {
		return errTeamPricingMismatch
	}
	snapshot := admitted.TeamMediaReferences.Snapshot()
	if (charge.MediaReferenceSnapshot != "" && charge.MediaReferenceSnapshot != snapshot) || (charge.GenerateAudio && snapshot != "" && charge.MediaReferenceSnapshot == "") {
		return errTeamPricingMismatch
	}
	generateAudio := admitted.Config.GenerateAudio
	if (generateAudio != "" && generateAudio != "false" && generateAudio != "true") || (generateAudio == "true") != charge.GenerateAudio {
		return errTeamPricingMismatch
	}
	aspectRatio := strings.TrimSpace(admitted.Config.Size)
	if aspectRatio == "" {
		aspectRatio = "16:9"
	}
	if (aspectRatio != "16:9" && aspectRatio != "9:16") || (charge.AspectRatio != "" && charge.AspectRatio != aspectRatio) || body["aspect_ratio"] != aspectRatio {
		return errTeamPricingMismatch
	}
	for _, group := range []struct {
		key        string
		references []model.TeamMediaReference
	}{
		{"image_urls", admitted.Images},
		{"video_urls", admitted.Videos},
		{"audio_urls", admitted.Audios},
	} {
		entry, present := body[group.key]
		if len(group.references) == 0 {
			if present {
				return errTeamPricingMismatch
			}
			continue
		}
		values, ok := entry.([]any)
		if !ok || len(values) != len(group.references) {
			return errTeamPricingMismatch
		}
		for index, item := range group.references {
			value, ok := values[index].(string)
			if !ok || strings.TrimSpace(value) == "" || !strings.HasPrefix(item.StorageKey, "resource:") {
				return errTeamPricingMismatch
			}
		}
	}
	resolution, ok := body["resolution"].(string)
	if !ok || !strings.EqualFold(strings.TrimSpace(resolution), charge.Resolution) {
		return errTeamPricingMismatch
	}
	seconds, ok := body["seconds"].(string)
	if !ok {
		return errTeamPricingMismatch
	}
	duration, err := strconv.ParseInt(strings.TrimSpace(seconds), 10, 64)
	if err != nil || duration <= 0 || duration > 3600 || duration*1000 != charge.DurationMs {
		return errTeamPricingMismatch
	}
	return nil
}
