package generation

import (
	"context"
	"encoding/json"
	"math"
	"strconv"
	"strings"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
)

func (g *TeamPricingGuard) checkManagedVideo(ctx context.Context, config Config, request beeftv.MediaRequest, refs []beeftv.LocalMediaReference) error {
	charge, err := g.charge(ctx)
	if err != nil || charge == nil {
		return err
	}
	if err := g.checkManagedVideoCharge(ctx, config, request, refs, charge); err != nil {
		return err
	}
	recordTeamManagedVideoWitness(ctx, charge)
	return nil
}

func (g *TeamPricingGuard) checkManagedVideoCharge(ctx context.Context, config Config, request beeftv.MediaRequest, refs []beeftv.LocalMediaReference, charge *model.TeamGenerationCharge) error {
	if strings.HasPrefix(charge.MediaReferenceSnapshot, "first-frame-v1:") || strings.HasPrefix(charge.MediaReferenceSnapshot, "video-frames-v2:") {
		return g.checkManagedFramedVideo(ctx, config, request, refs, charge)
	}
	channelID, modelID := modelcatalog.SplitModelKey(charge.ModelKey)
	if charge.Status != "reserved" || charge.Kind != "video" || channelID != beeftv.ChannelID || !managedConnection(config) || config.MediaProtocolVersion != beeftv.MediaProtocolVersion || config.Model != modelID || request.Model != modelID || request.TaskRef == "" || request.TaskRef != SubmissionKeyFromContext(ctx) || request.MediaType != "video" || len(request.Input.References) != 0 || charge.HasMask || charge.TransparentBackground {
		return errTeamPricingMismatch
	}
	for key := range request.Options {
		switch key {
		case "seconds", "resolution", "aspect_ratio", "generate_audio":
		default:
			return errTeamPricingMismatch
		}
	}
	seconds, ok := request.Options["seconds"].(float64)
	if !ok || math.IsNaN(seconds) || math.IsInf(seconds, 0) || seconds <= 0 || seconds > 3600 || math.Abs(seconds*1000-float64(charge.DurationMs)) >= 0.000001 {
		return errTeamPricingMismatch
	}
	resolution, ok := request.Options["resolution"].(string)
	if !ok || charge.Resolution == "" || !strings.EqualFold(strings.TrimSpace(resolution), charge.Resolution) {
		return errTeamPricingMismatch
	}
	aspect, ok := request.Options["aspect_ratio"].(string)
	if !ok || (aspect != "16:9" && aspect != "9:16") || aspect != charge.AspectRatio {
		return errTeamPricingMismatch
	}
	var task model.Task
	if err := g.repo.DB().WithContext(ctx).Select("input_json").Where("id = ? AND user_id = ?", charge.TaskID, charge.TeamID).First(&task).Error; err != nil {
		return err
	}
	audio, ok := teamManagedVideoAudio(request.Options, charge, config, task.InputJSON)
	if !ok {
		return errTeamPricingMismatch
	}
	var admitted struct {
		Mode   string `json:"mode"`
		Prompt string `json:"prompt"`
		Config struct {
			Model                string `json:"model"`
			CredentialRef        string `json:"credentialRef"`
			MediaProtocolVersion string `json:"mediaProtocolVersion"`
			Size                 string `json:"size"`
			Seconds              string `json:"videoSeconds"`
			Resolution           string `json:"vquality"`
			GenerateAudio        string `json:"videoGenerateAudio"`
			Watermark            string `json:"videoWatermark"`
			Draft                string `json:"videoDraft"`
			ReturnLastFrame      string `json:"videoReturnLastFrame"`
			Count                string `json:"count"`
			SystemPrompt         string `json:"systemPrompt"`
		} `json:"config"`
		Images   []Media                    `json:"referenceImages"`
		Videos   []Media                    `json:"referenceVideos"`
		Audios   []Media                    `json:"referenceAudios"`
		Mask     *Media                     `json:"mask"`
		Metadata map[string]json.RawMessage `json:"metadata"`
	}
	if json.Unmarshal([]byte(task.InputJSON), &admitted) != nil || admitted.Mode != "video" || admitted.Config.Model != modelID || admitted.Config.CredentialRef != beeftv.CredentialRef || admitted.Config.MediaProtocolVersion != beeftv.MediaProtocolVersion || admitted.Mask != nil || strings.TrimSpace(admitted.Config.SystemPrompt) != "" || strings.TrimSpace(config.SystemPrompt) != "" || request.Input.Prompt != admitted.Prompt {
		return errTeamPricingMismatch
	}
	for key := range admitted.Metadata {
		switch key {
		case "nodeId", "sourceNodeId", "outputNodeIds", "source", "clientOperationId", "assistantProductionTargetHash":
		default:
			return errTeamPricingMismatch
		}
	}
	if admitted.Config.Watermark != "" || admitted.Config.Draft != "" || admitted.Config.ReturnLastFrame != "" || config.VideoWatermark != "" || config.VideoDraft != "" || config.VideoReturnLastFrame != "" || (admitted.Config.Count != "" && admitted.Config.Count != "1") || (config.Count != "" && config.Count != "1") {
		return errTeamPricingMismatch
	}
	admittedSeconds, err := strconv.ParseFloat(strings.TrimSpace(admitted.Config.Seconds), 64)
	configuredSeconds, configErr := strconv.ParseFloat(strings.TrimSpace(config.VideoSeconds), 64)
	if err != nil || configErr != nil || admittedSeconds != seconds || configuredSeconds != seconds || admitted.Config.Size != aspect || config.Size != aspect || admitted.Config.GenerateAudio != strconv.FormatBool(audio) || config.VideoGenerateAudio != strconv.FormatBool(audio) || !samePricedVideoResolution(admitted.Config.Resolution, charge.Resolution) || !samePricedVideoResolution(config.VQuality, charge.Resolution) {
		return errTeamPricingMismatch
	}
	groups := []struct {
		kind  string
		items []Media
	}{{"image", admitted.Images}, {"video", admitted.Videos}, {"audio", admitted.Audios}}
	var snapshot model.TeamMediaReferences
	index := 0
	for _, group := range groups {
		if len(group.items) > 16 {
			return errTeamPricingMismatch
		}
		for _, item := range group.items {
			if index >= len(refs) {
				return errTeamPricingMismatch
			}
			ref := refs[index]
			index++
			key := item.StorageKey
			if !strings.HasPrefix(key, "resource:") || strings.TrimPrefix(key, "resource:") == "" || ref.Kind != group.kind || ref.Role != "reference" || ref.StorageKey != key || ref.URL != "" || ref.DataURL != "" || item.URL != "" || item.DataURL != "" || ref.MIME != item.MimeType {
				return errTeamPricingMismatch
			}
			var resource model.Resource
			if err := g.repo.DB().WithContext(ctx).Select("id", "mime_type").Where("id = ? AND user_id = ? AND kind = ? AND status = ?", strings.TrimPrefix(key, "resource:"), charge.TeamID, group.kind, model.ResourceStatusReady).First(&resource).Error; err != nil || (ref.MIME != "" && ref.MIME != resource.MimeType) {
				return errTeamPricingMismatch
			}
			entry := model.TeamMediaReference{StorageKey: key}
			switch group.kind {
			case "image":
				snapshot.Images = append(snapshot.Images, entry)
			case "video":
				snapshot.Videos = append(snapshot.Videos, entry)
			case "audio":
				snapshot.Audios = append(snapshot.Audios, entry)
			}
		}
	}
	if index != len(refs) || snapshot.Snapshot() != charge.MediaReferenceSnapshot {
		return errTeamPricingMismatch
	}
	operation := "text_to_video"
	if index > 0 {
		operation = "reference_to_video"
	}
	if request.Operation != operation {
		return errTeamPricingMismatch
	}
	return nil
}

