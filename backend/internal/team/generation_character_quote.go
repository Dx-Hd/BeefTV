package team

import (
	"reflect"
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

func hasSelectedCharacter(document map[string]any, target operations.GenerationTarget) bool {
	wanted := make(map[string]bool, len(target.ReferenceNodeIDs))
	for _, id := range target.ReferenceNodeIDs {
		wanted[id] = true
	}
	for _, raw := range arrayValues(document["nodes"]) {
		node, _ := raw.(map[string]any)
		metadata, _ := node["metadata"].(map[string]any)
		id, _ := node["id"].(string)
		if wanted[id] && metadata["workflowKind"] == "character" {
			return true
		}
	}
	return false
}

func hasCharacterTextInput(document map[string]any, nodeID string) bool {
	textNodes := map[string]bool{}
	for _, raw := range arrayValues(document["nodes"]) {
		node, _ := raw.(map[string]any)
		metadata, _ := node["metadata"].(map[string]any)
		if metadata["workflowKind"] == "character" {
			continue
		}
		switch node["type"] {
		case "text", "markdown", "html", "svg":
			if storyboardString(metadata["content"]) != "" || storyboardString(metadata["prompt"]) != "" {
				textNodes[storyboardString(node["id"])] = true
			}
		}
	}
	for _, raw := range arrayValues(document["connections"]) {
		edge, _ := raw.(map[string]any)
		if edge["toNodeId"] == nodeID && textNodes[storyboardString(edge["fromNodeId"])] {
			return true
		}
	}
	return false
}

// A missing capability leaves the budget unknown; it never invents extra
// character views. A declared zero remains a real zero-capacity result.
func characterImageCapacity(domain operations.Domain, modelKey string) (*int, error) {
	reader, ok := domain.(operations.ModelCatalogReader)
	if !ok {
		return nil, nil
	}
	catalog, err := reader.AgentModelCatalog()
	if err != nil || catalog == nil {
		return nil, err
	}
	channelID, modelID := modelcatalog.SplitModelKey(modelKey)
	for _, channel := range catalog.Channels {
		if channel.ID != channelID {
			continue
		}
		for _, item := range channel.Models {
			if !item.Available || item.Capability != "image" || item.ModelKey != modelID || item.CapabilityConfig == nil {
				continue
			}
			projected, valid := projectCatalogModel(modelKey, item)
			if !valid || projected.CapabilityConfig == nil || projected.CapabilityConfig.Image == nil {
				return nil, ErrGenerationMode
			}
			capacity := projected.CapabilityConfig.Image.References.MaxImages
			return &capacity, nil
		}
	}
	return nil, nil
}

// The advertised video operation supplies the capacity; no model-specific
// reference limits are inferred when the server declaration is absent.
func characterVideoCapability(domain operations.Domain, modelKey, operation string) (CatalogModel, int, bool, error) {
	channelID, modelID := modelcatalog.SplitModelKey(modelKey)
	reader, ok := domain.(operations.ModelCatalogReader)
	if channelID != beeftv.ChannelID || !ok {
		return CatalogModel{}, 0, false, ErrGenerationMode
	}
	catalog, err := reader.AgentModelCatalog()
	if err != nil {
		return CatalogModel{}, 0, false, err
	}
	if catalog == nil || catalog.Source != modelcatalog.CatalogSourceSystem {
		return CatalogModel{}, 0, false, ErrGenerationMode
	}
	for _, channel := range catalog.Channels {
		if channel.ID != channelID {
			continue
		}
		for _, item := range channel.Models {
			if !item.Available || item.Capability != "video" || item.ModelKey != modelID {
				continue
			}
			projected, valid := projectCatalogModel(modelKey, item)
			if !valid || projected.VideoCapabilitiesVersion == nil || strings.TrimSpace(*projected.VideoCapabilitiesVersion) == "" || projected.CapabilityConfig == nil || projected.CapabilityConfig.Video == nil {
				return CatalogModel{}, 0, false, ErrGenerationMode
			}
			probe := points.Target{Kind: "video", ModelKey: modelKey, Parameters: map[string]string{"videoFrameOperation": operation}}
			maxImages := 0
			for n := 1; n <= 16; n++ {
				probe.ReferenceImages = n
				if catalogVideoReferenceCountsSupported(projected, probe) {
					maxImages = n
				}
			}
			if maxImages == 0 {
				return CatalogModel{}, 0, false, ErrGenerationMode
			}
			probe.ReferenceImages, probe.ReferenceAudios = maxImages, 1
			return projected, maxImages, catalogVideoReferenceCountsSupported(projected, probe), nil
		}
	}
	return CatalogModel{}, 0, false, ErrGenerationMode
}

// characterVideoReferencePlan uses the transport's own ordering rules. The
// returned slots bind the bytes in the same sequence in which uploads occur.
func characterVideoReferencePlan(metadata map[string]any, references []model.TeamMediaCharacterReference) (generation.TeamVideoFramePlan, []model.TeamMediaCharacterReference, error) {
	input := generation.Input{Mode: "video", Metadata: make(map[string]any, len(metadata)+1)}
	for key, value := range metadata {
		input.Metadata[key] = value
	}
	operation, exists := input.Metadata["videoEditOperation"]
	if exists && operation != nil && operation != "" && operation != "reference_to_video" && operation != "image_to_video" {
		return generation.TeamVideoFramePlan{}, nil, ErrGenerationMode
	}
	if operation == nil || operation == "" {
		input.Metadata["videoEditOperation"] = "reference_to_video"
	}
	byID := make(map[string]model.TeamMediaCharacterReference, len(references))
	for _, ref := range references {
		if _, exists := byID[ref.NodeID]; exists {
			return generation.TeamVideoFramePlan{}, nil, ErrGenerationMode
		}
		byID[ref.NodeID] = ref
		media := generation.Media{ID: ref.NodeID, StorageKey: ref.StorageKey, MimeType: ref.MIME}
		switch ref.Kind {
		case "image":
			input.ReferenceImages = append(input.ReferenceImages, media)
		case "video":
			input.ReferenceVideos = append(input.ReferenceVideos, media)
		case "audio":
			input.ReferenceAudios = append(input.ReferenceAudios, media)
		default:
			return generation.TeamVideoFramePlan{}, nil, ErrGenerationMode
		}
	}
	plan, err := generation.TeamVideoFrameInputPlan(input)
	if err != nil {
		return generation.TeamVideoFramePlan{}, nil, ErrGenerationMode
	}
	// Keep one source per node in the private context. Only the transport plan
	// expands frame occurrences; expanding here would upload/count them twice.
	ordered := make([]model.TeamMediaCharacterReference, 0, len(references))
	seen := make(map[string]bool, len(references))
	for _, item := range plan.References {
		ref, exists := byID[item.NodeID]
		if !exists || item.Kind != ref.Kind || item.StorageKey != ref.StorageKey {
			return generation.TeamVideoFramePlan{}, nil, ErrGenerationMode
		}
		if !seen[item.NodeID] {
			ordered = append(ordered, ref)
			seen[item.NodeID] = true
		}
	}
	return plan, ordered, nil
}

func teamCharacterVideoFramePlan(target operations.GenerationTarget) (generation.TeamVideoFramePlan, error) {
	if target.Kind != "video" || target.TeamCharacterContext == nil {
		return generation.TeamVideoFramePlan{}, ErrGenerationMode
	}
	plan, ordered, err := characterVideoReferencePlan(characterVideoMetadata(target), target.TeamCharacterContext.References)
	if err != nil || !reflect.DeepEqual(ordered, target.TeamCharacterContext.References) {
		return generation.TeamVideoFramePlan{}, ErrGenerationMode
	}
	return plan, nil
}

func characterReferenceCounts(references []model.TeamMediaCharacterReference) (counts [3]int, err error) {
	for _, ref := range references {
		switch ref.Kind {
		case "image":
			counts[0]++
		case "video":
			counts[1]++
		case "audio":
			counts[2]++
		default:
			return counts, ErrGenerationMode
		}
	}
	return counts, nil
}

func characterVideoCountsSupported(video CatalogModel, modelKey, operation string, counts [3]int) bool {
	probe := points.Target{Kind: "video", ModelKey: modelKey, ReferenceImages: counts[0], ReferenceVideos: counts[1], ReferenceAudios: counts[2], Parameters: map[string]string{"videoFrameOperation": operation}}
	return catalogVideoReferenceCountsSupported(video, probe)
}

func characterVideoMetadata(target operations.GenerationTarget) map[string]any {
	metadata := make(map[string]any, len(target.Metadata)+3)
	for key, value := range target.Metadata {
		metadata[key] = value
	}
	for _, key := range []string{"videoStartFrameNodeId", "videoEndFrameNodeId", "videoMiddleFrameNodeId"} {
		if value := target.Parameters[key]; value != "" {
			metadata[key] = value
		}
	}
	return metadata
}

func characterVideoOperation(target operations.GenerationTarget) string {
	if operation, _ := target.Metadata["videoEditOperation"].(string); operation != "" {
		return operation
	}
	return "reference_to_video"
}

func characterVideoControlsAllowed(target operations.GenerationTarget) bool {
	for key := range target.Metadata {
		if key != "videoEditOperation" && key != "videoReferenceOrder" && key != "videoMiddleFrameTime" {
			return false
		}
	}
	if len(characterVideoMetadata(target)) == 0 {
		return true
	}
	return target.Metadata["videoEditOperation"] == "reference_to_video" || target.Metadata["videoEditOperation"] == "image_to_video"
}

func (g *Generation) prepareCharacterQuote(tx *gorm.DB, domain operations.Domain, teamID, canvasID string, document map[string]any, target *operations.GenerationTarget, resolved map[string]string) ([3]int, error) {
	var counts [3]int
	var capacity *int
	var video CatalogModel
	includeVoice := false
	var err error
	if target.Kind == "video" {
		if !characterVideoControlsAllowed(*target) {
			return counts, ErrGenerationMode
		}
		var maxImages int
		video, maxImages, includeVoice, err = characterVideoCapability(domain, target.ModelKey, characterVideoOperation(*target))
		capacity = &maxImages
	} else if target.Kind == "image" {
		capacity, err = characterImageCapacity(domain, target.ModelKey)
	} else {
		return counts, ErrGenerationMode
	}
	if err != nil {
		return counts, err
	}
	resources := &characterMediaResources{tx: tx, domain: g.skillBinder.BindDomain(tx), teamID: teamID}
	var plan *model.TeamMediaCharacterContext
	if capacity == nil {
		plan, err = prepareCharacterMediaPlan(resources, canvasID, document, *target, resolved, includeVoice)
	} else {
		plan, err = prepareCharacterMediaPlan(resources, canvasID, document, *target, resolved, includeVoice, *capacity)
	}
	if err != nil {
		return counts, err
	}
	counts, err = characterReferenceCounts(plan.References)
	if err != nil {
		return counts, err
	}
	if target.Kind == "video" {
		frames, _, planErr := characterVideoReferencePlan(characterVideoMetadata(*target), plan.References)
		if planErr != nil {
			return counts, planErr
		}
		if frames.MiddleFrameTime != nil {
			seconds, err := strconv.ParseFloat(target.Parameters["seconds"], 64)
			if err != nil || !(*frames.MiddleFrameTime < seconds) {
				return counts, ErrGenerationMode
			}
		}
		counts = teamVideoFrameCounts(frames)
		if total := video.CapabilityConfig.Video.References.TotalReferences; total > 0 && counts[0]+counts[1]+counts[2] > total {
			return counts, ErrGenerationMode
		}
		if !characterVideoCountsSupported(video, target.ModelKey, frames.Operation, counts) || (frames.FrameRoles != "" && !modelcatalog.VideoFrameRolesSupported(video.CapabilityConfig.Video, frames.Operation, frames.FrameRoles)) {
			return counts, ErrGenerationMode
		}
	}
	target.TeamCharacterContext, target.Prompt = plan, plan.EffectivePrompt
	return counts, nil
}

func applyCharacterQuoteReferences(target *operations.GenerationTarget, price *points.Quote) error {
	if !price.AllowImageReferences || target.TeamCharacterContext == nil {
		return ErrGenerationPricing
	}
	wanted := make(map[string]bool, len(target.ReferenceNodeIDs))
	for _, id := range target.ReferenceNodeIDs {
		wanted[id] = true
	}
	ordered := make([]string, 0, len(wanted))
	references := model.TeamMediaReferences{}
	keys := make([]string, 0, len(target.TeamCharacterContext.References))
	for _, ref := range target.TeamCharacterContext.References {
		if wanted[ref.NodeID] {
			ordered = append(ordered, ref.NodeID)
			delete(wanted, ref.NodeID)
		}
		reference := model.TeamMediaReference{StorageKey: ref.StorageKey}
		switch ref.Kind {
		case "image":
			references.Images = append(references.Images, reference)
			keys = append(keys, ref.StorageKey)
		case "video":
			references.Videos = append(references.Videos, reference)
		case "audio":
			references.Audios = append(references.Audios, reference)
		default:
			return ErrGenerationMode
		}
	}
	if len(wanted) != 0 {
		return ErrGenerationMode
	}
	target.ReferenceNodeIDs = ordered
	counts := [3]int{len(references.Images), len(references.Videos), len(references.Audios)}
	if target.Kind == "video" {
		plan, err := teamCharacterVideoFramePlan(*target)
		if err != nil {
			return err
		}
		counts = teamVideoFrameCounts(plan)
	}
	if counts[0] != price.ReferenceImages || counts[1] != price.ReferenceVideos || counts[2] != price.ReferenceAudios || (counts[1] > 0 && !price.AllowVideoReferences) || (counts[2] > 0 && !price.AllowAudioReferences) {
		return ErrGenerationPricing
	}
	price.MediaReferenceSnapshot = references.Snapshot()
	if target.Kind == "video" && target.Metadata["videoEditOperation"] != nil {
		plan, err := teamCharacterVideoFramePlan(*target)
		if err != nil {
			return err
		}
		price.MediaReferenceSnapshot, err = plan.Snapshot()
		if err != nil {
			return ErrGenerationMode
		}
	}
	if target.Kind == "image" {
		price.ImageReferenceSnapshot = model.TeamImageReferenceSnapshot(keys)
	}
	return nil
}
