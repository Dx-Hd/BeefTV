package team

import (
	"fmt"
	"sort"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"
)

// A priced reference tuple is useful only if at least one advertised operation
// accepts it. The media bytes are checked when a real task is submitted.
func catalogVideoReferenceCountsSupported(item CatalogModel, target points.Target) bool {
	if !points.ValidVideoReferenceCounts(target.ReferenceImages, target.ReferenceVideos, target.ReferenceAudios) {
		return false
	}
	channelID, _ := modelcatalog.SplitModelKey(item.ModelKey)
	if item.CanvasReferenceLimits != nil && channelID != beeftv.ChannelID {
		if item.CapabilityConfig == nil || item.CapabilityConfig.Video == nil {
			return false
		}
		refs := item.CapabilityConfig.Video.References
		return target.Parameters["videoFrameRoles"] == "" && target.Parameters["videoFrameOperation"] == "" &&
			target.ReferenceImages <= refs.MaxImages && target.ReferenceVideos <= refs.MaxVideos && target.ReferenceAudios <= refs.MaxAudios &&
			(refs.TotalReferences == 0 || target.ReferenceImages+target.ReferenceVideos+target.ReferenceAudios <= refs.TotalReferences)
	}
	if (item.VideoCapabilitiesVersion == nil && item.Protocol != model.ChannelInterfaceNewAPIChannel2) || item.CapabilityConfig == nil || item.CapabilityConfig.Video == nil {
		return target.Parameters["videoFrameRoles"] == "" && target.Parameters["videoFrameOperation"] == ""
	}
	profile := item.CapabilityConfig.Video
	if len(profile.Operations) == 0 && item.VideoCapabilitiesVersion == nil {
		return target.ReferenceImages+target.ReferenceVideos+target.ReferenceAudios == 0 && target.Parameters["videoFrameRoles"] == "" && target.Parameters["videoFrameOperation"] == ""
	}
	input := modelcatalog.TaskInput{
		DeferReferenceMetadata: true,
		Config:                 modelcatalog.TaskConfig{VideoCapabilitiesVersion: item.VideoCapabilitiesVersion, CapabilityConfig: item.CapabilityConfig},
		ReferenceImages:        make([]modelcatalog.MediaRef, target.ReferenceImages),
		ReferenceVideos:        make([]modelcatalog.MediaRef, target.ReferenceVideos),
		ReferenceAudios:        make([]modelcatalog.MediaRef, target.ReferenceAudios),
	}
	for _, operation := range profile.Operations {
		if expected := target.Parameters["videoFrameOperation"]; expected != "" && operation != expected {
			continue
		}
		input.Metadata = map[string]any{"videoEditOperation": operation}
		if modelcatalog.ValidateVideoReferenceMedia(profile, input) == nil {
			return true
		}
	}
	return false
}

func validateDirectVideoQuoteReferences(domain operations.Domain, target points.Target) error {
	channelID, modelID := modelcatalog.SplitModelKey(target.ModelKey)
	if channelID == beeftv.ChannelID || target.ReferenceImages+target.ReferenceVideos+target.ReferenceAudios == 0 {
		return nil
	}
	reader, ok := domain.(operations.ModelCatalogReader)
	if !ok {
		return ErrGenerationMode
	}
	catalog, err := reader.AgentModelCatalog()
	if err != nil {
		return err
	}
	if catalog == nil || catalog.Source != modelcatalog.CatalogSourceSystem {
		return ErrGenerationMode
	}
	for _, channel := range catalog.Channels {
		if channel.ID != channelID {
			continue
		}
		for _, model := range channel.Models {
			if model.ModelKey != modelID || model.Capability != "video" || !model.Available || !generation.TeamDirectProtocolSupported("video", model.Protocol) {
				continue
			}
			item, ok := projectCatalogModel(target.ModelKey, model)
			if ok && catalogVideoReferenceCountsSupported(item, target) {
				return nil
			}
			message := "所选视频接口无法发送当前参考素材组合，请选择支持这些素材的模型或接口格式"
			if ok && item.CanvasReferenceLimits != nil && target.Parameters["videoFrameRoles"] == "" && target.Parameters["videoFrameOperation"] == "" {
				refs := item.CapabilityConfig.Video.References
				message = fmt.Sprintf("当前节点引用了 %d 张图、%d 段视频和 %d 段音频。所选接口最多可发送 %d 张图、%d 段视频和 %d 段音频。可保留连线并切换到支持该组合的模型。", target.ReferenceImages, target.ReferenceVideos, target.ReferenceAudios, refs.MaxImages, refs.MaxVideos, refs.MaxAudios)
			}
			return operations.InvalidArg("team_video_references_unsupported", message)
		}
	}
	return ErrGenerationMode
}

// Flat rates can require images even without a separate reference-price row.
// Probe each operation's minimum as well as one optional reference of each kind.
func catalogVideoFlatReferenceCounts(item CatalogModel, rate points.PublicRate) [][3]int {
	images := map[int]bool{0: true}
	if rate.AllowImageReferences {
		images[1] = true
		if item.VideoCapabilitiesVersion != nil && item.CapabilityConfig != nil && item.CapabilityConfig.Video != nil {
			profile := item.CapabilityConfig.Video
			images[profile.References.MinImages] = true
			for _, limits := range profile.OperationReferences {
				if limits.MinImages != nil {
					images[*limits.MinImages] = true
				}
			}
		}
	}
	videoMax, audioMax := 0, 0
	if rate.AllowVideoReferences {
		videoMax = 1
	}
	if rate.AllowAudioReferences {
		audioMax = 1
	}
	imageCounts := make([]int, 0, len(images))
	for image := range images {
		if image >= 0 && image <= 16 {
			imageCounts = append(imageCounts, image)
		}
	}
	sort.Ints(imageCounts)
	counts := make([][3]int, 0, len(imageCounts)*(videoMax+1)*(audioMax+1))
	for _, image := range imageCounts {
		for video := 0; video <= videoMax; video++ {
			for audio := 0; audio <= audioMax; audio++ {
				counts = append(counts, [3]int{image, video, audio})
			}
		}
	}
	return counts
}
