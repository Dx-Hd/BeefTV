package team

import (
	"context"
	"encoding/hex"
	"encoding/json"
	"reflect"
	"strconv"
	"strings"

	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

// The quote hash deliberately excludes the output node so equivalent batch
// clones quote equally. The send proof adds the actual member and target.
func teamMediaCharacterProofHash(charge model.TeamGenerationCharge, frozen *model.TeamMediaCharacterContext) (string, error) {
	if frozen == nil || len(frozen.QuoteHash) != 64 || frozen.SourcePrompt == "" || frozen.EffectivePrompt == "" || len(frozen.CharacterNodes) == 0 || (len(frozen.References) == 0 && charge.Kind != "audio") {
		return "", ErrGenerationChanged
	}
	if _, err := hex.DecodeString(frozen.QuoteHash); err != nil {
		return "", ErrGenerationChanged
	}
	for _, value := range []string{charge.TeamID, charge.MemberID, charge.CanvasID, charge.NodeID, charge.OperationID, charge.Kind, charge.ModelKey} {
		if value == "" || strings.TrimSpace(value) != value {
			return "", ErrGenerationChanged
		}
	}
	references := make([]model.TeamVideoFirstFrameReference, 0, len(frozen.References))
	for _, reference := range frozen.References {
		if len(reference.SHA256) != 64 || reference.Bytes <= 0 || !strings.HasPrefix(strings.ToLower(reference.MIME), reference.Kind+"/") {
			return "", ErrGenerationChanged
		}
		if _, err := hex.DecodeString(reference.SHA256); err != nil {
			return "", ErrGenerationChanged
		}
		references = append(references, reference.TeamVideoFirstFrameReference)
	}
	if len(references) > 0 {
		ordered, err := model.TeamVideoOrderedReferences(references)
		if err != nil || (charge.Kind == "image" && !reflect.DeepEqual(ordered, references)) {
			return "", ErrGenerationChanged
		}
	}
	if charge.Kind == "audio" {
		if frozen.Audio == nil || len(frozen.CharacterNodes) != 1 || len(frozen.References) > 1 || (len(frozen.References) == 1) != frozen.Audio.UsesSample {
			return "", ErrGenerationChanged
		}
		return storyboardDigest([]any{"team-character-audio-send-v1", charge.TeamID, charge.MemberID, charge.CanvasID, charge.NodeID, charge.OperationID, charge.Kind, charge.ModelKey, frozen.QuoteHash, frozen.SourcePrompt, frozen.EffectivePrompt, frozen.References, frozen.CharacterNodes, frozen.Audio})
	}
	if frozen.Audio != nil {
		return "", ErrGenerationChanged
	}
	return storyboardDigest([]any{"team-media-character-send-v1", charge.TeamID, charge.MemberID, charge.CanvasID, charge.NodeID, charge.OperationID, charge.Kind, charge.ModelKey, frozen.QuoteHash, frozen.SourcePrompt, frozen.EffectivePrompt, frozen.References, frozen.CharacterNodes, frozen.IncludeVoice, frozen.ImageCapacity})
}

func sameCharacterTaskReferences(input generation.Input, references []model.TeamMediaCharacterReference) bool {
	groups := map[string][]generation.Media{"image": input.ReferenceImages, "video": input.ReferenceVideos, "audio": input.ReferenceAudios}
	indexes := map[string]int{}
	for _, ref := range references {
		items, ok := groups[ref.Kind]
		index := indexes[ref.Kind]
		if !ok || index >= len(items) {
			return false
		}
		item := items[index]
		if item.ID != ref.NodeID || item.StorageKey != ref.StorageKey || item.MimeType != ref.MIME || item.URL != "" || item.DataURL != "" {
			return false
		}
		indexes[ref.Kind]++
	}
	return indexes["image"] == len(input.ReferenceImages) && indexes["video"] == len(input.ReferenceVideos) && indexes["audio"] == len(input.ReferenceAudios)
}

// ValidateTeamMediaCharacterSendTx re-reads the saved references and their
// bytes while the paid send is being claimed. Receipt-only queries do not call it.
func (g *Generation) ValidateTeamMediaCharacterSendTx(ctx context.Context, tx *gorm.DB, charge model.TeamGenerationCharge, task model.Task, frozen *model.TeamMediaCharacterContext) error {
	if ctx == nil || g == nil || g.binder == nil || g.skillBinder == nil || tx == nil || tx.Statement == nil || !repository.IsAtomicTransaction(tx) {
		return ErrGenerationChanged
	}
	if err := ctx.Err(); err != nil {
		return err
	}
	if charge.MediaCharacterProofHash == "" && frozen == nil {
		return nil
	}
	hash, err := teamMediaCharacterProofHash(charge, frozen)
	if err != nil || frozen.ProofHash != hash || charge.MediaCharacterProofHash != hash || charge.Status != "reserved" || (charge.Kind != "image" && charge.Kind != "video" && charge.Kind != "audio") {
		return ErrGenerationChanged
	}
	tx = tx.WithContext(ctx)
	var current model.Task
	if err := tx.Where("id = ? AND user_id = ?", charge.TaskID, charge.TeamID).First(&current).Error; err != nil || task.ID != current.ID || task.UserID != current.UserID || task.InputJSON != current.InputJSON || task.RouteRun != current.RouteRun || current.RouteRun != charge.RouteRun || current.ProjectID != charge.CanvasID || current.Type != "canvas_"+charge.Kind || current.ClientOperationID == nil || *current.ClientOperationID == "" {
		return ErrGenerationChanged
	}
	var input generation.Input
	if json.Unmarshal([]byte(current.InputJSON), &input) != nil || input.TeamSkillContext != nil || !reflect.DeepEqual(input.TeamCharacterContext, frozen) || input.Mode != charge.Kind || input.Prompt != frozen.EffectivePrompt || current.Prompt != strings.TrimSpace(input.Prompt) || input.Metadata["nodeId"] != charge.NodeID || input.Metadata["clientOperationId"] != *current.ClientOperationID || input.Mask != nil || !sameCharacterTaskReferences(input, frozen.References) {
		return ErrGenerationChanged
	}
	var member model.TeamMember
	if err := tx.Where("id = ? AND team_id = ? AND active = ? AND role IN ?", charge.MemberID, charge.TeamID, true, []string{RoleAdmin, RoleEditor}).First(&member).Error; err != nil {
		return ErrGenerationChanged
	}
	domain := g.binder.BindDomain(tx)
	raw, err := domain.UserCanvasProject(charge.TeamID, charge.CanvasID)
	if err != nil {
		return ErrGenerationChanged
	}
	var document map[string]any
	if json.Unmarshal(raw, &document) != nil {
		return ErrGenerationChanged
	}
	node := firstCharacterTarget(document, charge.NodeID)
	metadata, _ := node["metadata"].(map[string]any)
	if node == nil || metadata["taskId"] != current.ID || metadata["taskClientOperationId"] != *current.ClientOperationID || hasCharacterTextInput(document, charge.NodeID) || storyboardString(metadata["promptTemplateOperation"]) != "" || metadata["promptTemplateVariables"] != nil {
		return ErrGenerationChanged
	}
	targets, err := operations.GenerationTargets(domain, document, []string{charge.NodeID})
	if err != nil || len(targets) != 1 {
		return ErrGenerationChanged
	}
	target := targets[0]
	_, modelID := modelcatalog.SplitModelKey(charge.ModelKey)
	choice, err := domain.ResolveAssistantGenerationModel(charge.Kind, charge.ModelKey)
	if err != nil || choice.KindMismatch || choice.ModelKey != charge.ModelKey || choice.Revision != charge.ConfigRevision || input.Config.Model != modelID || target.Kind != charge.Kind || target.ModelKey != charge.ModelKey || target.Prompt != frozen.SourcePrompt || target.MaskNodeID != "" {
		return ErrGenerationChanged
	}
	if charge.Kind == "video" {
		if !characterVideoControlsAllowed(target) || !reflect.DeepEqual(input.Metadata["videoEditOperation"], target.Metadata["videoEditOperation"]) || !reflect.DeepEqual(input.Metadata["videoReferenceOrder"], target.Metadata["videoReferenceOrder"]) {
			return ErrGenerationChanged
		}
		metadata := characterVideoMetadata(target)
		for _, key := range []string{"videoStartFrameNodeId", "videoEndFrameNodeId", "videoMiddleFrameNodeId", "videoMiddleFrameTime"} {
			if !reflect.DeepEqual(input.Metadata[key], metadata[key]) {
				return ErrGenerationChanged
			}
		}
		plan, _, planErr := characterVideoReferencePlan(metadata, frozen.References)
		video, maxImages, includeVoice, err := characterVideoCapability(domain, charge.ModelKey, characterVideoOperation(target))
		counts := teamVideoFrameCounts(plan)
		if err != nil || planErr != nil || frozen.ImageCapacity == nil || *frozen.ImageCapacity != maxImages || frozen.IncludeVoice != includeVoice || input.Config.VideoCapabilitiesVersion == nil || video.VideoCapabilitiesVersion == nil || *input.Config.VideoCapabilitiesVersion != *video.VideoCapabilitiesVersion || !characterVideoCountsSupported(video, charge.ModelKey, plan.Operation, counts) {
			return ErrGenerationChanged
		}
		if plan.FrameRoles != "" {
			if !modelcatalog.VideoFrameRolesSupported(video.CapabilityConfig.Video, plan.Operation, plan.FrameRoles) {
				return ErrGenerationChanged
			}
			parameters := map[string]string{"seconds": input.Config.VideoSeconds, "vquality": input.Config.VQuality, "size": input.Config.Size, "generateAudio": input.Config.VideoGenerateAudio, "videoFrameOperation": plan.Operation, "videoFrameRoles": plan.FrameRoles}
			for _, key := range []string{"seconds", "vquality", "size", "generateAudio"} {
				if parameters[key] != target.Parameters[key] {
					return ErrGenerationChanged
				}
			}
			seconds, parseErr := strconv.ParseFloat(input.Config.VideoSeconds, 64)
			if parseErr != nil || (plan.MiddleFrameTime != nil && *plan.MiddleFrameTime >= seconds) {
				return ErrGenerationChanged
			}
			price, priceErr := points.New(tx).Quote(points.Target{Kind: "video", ModelKey: charge.ModelKey, Parameters: parameters, ReferenceImages: counts[0], ReferenceVideos: counts[1], ReferenceAudios: counts[2]})
			snapshot, snapshotErr := plan.Snapshot()
			if priceErr != nil || snapshotErr != nil || snapshot != charge.MediaReferenceSnapshot || price.RateRevision != charge.RateRevision || price.Points != charge.Points || price.PointsPerSecond != charge.PointsPerSecond || price.APICostMicros != charge.APICostMicros || price.APICostMicrosPerSec != charge.APICostMicrosPerSec || price.DurationMs != charge.DurationMs || price.GenerateAudio != charge.GenerateAudio || price.Resolution != charge.Resolution || price.AspectRatio != charge.AspectRatio {
				return ErrGenerationChanged
			}
		}
	}
	if charge.Kind == "audio" && (frozen.Audio == nil || input.Config.AudioVoice != frozen.Audio.Voice || charge.AudioVoice != frozen.Audio.Voice || input.Config.AudioInstructions != "" || input.Metadata["audioOperation"] != "synthesize") {
		return ErrGenerationChanged
	}
	special, err := specialGenerationReferences(tx, charge.TeamID, charge.CanvasID, document, target.ReferenceNodeIDs)
	if err != nil {
		return ErrGenerationChanged
	}
	resources := &characterMediaResources{tx: tx, domain: g.skillBinder.BindDomain(tx), teamID: charge.TeamID}
	var regenerated *model.TeamMediaCharacterContext
	if charge.Kind == "audio" {
		regenerated, err = g.prepareCharacterAudioPlan(tx, domain, charge.TeamID, charge.CanvasID, document, target)
	} else if frozen.ImageCapacity == nil {
		regenerated, err = prepareCharacterMediaPlan(resources, charge.CanvasID, document, target, special, frozen.IncludeVoice)
	} else {
		regenerated, err = prepareCharacterMediaPlan(resources, charge.CanvasID, document, target, special, frozen.IncludeVoice, *frozen.ImageCapacity)
	}
	if err != nil {
		return ErrGenerationChanged
	}
	regenerated.ProofHash = hash
	if !reflect.DeepEqual(regenerated, frozen) {
		return ErrGenerationChanged
	}
	return ctx.Err()
}

func firstCharacterTarget(document map[string]any, id string) map[string]any {
	var found map[string]any
	for _, raw := range arrayValues(document["nodes"]) {
		node, _ := raw.(map[string]any)
		if node["id"] == id {
			if found != nil {
				return nil
			}
			found = node
		}
	}
	return found
}
