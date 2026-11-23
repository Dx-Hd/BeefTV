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

// ValidateTeamCharacterVideoFrameCapability checks discovery independently of
// cached runtime/catalog capabilities, including before a manual resubmission.
func ValidateTeamCharacterVideoFrameCapability(input Input, live beeftv.MediaModelCapability) error {
	plan, err := TeamVideoFrameInputPlan(input)
	if err != nil || input.TeamCharacterContext == nil || plan.FrameRoles == "" || !teamCharacterFrameCapability(input.Config, plan) {
		return errTeamPricingMismatch
	}
	normalized, ok := modelcatalog.NormalizeVersionedVideoCapability(live.VideoCapabilities, live.VideoCapabilitiesVersion)
	if !ok || live.VideoCapabilitiesVersion != *input.Config.VideoCapabilitiesVersion {
		return errTeamPricingMismatch
	}
	raw, err := json.Marshal(normalized)
	var profile modelcatalog.VideoCapabilityConfig
	if err != nil || json.Unmarshal(raw, &profile) != nil {
		return errTeamPricingMismatch
	}
	config := input.Config
	config.CapabilityConfig = &modelcatalog.ModelCapabilityConfig{Video: &profile}
	if !teamCharacterFrameCapability(config, plan) || !TeamManagedVideoAudioCompatible(config) {
		return errTeamPricingMismatch
	}
	return nil
}

// Counts are emitted occurrences, not unique upload sources. Both the frozen
// catalog and the live declaration must accept this exact operation/role tuple.
func teamCharacterFrameCapability(config Config, plan TeamVideoFramePlan) bool {
	if config.VideoCapabilitiesVersion == nil || strings.TrimSpace(*config.VideoCapabilitiesVersion) == "" || config.CapabilityConfig == nil || !modelcatalog.VideoFrameRolesSupported(config.CapabilityConfig.Video, plan.Operation, plan.FrameRoles) {
		return false
	}
	probe := modelcatalog.TaskInput{DeferReferenceMetadata: true, Config: modelcatalog.TaskConfig{VideoCapabilitiesVersion: config.VideoCapabilitiesVersion, CapabilityConfig: config.CapabilityConfig}, Metadata: map[string]any{"videoEditOperation": plan.Operation}}
	for _, item := range plan.References {
		switch item.Kind {
		case "image":
			probe.ReferenceImages = append(probe.ReferenceImages, modelcatalog.MediaRef{})
		case "video":
			probe.ReferenceVideos = append(probe.ReferenceVideos, modelcatalog.MediaRef{})
		case "audio":
			probe.ReferenceAudios = append(probe.ReferenceAudios, modelcatalog.MediaRef{})
		default:
			return false
		}
	}
	return modelcatalog.ValidateVideoReferenceMedia(config.CapabilityConfig.Video, probe) == nil
}

