package team

import (
	"encoding/json"
	"errors"
	"strconv"
	"strings"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"

	"gorm.io/gorm"
)

type ModelCatalog struct {
	Models []CatalogModel `json:"models"`
}

type CatalogModel struct {
	ModelKey                 string                              `json:"modelKey"`
	DisplayName              string                              `json:"displayName"`
	Capability               string                              `json:"capability"`
	Protocol                 model.ChannelInterfaceType          `json:"protocol"`
	CapabilityConfig         *modelcatalog.ModelCapabilityConfig `json:"capabilityConfig,omitempty"`
	CanvasReferenceLimits    *CanvasReferenceLimits              `json:"canvasReferenceLimits,omitempty"`
	VideoCapabilitiesVersion *string                             `json:"videoCapabilitiesVersion,omitempty"`
	SupportsFirstFrame       *bool                               `json:"supportsFirstFrame,omitempty"`
	AudioOptions             *CatalogAudioOptions                `json:"audioOptions,omitempty"`
}

// CanvasReferenceLimits describes the model's configured graph inputs when the
// selected submission protocol can transmit fewer references.
type CanvasReferenceLimits struct {
	MaxImages       int `json:"maxImages"`
	MaxVideos       int `json:"maxVideos"`
	MaxAudios       int `json:"maxAudios"`
	TotalReferences int `json:"totalReferences,omitempty"`
}

type CatalogAudioOptions struct {
	DefaultVoice          string                          `json:"defaultVoice"`
	DefaultFormat         string                          `json:"defaultFormat"`
	AllowCustomVoice      bool                            `json:"allowCustomVoice"`
	Speed                 modelcatalog.AudioSpeedOptions  `json:"speed"`
	Voices                []modelcatalog.AudioVoiceOption `json:"voices"`
	InstructionsSupported bool                            `json:"instructionsSupported"`
}

type catalogModelKey struct {
	kind string
	key  string
}

func authorizeModelCatalog(db *gorm.DB, token, teamID string) error {
	member, err := authenticate(db, token)
	if err != nil {
		return err
	}
	if member.TeamID != teamID {
		return ErrForbidden
	}
	_, err = authorize(db, teamID, Principal{MemberID: member.ID}, RoleAdmin, RoleEditor, RoleViewer)
	return err
}

func (g *Generation) ModelCatalog(token, teamID string) (ModelCatalog, error) {
	result := ModelCatalog{Models: []CatalogModel{}}
	if err := authorizeModelCatalog(g.db, token, teamID); err != nil {
		return result, err
	}
	if g.binder == nil {
		return result, errors.New("模型目录不可用")
	}
	domain := g.binder.BindDomain(nil)
	reader, ok := domain.(operations.ModelCatalogReader)
	if !ok {
		return result, errors.New("模型目录不可用")
	}
	catalog, err := reader.AgentModelCatalog()
	if err != nil {
		return result, err
	}
	if catalog == nil {
		return result, errors.New("模型目录不可用")
	}
	candidates := make([]CatalogModel, 0)
	candidateKeys := make(map[catalogModelKey]CatalogModel)
	if catalog.Source == modelcatalog.CatalogSourceSystem {
		for _, channel := range catalog.Channels {
			channelID := strings.TrimSpace(channel.ID)
			if channelID == "" {
				continue
			}
			for _, item := range channel.Models {
				modelID := strings.TrimSpace(item.ModelKey)
				if !item.Available || modelID == "" || (item.Capability != "image" && item.Capability != "video" && item.Capability != "audio") {
					continue
				}
				if channelID != beeftv.ChannelID && !generation.TeamDirectProtocolSupported(item.Capability, item.Protocol) {
					continue
				}
				key := catalogModelKey{kind: item.Capability, key: channelID + "::" + modelID}
				if _, exists := candidateKeys[key]; exists {
					continue
				}
				projected, valid := projectCatalogModel(key.key, item)
				if !valid {
					continue
				}
				candidateKeys[key] = projected
				candidates = append(candidates, projected)
			}
		}
	}
	priced := make(map[catalogModelKey]bool)
	err = g.db.Transaction(func(tx *gorm.DB) error {
		if err := authorizeModelCatalog(tx, token, teamID); err != nil {
			return err
		}
		if len(candidates) == 0 {
			return nil
		}
		return collectCatalogPricedModels(points.New(tx), candidateKeys, priced)
	})
	if err != nil {
		return result, err
	}
	for _, item := range candidates {
		key := catalogModelKey{kind: item.Capability, key: item.ModelKey}
		if !priced[key] {
			continue
		}
		choice, err := domain.ResolveAssistantGenerationModel(item.Capability, item.ModelKey)
		if err != nil {
			return ModelCatalog{Models: []CatalogModel{}}, err
		}
		if !choice.KindMismatch && choice.ModelKey == item.ModelKey {
			result.Models = append(result.Models, item)
		}
	}
	return result, nil
}

