package team

import (
	"encoding/json"
	"slices"
	"strconv"
	"strings"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type GenerationAudioCharacter struct {
	NodeID     string `json:"nodeId"`
	UsesSample bool   `json:"usesSample"`
}

// Character narration binds the authoritative voice, never character images.
// A sample is a priced reference, not a provider voice identifier.
func (g *Generation) prepareCharacterAudioPlan(tx *gorm.DB, domain operations.Domain, teamID, canvasID string, document map[string]any, target operations.GenerationTarget) (*model.TeamMediaCharacterContext, error) {
	channel, modelID := modelcatalog.SplitModelKey(target.ModelKey)
	reader, ok := domain.(interface {
		AgentManagedAudioCapability(string) (beeftv.MediaModelCapability, error)
	})
	if channel != beeftv.ChannelID || !ok || target.Kind != "audio" || len(target.ReferenceNodeIDs) != 1 || operations.HasGenerationReferenceMention(target.Prompt) || strings.Contains(target.Prompt, "@[skill:") || strings.Contains(target.Prompt, "@技能") || len(target.Metadata) != 0 {
		return nil, ErrGenerationMode
	}
	if strings.TrimSpace(target.Parameters["audioInstructions"]) != "" {
		return nil, ErrGenerationMode
	}
	id := target.ReferenceNodeIDs[0]
	node := firstCharacterTarget(document, id)
	meta, _ := node["metadata"].(map[string]any)
	if node == nil || meta["workflowKind"] != "character" {
		return nil, ErrGenerationMode
	}
	edges := 0
	for _, raw := range arrayValues(document["connections"]) {
		edge, _ := raw.(map[string]any)
		if edge["toNodeId"] == target.NodeID {
			if edge["fromNodeId"] != id {
				return nil, ErrGenerationMode
			}
			edges++
		}
	}
	if edges != 1 {
		return nil, ErrGenerationMode
	}
	card, err := resolveCanvasCharacterReference(tx, teamID, canvasID, meta, false)
	if err != nil {
		return nil, err
	}
	definition, err := card.definitionProof()
	if err != nil {
		return nil, err
	}
	repo := repository.New(tx)
	binding, err := repo.CharacterVoiceBinding(card.Version.ID)
	if err != nil || strings.TrimSpace(binding.Instructions) != "" {
		return nil, ErrGenerationMode
	}
	profile, err := repo.VoiceProfileForUser(teamID, binding.VoiceProfileID)
	if err != nil || profile.Status != "active" {
		return nil, ErrGenerationMode
	}
	var compatible []string
	if json.Unmarshal([]byte(profile.CompatibleModelsJSON), &compatible) != nil || (len(compatible) > 0 && !slices.Contains(compatible, modelID) && !slices.Contains(compatible, target.ModelKey)) {
		return nil, ErrGenerationMode
	}
	capability, err := reader.AgentManagedAudioCapability(modelID)
	if err != nil {
		return nil, ErrGenerationMode
	}
	audio, ok := capability.Capabilities["audio"]
	if !ok || audio.MaxOutputs != 1 || !slices.Contains(audio.Operations, "synthesize") {
		return nil, ErrGenerationMode
	}
	for key, control := range audio.Controls {
		if control.Required && (key != "voice" || profile.Provider == "user_upload") {
			return nil, ErrGenerationMode
		}
	}
	for _, field := range []struct {
		parameter, option string
		standard          float64
	}{{"audioSpeed", "speed", 1}, {"audioPitch", "pitch", 0}, {"audioVolume", "volume", 1}} {
		value := strings.TrimSpace(target.Parameters[field.parameter])
		if value == "" {
			continue
		}
		number, parseErr := strconv.ParseFloat(value, 64)
		if parseErr != nil || (number != field.standard && !slices.Contains(audio.Options, field.option)) {
			return nil, ErrGenerationMode
		}
	}
	capabilityHash, err := beeftv.ManagedAudioCapabilityHash(capability)
	if err != nil {
		return nil, ErrGenerationMode
	}
	voice := strings.TrimSpace(profile.VoiceKey)
	usesSample := profile.Provider == "user_upload"
	var refs []model.TeamMediaCharacterReference
	if usesSample {
		if profile.SampleResourceID == "" || voice != "sample:"+profile.SampleResourceID || !slices.Contains(audio.ReferenceKinds, "audio") {
			return nil, ErrGenerationMode
		}
		resources := &characterMediaResources{tx: tx, domain: g.skillBinder.BindDomain(tx), teamID: teamID}
		sample, err := resources.item(profile.SampleResourceID, "audio", "voice", binding.ID)
		if err != nil {
			return nil, err
		}
		slot, err := storyboardDigest([]string{"character-audio-voice", id})
		if err != nil || firstCharacterTarget(document, slot) != nil {
			return nil, ErrGenerationMode
		}
		refs = append(refs, model.TeamMediaCharacterReference{TeamVideoFirstFrameReference: model.TeamVideoFirstFrameReference{NodeID: slot, Kind: "audio", StorageKey: sample.StorageKey}, SHA256: sample.Content.SHA256, Bytes: sample.Content.Bytes, MIME: sample.Content.MIME})
		voice = "auto"
	} else if profile.Provider != "openai_compatible" || voice == "" || strings.EqualFold(voice, "auto") || strings.HasPrefix(strings.ToLower(voice), "sample:") || !slices.Contains(audio.Options, "voice") {
		return nil, ErrGenerationMode
	}
	context := &model.TeamCharacterAudioContext{Voice: voice, UsesSample: usesSample, CapabilityHash: capabilityHash}
	quoteHash, err := storyboardDigest([]any{"character-audio-v1", target.ModelKey, canvasID, target.Prompt, target.Parameters, id, definition, meta["characterVersionPolicy"], binding.ID, binding.VoiceProfileID, binding.Instructions, profile.ID, profile.UserID, profile.Name, profile.Provider, profile.VoiceKey, profile.Language, profile.Timbre, profile.Status, profile.SampleResourceID, profile.CompatibleModelsJSON, context, refs})
	if err != nil {
		return nil, err
	}
	return &model.TeamMediaCharacterContext{QuoteHash: quoteHash, SourcePrompt: target.Prompt, EffectivePrompt: target.Prompt, References: refs, CharacterNodes: []string{id}, Audio: context}, nil
}

func applyCharacterAudioQuoteReferences(target *operations.GenerationTarget, price *points.Quote) error {
	context := target.TeamCharacterContext
	if context == nil || context.Audio == nil || price.ReferenceImages != 0 || price.ReferenceVideos != 0 || price.ReferenceAudios != len(context.References) || price.AudioVoice != context.Audio.Voice {
		return ErrGenerationPricing
	}
	refs := model.TeamMediaReferences{}
	for _, ref := range context.References {
		refs.Audios = append(refs.Audios, model.TeamMediaReference{StorageKey: ref.StorageKey})
	}
	if len(refs.Audios) > 0 && !price.AllowAudioReferences {
		return ErrGenerationPricing
	}
	price.MediaReferenceSnapshot = refs.Snapshot()
	return nil
}