func TeamManagedVideoAudioCompatible(config Config) bool {
	if config.VideoCapabilitiesVersion == nil || strings.TrimSpace(*config.VideoCapabilitiesVersion) == "" {
		return true
	}
	if config.CapabilityConfig == nil || config.CapabilityConfig.Video == nil || (config.VideoGenerateAudio != "true" && config.VideoGenerateAudio != "false") {
		return false
	}
	audio := config.CapabilityConfig.Video.GenerateAudio
	return audio.Supported || audio.Default == (config.VideoGenerateAudio == "true")
}

func teamManagedVideoAudio(options map[string]any, charge *model.TeamGenerationCharge, current Config, taskJSON string) (bool, bool) {
	if value, exists := options["generate_audio"]; exists {
		audio, ok := value.(bool)
		if current.VideoCapabilitiesVersion != nil && strings.TrimSpace(*current.VideoCapabilitiesVersion) != "" && (current.CapabilityConfig == nil || current.CapabilityConfig.Video == nil || !current.CapabilityConfig.Video.GenerateAudio.Supported) {
			return false, false
		}
		return audio, ok && audio == charge.GenerateAudio
	}
	var admitted Input
	if json.Unmarshal([]byte(taskJSON), &admitted) != nil || admitted.Config.VideoCapabilitiesVersion == nil || current.VideoCapabilitiesVersion == nil || strings.TrimSpace(*current.VideoCapabilitiesVersion) == "" || *admitted.Config.VideoCapabilitiesVersion != *current.VideoCapabilitiesVersion || admitted.Config.CapabilityConfig == nil || admitted.Config.CapabilityConfig.Video == nil || current.CapabilityConfig == nil || current.CapabilityConfig.Video == nil {
		return false, false
	}
	frozenAudio, currentAudio := admitted.Config.CapabilityConfig.Video.GenerateAudio, current.CapabilityConfig.Video.GenerateAudio
	if frozenAudio != currentAudio || currentAudio.Supported || currentAudio.Default != charge.GenerateAudio || !TeamManagedVideoAudioCompatible(admitted.Config) || !TeamManagedVideoAudioCompatible(current) {
		return false, false
	}
	return charge.GenerateAudio, true
}

func samePricedVideoResolution(value, priced string) bool {
	value = strings.ToLower(strings.TrimSpace(value))
	priced = strings.ToLower(strings.TrimSpace(priced))
	if value != "" && value[len(value)-1] >= '0' && value[len(value)-1] <= '9' {
		if _, err := strconv.Atoi(value); err == nil && len(value) >= 3 && len(value) <= 4 {
			value += "p"
		}
	}
	return value == priced
}