func validateManagedVideoAudioQuote(domain operations.Domain, modelKey, audio string) error {
	channelID, modelID := modelcatalog.SplitModelKey(modelKey)
	if channelID != beeftv.ChannelID {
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
		for _, item := range channel.Models {
			if !item.Available || item.ModelKey != modelID || item.Capability != "video" {
				continue
			}
			if item.VideoCapabilitiesVersion == nil || strings.TrimSpace(*item.VideoCapabilitiesVersion) == "" {
				return nil
			}
			raw, err := json.Marshal(item.CapabilityConfig["video"])
			if err != nil {
				return ErrGenerationMode
			}
			video, valid := modelcatalog.NormalizeVersionedVideoCapability(raw, *item.VideoCapabilitiesVersion)
			if !valid {
				return ErrGenerationMode
			}
			settings, ok := video["generateAudio"].(map[string]any)
			if !ok {
				return ErrGenerationMode
			}
			supported, supportOK := settings["supported"].(bool)
			defaultValue, defaultOK := settings["default"].(bool)
			if !supportOK || !defaultOK || (!supported && (audio == "true") != defaultValue) {
				return ErrGenerationMode
			}
			return nil
		}
	}
	return ErrGenerationMode
}

func validateManagedVideoFrameQuote(domain operations.Domain, target points.Target) error {
	channelID, modelID := modelcatalog.SplitModelKey(target.ModelKey)
	reader, ok := domain.(operations.ModelCatalogReader)
	if channelID != beeftv.ChannelID || !ok {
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
		for _, item := range channel.Models {
			if item.Available && item.Capability == "video" && item.ModelKey == modelID {
				projected, valid := projectCatalogModel(target.ModelKey, item)
				if valid && catalogVideoReferenceCountsSupported(projected, target) {
					return nil
				}
				return ErrGenerationMode
			}
		}
	}
	return ErrGenerationMode
}

func projectCatalogModel(key string, item modelcatalog.PublicChannelModel) (CatalogModel, bool) {
	result := CatalogModel{ModelKey: key, DisplayName: item.DisplayName, Capability: item.Capability, Protocol: item.Protocol}
	if item.CapabilityConfig != nil {
		raw, err := json.Marshal(item.CapabilityConfig)
		if err != nil {
			return CatalogModel{}, false
		}
		config, err := modelcatalog.DecodeModelCapabilityConfig(string(raw))
		if err != nil {
			return CatalogModel{}, false
		}
		config.Text = nil
		if item.Capability != "image" {
			config.Image = nil
		}
		if item.Capability != "video" {
			config.Video = nil
		}
		result.CapabilityConfig = config
	}
	channelID, modelID := modelcatalog.SplitModelKey(key)
	if item.Capability == "video" && channelID != beeftv.ChannelID && (item.Protocol == model.ChannelInterfaceNewAPIVideo || item.Protocol == model.ChannelInterfaceNewAPIVideoReferences) {
		if result.CapabilityConfig == nil || result.CapabilityConfig.Video == nil {
			result.CapabilityConfig = modelcatalog.DefaultModelCapabilityConfigForModel(string(item.Protocol), modelID)
		}
		video := result.CapabilityConfig.Video
		refs := video.References
		result.CanvasReferenceLimits = &CanvasReferenceLimits{
			MaxImages: refs.MaxImages, MaxVideos: refs.MaxVideos, MaxAudios: refs.MaxAudios, TotalReferences: refs.TotalReferences,
		}
		if item.Protocol == model.ChannelInterfaceNewAPIVideo {
			video.References.MaxImages = min(video.References.MaxImages, 1)
			video.References.TotalReferences = 1
		}
		video.References.MaxVideos, video.References.MaxAudios = 0, 0
		video.Operations = []string{"text_to_video"}
		if video.References.MaxImages > 0 {
			video.Operations = append(video.Operations, "image_to_video")
		}
		if item.Protocol == model.ChannelInterfaceNewAPIVideoReferences && video.References.MaxImages > 1 {
			video.Operations = append(video.Operations, "reference_to_video")
		}
		video.DefaultOperation = "text_to_video"
		video.OperationReferences = nil
		video.OperationFrameRoles = nil
		video.Draft.Supported = false
		video.ReturnLastFrame.Supported = false
	}
	if item.Capability == "video" && channelID != beeftv.ChannelID && result.CapabilityConfig != nil && result.CapabilityConfig.Video != nil {
		result.CapabilityConfig.Video.OperationFrameRoles = nil
	}
	if item.Capability == "video" && channelID == beeftv.ChannelID && item.VideoCapabilitiesVersion != nil && strings.TrimSpace(*item.VideoCapabilitiesVersion) != "" {
		raw, err := json.Marshal(item.CapabilityConfig["video"])
		if err != nil {
			return CatalogModel{}, false
		}
		if _, valid := modelcatalog.NormalizeVersionedVideoCapability(raw, *item.VideoCapabilitiesVersion); !valid {
			return CatalogModel{}, false
		}
		result.VideoCapabilitiesVersion = item.VideoCapabilitiesVersion
	}
	if item.Capability == "video" {
		supportsFirstFrame := catalogModelSupportsFirstFrame(channelID, result.CapabilityConfig)
		result.SupportsFirstFrame = &supportsFirstFrame
	}
	if item.Capability == "audio" && item.AudioOptions != nil {
		options := item.AudioOptions
		result.AudioOptions = &CatalogAudioOptions{
			DefaultVoice: options.DefaultVoice, DefaultFormat: options.DefaultFormat,
			AllowCustomVoice: options.AllowCustomVoice, Speed: options.Speed, Voices: options.Voices,
			InstructionsSupported: options.InstructionsSupported,
		}
	}
	return result, true
}

