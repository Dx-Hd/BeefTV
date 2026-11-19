package generation

import (
	"context"
	"encoding/json"
	"strings"
	"unicode/utf8"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
)

func (g *TeamPricingGuard) checkManagedAudio(ctx context.Context, config Config, request beeftv.MediaRequest, refs []beeftv.LocalMediaReference) error {
	charge, err := g.charge(ctx)
	if err != nil || charge == nil {
		return err
	}
	channelID, modelID := modelcatalog.SplitModelKey(charge.ModelKey)
	if charge.Status != "reserved" || charge.Kind != "audio" || channelID != beeftv.ChannelID || !managedConnection(config) || config.MediaProtocolVersion != beeftv.MediaProtocolVersion || config.Model != modelID || request.Model != modelID || request.TaskRef == "" || request.TaskRef != SubmissionKeyFromContext(ctx) || request.MediaType != "audio" || request.Operation != "synthesize" || len(request.Input.References) != 0 || charge.AudioFormat != "mp3" || config.AudioFormat != charge.AudioFormat || strings.TrimSpace(config.AudioInstructions) != "" {
		return errTeamPricingMismatch
	}
	voice := strings.TrimSpace(charge.AudioVoice)
	if voice == "" || strings.TrimSpace(config.AudioVoice) != voice {
		return errTeamPricingMismatch
	}
	optionVoice, hasVoice := request.Options["voice"]
	if strings.EqualFold(voice, "auto") {
		if hasVoice {
			return errTeamPricingMismatch
		}
	} else if !hasVoice || optionVoice != voice {
		return errTeamPricingMismatch
	}
	for key := range request.Options {
		switch key {
		case "voice", "speed", "pitch", "volume":
		default:
			return errTeamPricingMismatch
		}
	}
	for _, field := range []struct {
		name, priced, configured string
		fallback                 float64
	}{
		{"speed", charge.AudioSpeed, config.AudioSpeed, 1},
		{"pitch", charge.AudioPitch, config.AudioPitch, 0},
		{"volume", charge.AudioVolume, config.AudioVolume, 1},
	} {
		priced, ok := pricedAudioNumber(field.priced, field.fallback)
		configured, configOK := pricedAudioNumber(field.configured, field.fallback)
		actual := field.fallback
		if value, present := request.Options[field.name]; present {
			var numberOK bool
			actual, numberOK = value.(float64)
			if !numberOK {
				return errTeamPricingMismatch
			}
		}
		if !ok || !configOK || (field.name == "speed" && priced <= 0) || priced != configured || actual != priced {
			return errTeamPricingMismatch
		}
	}
	var task model.Task
	if err := g.repo.DB().WithContext(ctx).Select("input_json").Where("id = ? AND user_id = ?", charge.TaskID, charge.TeamID).First(&task).Error; err != nil {
		return err
	}
	var admitted struct {
		Prompt string `json:"prompt"`
		model.TeamMediaReferences
		Config struct {
			Model                string `json:"model"`
			CredentialRef        string `json:"credentialRef"`
			MediaProtocolVersion string `json:"mediaProtocolVersion"`
			AudioVoice           string `json:"audioVoice"`
			AudioFormat          string `json:"audioFormat"`
			AudioSpeed           string `json:"audioSpeed"`
			AudioPitch           string `json:"audioPitch"`
			AudioVolume          string `json:"audioVolume"`
			AudioInstructions    string `json:"audioInstructions"`
		} `json:"config"`
	}
	if json.Unmarshal([]byte(task.InputJSON), &admitted) != nil || admitted.Prompt != request.Input.Prompt || int64(utf8.RuneCountInString(admitted.Prompt)) != charge.TextCharacters || admitted.Config.Model != modelID || admitted.Config.CredentialRef != beeftv.CredentialRef || admitted.Config.MediaProtocolVersion != beeftv.MediaProtocolVersion || strings.TrimSpace(admitted.Config.AudioVoice) != voice || admitted.Config.AudioFormat != charge.AudioFormat || strings.TrimSpace(admitted.Config.AudioInstructions) != "" {
		return errTeamPricingMismatch
	}
	for _, field := range []struct {
		priced, admitted string
		fallback         float64
	}{{charge.AudioSpeed, admitted.Config.AudioSpeed, 1}, {charge.AudioPitch, admitted.Config.AudioPitch, 0}, {charge.AudioVolume, admitted.Config.AudioVolume, 1}} {
		priced, ok := pricedAudioNumber(field.priced, field.fallback)
		value, valid := pricedAudioNumber(field.admitted, field.fallback)
		if !ok || !valid || priced != value {
			return errTeamPricingMismatch
		}
	}
	if len(admitted.Images) != 0 || len(admitted.Videos) != 0 || admitted.Mask != nil || admitted.TeamMediaReferences.Snapshot() != charge.MediaReferenceSnapshot || len(refs) != len(admitted.Audios) {
		return errTeamPricingMismatch
	}
	for index, ref := range refs {
		key := admitted.Audios[index].StorageKey
		if ref.Kind != "audio" || ref.Role != "reference" || !strings.HasPrefix(key, "resource:") || ref.StorageKey != key || ref.URL != "" || ref.DataURL != "" {
			return errTeamPricingMismatch
		}
		var resource model.Resource
		if err := g.repo.DB().WithContext(ctx).Select("id").Where("id = ? AND user_id = ? AND kind = ? AND status = ?", strings.TrimPrefix(key, "resource:"), charge.TeamID, "audio", model.ResourceStatusReady).First(&resource).Error; err != nil {
			return errTeamPricingMismatch
		}
	}
	return nil
}