func (g *TeamPricingGuard) checkManagedFramedVideo(ctx context.Context, config Config, request beeftv.MediaRequest, refs []beeftv.LocalMediaReference, charge *model.TeamGenerationCharge) error {
	advanced := strings.HasPrefix(charge.MediaReferenceSnapshot, "video-frames-v2:")
	channelID, modelID := modelcatalog.SplitModelKey(charge.ModelKey)
	if charge.Status != "reserved" || charge.Kind != "video" || channelID != beeftv.ChannelID || !managedConnection(config) || config.MediaProtocolVersion != beeftv.MediaProtocolVersion || config.Model != modelID || request.Model != modelID || request.TaskRef == "" || request.TaskRef != SubmissionKeyFromContext(ctx) || request.MediaType != "video" || (!advanced && request.Operation != "image_to_video") || (advanced && request.Operation != "image_to_video" && request.Operation != "reference_to_video") || len(request.Input.References) != 0 || charge.HasMask || charge.TransparentBackground {
		return errTeamPricingMismatch
	}
	for key := range request.Options {
		switch key {
		case "seconds", "resolution", "aspect_ratio", "generate_audio":
		case "middle_frame_time":
			if !advanced {
				return errTeamPricingMismatch
			}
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
	var admitted Input
	if json.Unmarshal([]byte(task.InputJSON), &admitted) != nil || admitted.Config.Model != modelID || admitted.Config.CredentialRef != beeftv.CredentialRef || admitted.Config.MediaProtocolVersion != beeftv.MediaProtocolVersion || strings.TrimSpace(admitted.Config.SystemPrompt) != "" || strings.TrimSpace(config.SystemPrompt) != "" || request.Input.Prompt != admitted.Prompt {
		return errTeamPricingMismatch
	}
	for key := range admitted.Metadata {
		switch key {
		case "nodeId", "sourceNodeId", "outputNodeIds", "source", "clientOperationId", "assistantProductionTargetHash", "videoEditOperation", "videoStartFrameNodeId":
		case "videoEndFrameNodeId", "videoMiddleFrameNodeId", "videoMiddleFrameTime", "videoReferenceOrder":
			if !advanced {
				return errTeamPricingMismatch
			}
		default:
			return errTeamPricingMismatch
		}
	}
	if admitted.Config.VideoWatermark != "" || admitted.Config.VideoDraft != "" || admitted.Config.VideoReturnLastFrame != "" || config.VideoWatermark != "" || config.VideoDraft != "" || config.VideoReturnLastFrame != "" || (admitted.Config.Count != "" && admitted.Config.Count != "1") || (config.Count != "" && config.Count != "1") {
		return errTeamPricingMismatch
	}
	admittedSeconds, err := strconv.ParseFloat(strings.TrimSpace(admitted.Config.VideoSeconds), 64)
	configuredSeconds, configErr := strconv.ParseFloat(strings.TrimSpace(config.VideoSeconds), 64)
	if err != nil || configErr != nil || admittedSeconds != seconds || configuredSeconds != seconds || admitted.Config.Size != aspect || config.Size != aspect || admitted.Config.VideoGenerateAudio != strconv.FormatBool(audio) || config.VideoGenerateAudio != strconv.FormatBool(audio) || !samePricedVideoResolution(admitted.Config.VQuality, charge.Resolution) || !samePricedVideoResolution(config.VQuality, charge.Resolution) {
		return errTeamPricingMismatch
	}
	plan, err := TeamVideoFrameInputPlan(admitted)
	if err != nil || request.Operation != plan.Operation {
		return errTeamPricingMismatch
	}
	if admitted.TeamCharacterContext != nil && plan.FrameRoles != "" {
		if !teamCharacterFrameCapability(admitted.Config, plan) || !teamCharacterFrameCapability(config, plan) || *admitted.Config.VideoCapabilitiesVersion != *config.VideoCapabilitiesVersion {
			return errTeamPricingMismatch
		}
	}
	var snapshot string
	if advanced {
		snapshot, err = plan.Snapshot()
		value, present := request.Options["middle_frame_time"]
		if plan.MiddleFrameTime == nil {
			if present {
				return errTeamPricingMismatch
			}
		} else if actual, ok := value.(float64); !present || !ok || actual != *plan.MiddleFrameTime || actual >= seconds {
			return errTeamPricingMismatch
		}
	} else {
		snapshot, err = TeamVideoFirstFrameInputSnapshot(admitted)
	}
	if err != nil || snapshot != charge.MediaReferenceSnapshot || len(plan.References) != len(refs) {
		return errTeamPricingMismatch
	}
	sources := make(map[string]Media)
	for _, group := range [][]Media{admitted.ReferenceImages, admitted.ReferenceVideos, admitted.ReferenceAudios} {
		for _, item := range group {
			sources[item.ID] = item
		}
	}
	for index, item := range plan.References {
		ref, source := refs[index], sources[item.NodeID]
		if ref.Kind != item.Kind || ref.Role != item.Role || ref.StorageKey != item.StorageKey || ref.URL != "" || ref.DataURL != "" || ref.MIME != source.MimeType {
			return errTeamPricingMismatch
		}
		var resource model.Resource
		if err := g.repo.DB().WithContext(ctx).Select("id", "mime_type").Where("id = ? AND user_id = ? AND kind = ? AND status = ?", strings.TrimPrefix(item.StorageKey, "resource:"), charge.TeamID, item.Kind, model.ResourceStatusReady).First(&resource).Error; err != nil || (ref.MIME != "" && ref.MIME != resource.MimeType) {
			return errTeamPricingMismatch
		}
	}
	return nil
}