func catalogModelSupportsFirstFrame(channelID string, capabilityConfig *modelcatalog.ModelCapabilityConfig) bool {
	if channelID != beeftv.ChannelID || capabilityConfig == nil || capabilityConfig.Video == nil {
		return false
	}
	for _, op := range capabilityConfig.Video.Operations {
		if strings.TrimSpace(op) == "image_to_video" {
			return true
		}
	}
	return false
}

func collectCatalogPricedModels(service *points.Service, candidates map[catalogModelKey]CatalogModel, priced map[catalogModelKey]bool) error {
	targets := make([]points.Target, 0)
	add := func(target points.Target) {
		if _, exists := candidates[catalogModelKey{kind: target.Kind, key: target.ModelKey}]; exists {
			targets = append(targets, target)
		}
	}
	videoRates, err := service.PublicRates()
	if err != nil {
		return err
	}
	for _, rate := range videoRates {
		item, exists := candidates[catalogModelKey{kind: "video", key: rate.ModelKey}]
		if !exists {
			continue
		}
		audio, fixedAudio := false, false
		if item.VideoCapabilitiesVersion != nil && item.CapabilityConfig != nil && item.CapabilityConfig.Video != nil {
			setting := item.CapabilityConfig.Video.GenerateAudio
			fixedAudio = !setting.Supported
			audio = fixedAudio && setting.Default
		}
		for _, counts := range catalogVideoFlatReferenceCounts(item, rate) {
			target := points.Target{Kind: "video", ModelKey: rate.ModelKey, ReferenceImages: counts[0], ReferenceVideos: counts[1], ReferenceAudios: counts[2], Parameters: map[string]string{"vquality": rate.Resolution, "seconds": "1", "size": "16:9", "generateAudio": strconv.FormatBool(audio)}}
			if catalogVideoReferenceCountsSupported(item, target) {
				add(target)
			}
		}
		for _, reference := range rate.ReferenceRates {
			if fixedAudio && reference.GenerateAudio != audio {
				continue
			}
			target := points.Target{Kind: "video", ModelKey: rate.ModelKey, ReferenceImages: reference.ReferenceImages, ReferenceVideos: reference.ReferenceVideos, ReferenceAudios: reference.ReferenceAudios, Parameters: map[string]string{"vquality": rate.Resolution, "seconds": "1", "size": "16:9", "generateAudio": strconv.FormatBool(reference.GenerateAudio), "videoFrameRoles": reference.FrameRoles, "videoFrameOperation": reference.Operation}}
			if catalogVideoReferenceCountsSupported(item, target) {
				add(target)
			}
		}
	}
	imageRates, err := service.PublicImageRates()
	if err != nil {
		return err
	}
	for _, rate := range imageRates {
		add(points.Target{Kind: "image", ModelKey: rate.ModelKey, Parameters: map[string]string{"size": rate.Size, "quality": rate.Quality}})
	}
	audioRates, err := service.PublicAudioRates()
	if err != nil {
		return err
	}
	for _, rate := range audioRates {
		channelID, _ := modelcatalog.SplitModelKey(rate.ModelKey)
		if channelID == beeftv.ChannelID && rate.Format != "mp3" {
			continue
		}
		add(points.Target{Kind: "audio", ModelKey: rate.ModelKey, Text: "x", Parameters: map[string]string{"audioVoice": rate.Voice, "audioFormat": rate.Format}})
	}
	valid, err := service.Quotable(targets)
	if err != nil {
		return err
	}
	for i, target := range targets {
		if valid[i] {
			priced[catalogModelKey{kind: target.Kind, key: target.ModelKey}] = true
		}
	}
	return nil
}
