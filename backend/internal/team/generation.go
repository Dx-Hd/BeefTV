package team

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"reflect"
	"strconv"
	"strings"
	"unicode"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/emotion"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/providerpreset"
	localtask "infinite-canvas/backend/internal/task"

	"gorm.io/gorm"
)

var (
	ErrGenerationChanged = errors.New("画布、模型或积分定价已变化，请重新确认")
	ErrGenerationPricing = errors.New("当前生成参数尚未配置积分")
	ErrGenerationFunds   = errors.New("团队积分不足")
	ErrGenerationQuota   = errors.New("已达到成员累计生成积分上限，请联系管理员")
	ErrGenerationMode    = errors.New("当前生成参数暂不支持团队积分结算")
	ErrGenerationImages  = errors.New("参考图视频尚未配置积分，请联系管理员")
	ErrGenerationVideos  = errors.New("参考视频尚未配置积分，请联系管理员")
	ErrGenerationAudios  = errors.New("参考音频尚未配置积分，请联系管理员")
)

type generationTasks interface {
	Get(string, string) (*model.Task, error)
	Cancel(context.Context, string, string) (*model.Task, error)
	ResumeSucceededDelivery(context.Context, string, string, int) (*model.Task, error)
}

type Generation struct {
	db                    *gorm.DB
	binder                operations.DomainBinder
	skillBinder           operations.DomainBinder
	tasks                 generationTasks
	characterMediaEnabled bool
}

func NewGeneration(db *gorm.DB, binder operations.DomainBinder, tasks generationTasks) *Generation {
	skillBinder := binder
	if provider, ok := binder.(interface {
		TeamTextDomainBinder() operations.DomainBinder
	}); ok {
		skillBinder = provider.TeamTextDomainBinder()
	}
	return &Generation{db: db, binder: binder, skillBinder: skillBinder, tasks: tasks, characterMediaEnabled: true}
}

type GenerationQuote struct {
	CanvasID            string                         `json:"canvasId"`
	NodeID              string                         `json:"nodeId"`
	ReferenceNodeIDs    []string                       `json:"referenceNodeIds,omitempty"`
	FirstFrameNodeID    string                         `json:"firstFrameNodeId,omitempty"`
	VideoFramePlan      *generation.TeamVideoFramePlan `json:"videoFramePlan,omitempty"`
	AudioCharacter      *GenerationAudioCharacter      `json:"audioCharacter,omitempty"`
	MaskNodeID          string                         `json:"maskNodeId,omitempty"`
	EmotionSourceSHA256 string                         `json:"emotionSourceSha256,omitempty"`
	PromptFingerprint   string                         `json:"promptFingerprint,omitempty"`
	EffectivePrompt     string                         `json:"effectivePrompt,omitempty"`
	CanvasRevision      int64                          `json:"canvasRevision"`
	ConfigRevision      int64                          `json:"configRevision"`
	Pricing             points.Quote                   `json:"pricing"`
}

type GenerationRequest struct {
	OperationID         string `json:"operationId"`
	CanvasID            string `json:"canvasId"`
	NodeID              string `json:"nodeId"`
	CanvasRevision      int64  `json:"canvasRevision"`
	ConfigRevision      int64  `json:"configRevision"`
	RateRevision        int64  `json:"rateRevision"`
	EmotionSourceSHA256 string `json:"emotionSourceSha256,omitempty"`
	PromptFingerprint   string `json:"promptFingerprint,omitempty"`
}

type GenerationStatus struct {
	Charge             model.TeamGenerationCharge    `json:"charge"`
	Task               model.TaskStatus              `json:"taskStatus"`
	Progress           int                           `json:"progress"`
	Outcome            *model.TaskOutcome            `json:"outcome,omitempty"`
	Error              string                        `json:"error,omitempty"`
	ErrorCode          string                        `json:"errorCode,omitempty"`
	FailureDiagnostics *model.TaskFailureDiagnostics `json:"failureDiagnostics,omitempty"`
}

func (g *Generation) Status(token, chargeID string) (GenerationStatus, error) {
	return g.status(token, "id", chargeID)
}

func (g *Generation) StatusByTask(token, taskID string) (GenerationStatus, error) {
	return g.status(token, "task_id", taskID)
}

func (g *Generation) status(token, field, id string) (GenerationStatus, error) {
	var result GenerationStatus
	var canReadDiagnostics bool
	err := g.db.Transaction(func(tx *gorm.DB) error {
		member, err := authenticate(tx, token)
		if err != nil {
			return err
		}
		if _, err := authorize(tx, member.TeamID, Principal{MemberID: member.ID}, RoleAdmin, RoleEditor, RoleViewer); err != nil {
			return err
		}
		if err := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", member.TeamID).UpdateColumn("team_id", gorm.Expr("team_id")).Error; err != nil {
			return err
		}
		query := tx.Where("team_id = ?", member.TeamID)
		if field == "task_id" {
			query = query.Where("task_id = ?", id)
		} else {
			query = query.Where("id = ?", id)
		}
		if err := query.First(&result.Charge).Error; err != nil {
			return err
		}
		if result.Charge.Kind == "transcription" || ArtCritiqueGenericResolutionBlocked(result.Charge) {
			return ErrForbidden
		}
		canReadDiagnostics = member.Role == RoleAdmin || member.ID == result.Charge.MemberID
		if result.Charge.Status == "reserved" {
			if err := reconcileCharge(tx, result.Charge); err != nil {
				return err
			}
			if err := tx.First(&result.Charge, "id = ?", result.Charge.ID).Error; err != nil {
				return err
			}
		}
		return nil
	})
	if err != nil {
		return result, err
	}
	if g.tasks == nil {
		return GenerationStatus{}, ErrGenerationMode
	}
	task, err := g.tasks.Get(result.Charge.TeamID, result.Charge.TaskID)
	if err != nil {
		return GenerationStatus{}, err
	}
	result.Task, result.Progress, result.Outcome = task.Status, task.Progress, task.Outcome
	if result.Charge.Kind == "audio" && result.Charge.MediaCharacterProofHash != "" && (result.Charge.Status == "reserved" || result.Charge.Status == "settled") && task.Status == model.TaskStatusFailed && task.Outcome != nil && task.Outcome.Phase == "retrievable" && task.Outcome.Reason == "provider_result_pending" {
		outcome := *task.Outcome
		outcome.Reason = "team_character_audio_recovery_pending"
		result.Outcome = &outcome
	}
	if task.RouteRun != result.Charge.RouteRun {
		result.Outcome = &model.TaskOutcome{Phase: "retrievable", Regenerate: "blocked", Reason: "evidence_unavailable"}
	} else if task.Status == model.TaskStatusFailed && result.Charge.Status == "refunded" && task.Outcome != nil &&
		task.Outcome.Phase == "failed" && task.Outcome.Regenerate != "blocked" && task.Outcome.Reason != localtask.ReasonChargedResultUnrecoverable {
		notSent, err := teamGenerationDefinitelyNotSent(g.db, result.Charge, task)
		if err != nil {
			return result, err
		}
		if notSent {
			outcome := *task.Outcome
			outcome.Reason = "request_not_sent_refunded"
			result.Outcome = &outcome
		}
	}
	if task.Status == model.TaskStatusFailed {
		result.Error = localtask.SafePersistedFailureMessage(task.Error, task.Stage)
		if canReadDiagnostics && task.RouteRun == result.Charge.RouteRun {
			_, result.ErrorCode = localtask.PersistedFailureView(task.Error, task.Stage, task.ErrorCode)
			result.FailureDiagnostics = generation.SanitizeTaskDiagnostics(task.FailureDiagnostics)
			if result.FailureDiagnostics != nil {
				result.FailureDiagnostics.Input = nil
			}
		}
	}
	return result, nil
}

func (g *Generation) authorizedTask(token, taskID string) (model.TeamMember, model.TeamGenerationCharge, error) {
	var member model.TeamMember
	var charge model.TeamGenerationCharge
	err := g.db.Transaction(func(tx *gorm.DB) error {
		var err error
		member, err = generationMember(tx, token)
		if err != nil {
			return err
		}
		if err := tx.Where("team_id = ? AND task_id = ?", member.TeamID, taskID).First(&charge).Error; err != nil {
			return err
		}
		if charge.Kind == "transcription" || ArtCritiqueGenericResolutionBlocked(charge) || (member.Role != RoleAdmin && member.ID != charge.MemberID) {
			return ErrForbidden
		}
		return nil
	})
	return member, charge, err
}

func (g *Generation) Cancel(ctx context.Context, token, taskID string) (GenerationStatus, error) {
	if g.tasks == nil {
		return GenerationStatus{}, ErrGenerationMode
	}
	member, _, err := g.authorizedTask(token, taskID)
	if err != nil {
		return GenerationStatus{}, err
	}
	if _, err := g.tasks.Cancel(ctx, member.TeamID, taskID); err != nil {
		return GenerationStatus{}, err
	}
	return g.StatusByTask(token, taskID)
}

func (g *Generation) RecoverDelivery(ctx context.Context, token, taskID string) (GenerationStatus, error) {
	if g.tasks == nil {
		return GenerationStatus{}, ErrGenerationMode
	}
	member, charge, err := g.authorizedTask(token, taskID)
	if err != nil {
		return GenerationStatus{}, err
	}
	status, err := g.StatusByTask(token, taskID)
	if err != nil {
		return GenerationStatus{}, err
	}
	if status.Task != model.TaskStatusSucceeded || status.Outcome == nil {
		return GenerationStatus{}, ErrGenerationReview
	}
	if status.Outcome.Phase == "ready" || status.Outcome.Phase == "fetching" {
		return status, nil
	}
	if status.Outcome.Phase != "retrievable" || status.Outcome.Reason != "delivery_pending" || status.Charge.RouteRun != charge.RouteRun {
		return GenerationStatus{}, ErrGenerationReview
	}
	if _, err := g.tasks.ResumeSucceededDelivery(ctx, member.TeamID, taskID, charge.RouteRun); err != nil {
		return GenerationStatus{}, err
	}
	return g.StatusByTask(token, taskID)
}

func (g *Generation) Quote(token, canvasID, nodeID string) (GenerationQuote, error) {
	var result GenerationQuote
	verified, err := g.preinspectEmotion(token, canvasID, nodeID)
	if err != nil {
		return result, err
	}
	err = g.db.Transaction(func(tx *gorm.DB) error {
		member, err := generationMember(tx, token)
		if err != nil {
			return err
		}
		result, _, err = g.inspectWithEmotion(tx, member, canvasID, nodeID, verified)
		return err
	})
	return result, err
}

func generationMember(tx *gorm.DB, token string) (model.TeamMember, error) {
	member, err := authenticate(tx, token)
	if err != nil {
		return member, err
	}
	if _, err := authorize(tx, member.TeamID, Principal{MemberID: member.ID}, RoleAdmin, RoleEditor); err != nil {
		return member, err
	}
	return member, nil
}

func (g *Generation) inspect(tx *gorm.DB, member model.TeamMember, canvasID, nodeID string) (GenerationQuote, operations.GenerationTarget, error) {
	return g.inspectWithEmotion(tx, member, canvasID, nodeID, nil)
}

func (g *Generation) inspectWithEmotion(tx *gorm.DB, member model.TeamMember, canvasID, nodeID string, verified *emotionInspection) (GenerationQuote, operations.GenerationTarget, error) {
	canvasID, nodeID = strings.TrimSpace(canvasID), strings.TrimSpace(nodeID)
	if canvasID == "" || nodeID == "" || len(canvasID) > 80 || len(nodeID) > 80 {
		return GenerationQuote{}, operations.GenerationTarget{}, ErrInvalid
	}
	domain := g.binder.BindDomain(tx)
	raw, err := domain.UserCanvasProject(member.TeamID, canvasID)
	if err != nil {
		return GenerationQuote{}, operations.GenerationTarget{}, err
	}
	var document map[string]any
	if err := json.Unmarshal(raw, &document); err != nil {
		return GenerationQuote{}, operations.GenerationTarget{}, err
	}
	var header struct {
		Revision int64 `json:"revision"`
	}
	if err := json.Unmarshal(raw, &header); err != nil || header.Revision <= 0 {
		return GenerationQuote{}, operations.GenerationTarget{}, ErrInvalid
	}
	targets, err := operations.GenerationTargets(domain, document, []string{nodeID})
	if err != nil {
		return GenerationQuote{}, operations.GenerationTarget{}, err
	}
	target := targets[0]
	hasCharacter := hasSelectedCharacter(document, target)
	if hasCharacter {
		node := firstCharacterTarget(document, nodeID)
		metadata, _ := node["metadata"].(map[string]any)
		if !g.characterMediaEnabled || (target.Kind != "image" && target.Kind != "video" && target.Kind != "audio") || target.MaskNodeID != "" || verified != nil || node == nil || hasCharacterTextInput(document, nodeID) || storyboardString(metadata["promptTemplateOperation"]) != "" || metadata["promptTemplateVariables"] != nil || strings.Contains(target.Prompt, "@[skill:") {
			return GenerationQuote{}, operations.GenerationTarget{}, ErrGenerationMode
		}
		if target.Kind == "video" && !characterVideoControlsAllowed(target) {
			return GenerationQuote{}, operations.GenerationTarget{}, ErrGenerationMode
		}
	}
	promptFingerprint, err := freezeTeamGenerationPrompt(tx, member.TeamID, document, &target, true, hasCharacter)
	if err != nil {
		return GenerationQuote{}, operations.GenerationTarget{}, err
	}
	skillFingerprint, err := g.compileTeamMediaSkills(tx, member, &target, false)
	if err != nil {
		return GenerationQuote{}, operations.GenerationTarget{}, err
	}
	if skillFingerprint != "" {
		promptFingerprint = skillFingerprint
	}
	if hasCharacter && target.TeamSkillContext != nil {
		return GenerationQuote{}, operations.GenerationTarget{}, ErrGenerationMode
	}
	advancedFrames, err := inspectTeamVideoAdvancedFrames(document, target)
	if err != nil {
		return GenerationQuote{}, operations.GenerationTarget{}, err
	}
	firstFrame := ""
	if !advancedFrames {
		firstFrame, err = inspectTeamVideoFirstFrame(document, target)
		if err != nil {
			return GenerationQuote{}, operations.GenerationTarget{}, err
		}
	}
	if (len(target.Metadata) != 0 && firstFrame == "" && !advancedFrames) || (target.Kind != "video" && target.Kind != "image" && target.Kind != "audio") {
		return GenerationQuote{}, operations.GenerationTarget{}, ErrGenerationMode
	}
	if err := g.verifyEmotion(tx, member, document, header.Revision, &target, verified); err != nil {
		return GenerationQuote{}, operations.GenerationTarget{}, err
	}
	if target.Kind == "video" && target.Parameters["generateAudio"] != "false" && target.Parameters["generateAudio"] != "true" {
		return GenerationQuote{}, operations.GenerationTarget{}, ErrGenerationMode
	}
	if (target.Kind == "audio" || target.Kind == "image") && len(target.ReferenceNodeIDs) > 16 {
		return GenerationQuote{}, operations.GenerationTarget{}, ErrGenerationMode
	}
	for key, value := range target.Parameters {
		allowed := false
		if target.Kind == "video" {
			switch key {
			case "size", "seconds", "vquality", "generateAudio", "watermark", "count":
				allowed = true
			case "videoStartFrameNodeId":
				allowed = (firstFrame != "" && value == firstFrame) || advancedFrames
			case "videoEndFrameNodeId", "videoMiddleFrameNodeId":
				allowed = advancedFrames
			}
		} else if target.Kind == "image" {
			switch key {
			case "size", "quality", "count", "transparentBackground":
				allowed = true
			}
		} else {
			switch key {
			case "audioVoice", "audioFormat", "audioSpeed", "audioPitch", "audioVolume", "count":
				allowed = true
			}
		}
		if !allowed && value != "" {
			return GenerationQuote{}, operations.GenerationTarget{}, ErrGenerationMode
		}
	}
	choice, err := domain.ResolveAssistantGenerationModel(target.Kind, target.ModelKey)
	if err != nil {
		return GenerationQuote{}, operations.GenerationTarget{}, err
	}
	if choice.KindMismatch || choice.ModelKey != target.ModelKey {
		return GenerationQuote{}, operations.GenerationTarget{}, ErrGenerationChanged
	}
	if target.Kind == "video" {
		if err := validateManagedVideoAudioQuote(domain, target.ModelKey, target.Parameters["generateAudio"]); err != nil {
			return GenerationQuote{}, operations.GenerationTarget{}, err
		}
	}
	if firstFrame != "" || advancedFrames {
		channelID, _ := modelcatalog.SplitModelKey(target.ModelKey)
		if channelID != beeftv.ChannelID {
			return GenerationQuote{}, operations.GenerationTarget{}, ErrGenerationMode
		}
	}
	maskReference, err := generationMaskReference(tx, member.TeamID, document, target.MaskNodeID)
	if err != nil {
		return GenerationQuote{}, operations.GenerationTarget{}, err
	}
	priceTarget := points.Target{ModelKey: target.ModelKey, Kind: target.Kind, Text: target.Prompt, Parameters: target.Parameters, HasMask: target.MaskNodeID != ""}
	resolved, err := specialGenerationReferences(tx, member.TeamID, canvasID, document, target.ReferenceNodeIDs)
	if err != nil {
		return GenerationQuote{}, operations.GenerationTarget{}, err
	}
	var counts [3]int
	if hasCharacter {
		if target.Kind == "audio" {
			target.TeamCharacterContext, err = g.prepareCharacterAudioPlan(tx, domain, member.TeamID, canvasID, document, target)
			if err == nil {
				target.Parameters["audioVoice"] = target.TeamCharacterContext.Audio.Voice
				counts[2] = len(target.TeamCharacterContext.References)
			}
		} else {
			counts, err = g.prepareCharacterQuote(tx, domain, member.TeamID, canvasID, document, &target, resolved)
		}
		if err != nil {
			return GenerationQuote{}, operations.GenerationTarget{}, err
		}
		promptFingerprint, priceTarget.Text = target.TeamCharacterContext.QuoteHash, target.Prompt
	} else {
		counts, err = generationReferenceCounts(document, target.ReferenceNodeIDs)
		if err != nil {
			return GenerationQuote{}, operations.GenerationTarget{}, err
		}
	}
	var framePlan *generation.TeamVideoFramePlan
	if advancedFrames {
		var plan generation.TeamVideoFramePlan
		if hasCharacter {
			plan, err = teamCharacterVideoFramePlan(target)
		} else {
			plan, err = teamVideoFramePlan(document, target, resolved)
		}
		if err != nil {
			return GenerationQuote{}, operations.GenerationTarget{}, err
		}
		counts = teamVideoFrameCounts(plan)
		parameters := make(map[string]string, len(target.Parameters)+2)
		for key, value := range target.Parameters {
			parameters[key] = value
		}
		parameters["videoFrameRoles"], parameters["videoFrameOperation"] = plan.FrameRoles, plan.Operation
		priceTarget.Parameters = parameters
		framePlan = &plan
	}
	priceTarget.ReferenceImages, priceTarget.ReferenceVideos, priceTarget.ReferenceAudios = counts[0], counts[1], counts[2]
	if target.Kind == "video" {
		if err := validateDirectVideoQuoteReferences(domain, priceTarget); err != nil {
			return GenerationQuote{}, operations.GenerationTarget{}, err
		}
	}
	if advancedFrames {
		if err := validateManagedVideoFrameQuote(domain, priceTarget); err != nil {
			return GenerationQuote{}, operations.GenerationTarget{}, err
		}
	}
	price, err := points.New(tx).Quote(priceTarget)
	if errors.Is(err, points.ErrInvalid) {
		return GenerationQuote{}, operations.GenerationTarget{}, ErrGenerationPricing
	}
	if err != nil {
		return GenerationQuote{}, operations.GenerationTarget{}, err
	}
	if target.Kind == "audio" {
		channelID, _ := modelcatalog.SplitModelKey(target.ModelKey)
		if channelID == beeftv.ChannelID {
			if price.AudioFormat != "mp3" {
				return GenerationQuote{}, operations.GenerationTarget{}, ErrGenerationMode
			}
			target.Metadata = map[string]any{"audioOperation": "synthesize"}
		} else if price.ReferenceAudios != 0 || price.AudioPitch != "0" || price.AudioVolume != "1" {
			return GenerationQuote{}, operations.GenerationTarget{}, ErrGenerationMode
		}
	}
	if hasCharacter {
		var err error
		if target.Kind == "audio" {
			err = applyCharacterAudioQuoteReferences(&target, &price)
		} else {
			err = applyCharacterQuoteReferences(&target, &price)
		}
		if err != nil {
			return GenerationQuote{}, operations.GenerationTarget{}, err
		}
	} else if len(target.ReferenceNodeIDs) > 0 {
		target.ReferenceNodeIDs, err = orderedMediaReferences(tx, member.TeamID, document, nodeID, target.ReferenceNodeIDs, price, resolved)
		if err != nil {
			return GenerationQuote{}, operations.GenerationTarget{}, err
		}
	}
	if verified != nil && (len(target.ReferenceNodeIDs) != 2 || target.ReferenceNodeIDs[0] != verified.Draft.CropNodeID || target.ReferenceNodeIDs[1] != verified.Draft.CharacterNodeID) {
		return GenerationQuote{}, operations.GenerationTarget{}, ErrGenerationMode
	}
	if !hasCharacter && len(target.ReferenceNodeIDs) > 0 {
		nodes, _ := document["nodes"].([]any)
		references := model.TeamMediaReferences{Mask: maskReference}
		imageKeys := make([]string, 0, counts[0])
		for _, id := range target.ReferenceNodeIDs {
			for _, item := range nodes {
				node, _ := item.(map[string]any)
				if node["id"] != id {
					continue
				}
				metadata, _ := node["metadata"].(map[string]any)
				key, _ := metadata["storageKey"].(string)
				if special := resolved[id]; special != "" {
					references.Images = append(references.Images, model.TeamMediaReference{StorageKey: special})
					imageKeys = append(imageKeys, special)
					break
				}
				reference := model.TeamMediaReference{StorageKey: key}
				switch node["type"] {
				case "image":
					references.Images = append(references.Images, reference)
					imageKeys = append(imageKeys, key)
				case "video":
					references.Videos = append(references.Videos, reference)
				case "audio":
					references.Audios = append(references.Audios, reference)
				}
				break
			}
		}
		price.MediaReferenceSnapshot = references.Snapshot()
		if firstFrame != "" {
			price.MediaReferenceSnapshot, err = teamVideoFirstFrameSnapshot(document, target, resolved)
			if err != nil {
				return GenerationQuote{}, operations.GenerationTarget{}, err
			}
		} else if advancedFrames {
			plan, err := teamVideoFramePlan(document, target, resolved)
			if err != nil {
				return GenerationQuote{}, operations.GenerationTarget{}, err
			}
			price.MediaReferenceSnapshot, err = plan.Snapshot()
			if err != nil {
				return GenerationQuote{}, operations.GenerationTarget{}, ErrGenerationMode
			}
			framePlan = &plan
		}
		if target.Kind == "image" {
			price.ImageReferenceSnapshot = model.TeamImageReferenceSnapshot(imageKeys)
		}
	}
	if target.Kind == "video" {
		seconds, err := strconv.ParseInt(strings.TrimSpace(target.Parameters["seconds"]), 10, 64)
		if err != nil || seconds*1000 != price.DurationMs || (framePlan != nil && framePlan.MiddleFrameTime != nil && *framePlan.MiddleFrameTime >= float64(seconds)) {
			return GenerationQuote{}, operations.GenerationTarget{}, ErrGenerationMode
		}
	}
	if len(resolved) > 0 {
		target.ResolvedReferenceKeys = resolved
	}
	quote := GenerationQuote{CanvasID: canvasID, NodeID: nodeID, ReferenceNodeIDs: target.ReferenceNodeIDs, FirstFrameNodeID: firstFrame, VideoFramePlan: framePlan, MaskNodeID: target.MaskNodeID, CanvasRevision: header.Revision, ConfigRevision: choice.Revision, Pricing: price}
	if hasCharacter && target.Kind == "audio" {
		quote.AudioCharacter = &GenerationAudioCharacter{NodeID: target.ReferenceNodeIDs[0], UsesSample: target.TeamCharacterContext.Audio.UsesSample}
	}
	if promptFingerprint != "" {
		quote.PromptFingerprint, quote.EffectivePrompt = promptFingerprint, target.Prompt
	}
	if verified != nil {
		quote.EmotionSourceSHA256 = verified.Spec.SourceSHA256
	}
	return quote, target, nil
}

func (g *Generation) Submit(token string, request GenerationRequest) (model.TeamGenerationCharge, bool, error) {
	return g.submit(token, request, nil)
}

func (g *Generation) submit(token string, request GenerationRequest, accept generationAcceptance) (model.TeamGenerationCharge, bool, error) {
	request.OperationID = strings.TrimSpace(request.OperationID)
	if request.OperationID == "" || len(request.OperationID) > 128 || strings.IndexFunc(request.OperationID, unicode.IsControl) >= 0 || request.CanvasRevision < 1 || request.ConfigRevision < 0 || request.RateRevision < 0 {
		return model.TeamGenerationCharge{}, false, ErrInvalid
	}
	encoded, err := json.Marshal(request)
	if err != nil {
		return model.TeamGenerationCharge{}, false, err
	}
	digest := sha256.Sum256(encoded)
	requestHash := hex.EncodeToString(digest[:])
	if existing, found, err := g.findGenerationReceipt(token, request.OperationID, requestHash); err != nil || found {
		return g.acceptGenerationReplay(token, existing, found, err, accept)
	}
	verified, err := g.preinspectEmotion(token, request.CanvasID, request.NodeID)
	if err != nil {
		if existing, found, replayErr := g.findGenerationReceipt(token, request.OperationID, requestHash); replayErr != nil || found {
			return g.acceptGenerationReplay(token, existing, found, replayErr, accept)
		}
		return model.TeamGenerationCharge{}, false, err
	}
	if (verified == nil && request.EmotionSourceSHA256 != "") || (verified != nil && request.EmotionSourceSHA256 != verified.Spec.SourceSHA256) {
		if existing, found, replayErr := g.findGenerationReceipt(token, request.OperationID, requestHash); replayErr != nil || found {
			return g.acceptGenerationReplay(token, existing, found, replayErr, accept)
		}
		return model.TeamGenerationCharge{}, false, ErrGenerationChanged
	}
	var charge model.TeamGenerationCharge
	replayed := false
	err = g.db.Transaction(func(tx *gorm.DB) error {
		member, err := generationMember(tx, token)
		if err != nil {
			return err
		}
		locked := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", member.TeamID).UpdateColumn("team_id", gorm.Expr("team_id"))
		if locked.Error != nil {
			return locked.Error
		}
		if locked.RowsAffected != 1 {
			return ErrForbidden
		}
		err = tx.Where("team_id = ? AND operation_id = ?", member.TeamID, request.OperationID).First(&charge).Error
		if err == nil {
			if charge.MemberID != member.ID || charge.RequestHash != requestHash {
				return ErrPointOperationConflict
			}
			replayed = true
			return applyGenerationAcceptance(tx, charge, accept)
		}
		if !errors.Is(err, gorm.ErrRecordNotFound) {
			return err
		}
		if err := requireNoReservedNodeCharge(tx, member.TeamID, request.CanvasID, request.NodeID); err != nil {
			return err
		}
		quoted, target, err := g.inspectWithEmotion(tx, member, request.CanvasID, request.NodeID, verified)
		if err != nil {
			return err
		}
		if quoted.CanvasRevision != request.CanvasRevision || quoted.ConfigRevision != request.ConfigRevision || quoted.Pricing.RateRevision != request.RateRevision || quoted.PromptFingerprint != request.PromptFingerprint {
			return ErrGenerationChanged
		}
		if err := checkMemberPointLimit(tx, member.TeamID, member.ID, quoted.Pricing.Points); err != nil {
			return err
		}
		updated := tx.Model(&model.TeamPointAccount{}).Where("team_id = ? AND balance >= ?", member.TeamID, quoted.Pricing.Points).Update("balance", gorm.Expr("balance - ?", quoted.Pricing.Points))
		if updated.Error != nil {
			return updated.Error
		}
		if updated.RowsAffected != 1 {
			return ErrGenerationFunds
		}
		domain := g.binder.BindDomain(tx)
		admission, ok := domain.(operations.ExternalGenerationAdmission)
		if !ok {
			return ErrGenerationMode
		}
		if target.TeamCharacterContext != nil {
			identity := model.TeamGenerationCharge{TeamID: member.TeamID, MemberID: member.ID, CanvasID: request.CanvasID, NodeID: request.NodeID, OperationID: request.OperationID, Kind: target.Kind, ModelKey: target.ModelKey}
			target.TeamCharacterContext.ProofHash, err = teamMediaCharacterProofHash(identity, target.TeamCharacterContext)
			if err != nil {
				return err
			}
		}
		operationKey := fmt.Sprintf("team:%x", sha256.Sum256([]byte(member.TeamID+"\x00"+request.OperationID)))
		result, err := admission.SubmitExternalGeneration(member.TeamID, operationKey, request.CanvasID, []operations.GenerationTarget{target}, false)
		if err != nil {
			return err
		}
		values, ok := result.(map[string]any)
		if !ok {
			return ErrGenerationMode
		}
		taskIDs, ok := values["taskIds"].([]string)
		if !ok || len(taskIDs) != 1 {
			return ErrGenerationMode
		}
		var task model.Task
		if err := tx.Where("id = ? AND user_id = ? AND project_id = ?", taskIDs[0], member.TeamID, request.CanvasID).First(&task).Error; err != nil {
			return err
		}
		var admitted struct {
			Mode                 string                           `json:"mode"`
			Prompt               string                           `json:"prompt"`
			TeamSkillContext     *model.TeamMediaSkillContext     `json:"teamSkillContext"`
			TeamCharacterContext *model.TeamMediaCharacterContext `json:"teamCharacterContext"`
			Metadata             struct {
				EmotionComposite *emotion.Spec `json:"emotionComposite"`
			} `json:"metadata"`
			model.TeamMediaReferences
			Config struct {
				Model                 string `json:"model"`
				AudioVoice            string `json:"audioVoice"`
				AudioFormat           string `json:"audioFormat"`
				AudioSpeed            string `json:"audioSpeed"`
				AudioPitch            string `json:"audioPitch"`
				AudioVolume           string `json:"audioVolume"`
				MediaProtocolVersion  string `json:"mediaProtocolVersion"`
				Size                  string `json:"size"`
				ImageQuality          string `json:"quality"`
				TransparentBackground string `json:"transparentBackground"`
				Count                 string `json:"count"`
				Quality               string `json:"vquality"`
				Seconds               string `json:"videoSeconds"`
				GenerateAudio         string `json:"videoGenerateAudio"`
				InterfaceType         string `json:"interfaceType"`
				BaseURL               string `json:"baseUrl"`
				CredentialRef         string `json:"credentialRef"`
			} `json:"config"`
		}
		channelID, modelID := modelcatalog.SplitModelKey(target.ModelKey)
		if json.Unmarshal([]byte(task.InputJSON), &admitted) != nil || admitted.Config.Model != modelID || admitted.Mode != target.Kind {
			return ErrGenerationChanged
		}
		if (target.TeamSkillContext == nil) != (admitted.TeamSkillContext == nil) || (target.TeamSkillContext != nil && (*target.TeamSkillContext != *admitted.TeamSkillContext || admitted.Prompt != target.TeamSkillContext.EffectivePrompt)) {
			return ErrGenerationChanged
		}
		if !reflect.DeepEqual(target.TeamCharacterContext, admitted.TeamCharacterContext) || (target.TeamCharacterContext != nil && admitted.Prompt != target.TeamCharacterContext.EffectivePrompt) {
			return ErrGenerationChanged
		}
		if (verified == nil && admitted.Metadata.EmotionComposite != nil) || (verified != nil && (admitted.Metadata.EmotionComposite == nil || *admitted.Metadata.EmotionComposite != verified.Spec)) {
			return ErrGenerationChanged
		}
		managedMedia := (target.Kind == "audio" || target.Kind == "video" || target.Kind == "image") && channelID == beeftv.ChannelID && admitted.Config.CredentialRef == beeftv.CredentialRef && admitted.Config.MediaProtocolVersion == beeftv.MediaProtocolVersion
		if (channelID == beeftv.ChannelID && !managedMedia) || (!managedMedia && (admitted.Config.CredentialRef != "" || providerpreset.IsBeefTVEndpoint(admitted.Config.BaseURL) || !generation.TeamDirectProtocolSupported(target.Kind, model.ChannelInterfaceType(admitted.Config.InterfaceType)))) {
			return ErrGenerationMode
		}
		parameters := map[string]string{}
		switch target.Kind {
		case "video":
			if (admitted.Config.GenerateAudio != "false" && admitted.Config.GenerateAudio != "true") || (managedMedia && admitted.Prompt != target.Prompt) {
				return ErrGenerationMode
			}
			if !managedMedia && admitted.Config.InterfaceType == string(model.ChannelInterfaceNewAPIVideo) && (len(admitted.Images) > 1 || len(admitted.Videos) > 0 || len(admitted.Audios) > 0) {
				return ErrGenerationMode
			}
			if managedMedia {
				var input generation.Input
				if json.Unmarshal([]byte(task.InputJSON), &input) != nil || !generation.TeamManagedVideoAudioCompatible(input.Config) {
					return ErrGenerationChanged
				}
			}
			parameters["vquality"], parameters["seconds"], parameters["size"], parameters["generateAudio"] = admitted.Config.Quality, admitted.Config.Seconds, admitted.Config.Size, admitted.Config.GenerateAudio
		case "image":
			if admitted.Config.Count != "1" || admitted.Prompt != target.Prompt || len(admitted.Images) != quoted.Pricing.ReferenceImages || len(admitted.Videos) != 0 || len(admitted.Audios) != 0 || (admitted.Mask != nil) != quoted.Pricing.HasMask {
				return ErrGenerationMode
			}
			parameters["size"], parameters["quality"], parameters["count"] = admitted.Config.Size, admitted.Config.ImageQuality, admitted.Config.Count
			parameters["transparentBackground"] = admitted.Config.TransparentBackground
		case "audio":
			if admitted.Prompt != target.Prompt {
				return ErrGenerationMode
			}
			parameters["audioVoice"], parameters["audioFormat"], parameters["audioSpeed"] = admitted.Config.AudioVoice, admitted.Config.AudioFormat, admitted.Config.AudioSpeed
			parameters["audioPitch"], parameters["audioVolume"] = admitted.Config.AudioPitch, admitted.Config.AudioVolume
		}
		actualTarget := points.Target{ModelKey: target.ModelKey, Kind: target.Kind, Text: admitted.Prompt, Parameters: parameters, HasMask: admitted.Mask != nil}
		actualTarget.ReferenceImages, actualTarget.ReferenceVideos, actualTarget.ReferenceAudios = len(admitted.Images), len(admitted.Videos), len(admitted.Audios)
		var frameSnapshot string
		if quoted.VideoFramePlan != nil {
			var input generation.Input
			if !managedMedia || json.Unmarshal([]byte(task.InputJSON), &input) != nil {
				return ErrGenerationMode
			}
			plan, planErr := generation.TeamVideoFrameInputPlan(input)
			if planErr != nil {
				return ErrGenerationChanged
			}
			counts := teamVideoFrameCounts(plan)
			actualTarget.ReferenceImages, actualTarget.ReferenceVideos, actualTarget.ReferenceAudios = counts[0], counts[1], counts[2]
			parameters["videoFrameRoles"], parameters["videoFrameOperation"] = plan.FrameRoles, plan.Operation
			frameSnapshot, planErr = plan.Snapshot()
			if planErr != nil {
				return ErrGenerationChanged
			}
		}
		actual, err := points.New(tx).Quote(actualTarget)
		actual.MediaReferenceSnapshot = admitted.TeamMediaReferences.Snapshot()
		if quoted.VideoFramePlan != nil {
			actual.MediaReferenceSnapshot = frameSnapshot
		}
		if quoted.FirstFrameNodeID != "" {
			var input generation.Input
			if !managedMedia || json.Unmarshal([]byte(task.InputJSON), &input) != nil {
				return ErrGenerationMode
			}
			snapshot, snapshotErr := generation.TeamVideoFirstFrameInputSnapshot(input)
			if snapshotErr != nil {
				return ErrGenerationChanged
			}
			actual.MediaReferenceSnapshot = snapshot
		}
		if target.Kind == "image" {
			keys := make([]string, 0, len(admitted.Images))
			for _, image := range admitted.Images {
				keys = append(keys, image.StorageKey)
			}
			actual.ImageReferenceSnapshot = model.TeamImageReferenceSnapshot(keys)
		}
		if err != nil || actual != quoted.Pricing {
			return ErrGenerationChanged
		}
		choice, err := domain.ResolveAssistantGenerationModel(target.Kind, target.ModelKey)
		if err != nil {
			return err
		}
		if choice.Revision != quoted.ConfigRevision || choice.ModelKey != target.ModelKey || choice.KindMismatch {
			return ErrGenerationChanged
		}
		price := quoted.Pricing
		resolution := price.Resolution
		if price.Kind == "image" {
			resolution = price.Size
		}
		charge = model.TeamGenerationCharge{ID: kernel.NewID(), TeamID: member.TeamID, MemberID: member.ID, OperationID: request.OperationID, RequestHash: requestHash,
			CanvasID: quoted.CanvasID, NodeID: quoted.NodeID, TaskID: task.ID, RouteRun: task.RouteRun, Status: "reserved", Kind: price.Kind, ModelKey: price.ModelKey,
			Resolution: resolution, AspectRatio: price.AspectRatio, GenerateAudio: price.GenerateAudio, Quality: price.Quality, HasMask: price.HasMask, TransparentBackground: price.TransparentBackground, ImageReferenceSnapshot: price.ImageReferenceSnapshot, MediaReferenceSnapshot: price.MediaReferenceSnapshot, AudioVoice: price.AudioVoice, AudioFormat: price.AudioFormat, AudioSpeed: price.AudioSpeed, AudioPitch: price.AudioPitch, AudioVolume: price.AudioVolume, TextCharacters: price.TextCharacters, PointsPerThousand: price.PointsPerThousand, DurationMs: price.DurationMs, Points: price.Points, PointsPerSecond: price.PointsPerSecond,
			APICostMicros: price.APICostMicros, APICostMicrosPerSec: price.APICostMicrosPerSec, APICostMicrosPerThousand: price.APICostMicrosPerThousand, RateRevision: price.RateRevision,
			ConfigRevision: quoted.ConfigRevision, CanvasRevision: quoted.CanvasRevision}
		if target.TeamSkillContext != nil {
			charge.MediaSkillProofHash = target.TeamSkillContext.ProofHash
		}
		if target.TeamCharacterContext != nil {
			charge.MediaCharacterProofHash = target.TeamCharacterContext.ProofHash
		}
		if err := tx.Create(&charge).Error; err != nil {
			return err
		}
		if err := tx.Create(&model.TeamPointEvent{ID: kernel.NewID(), TeamID: member.TeamID, OperationID: "generation-reserve:" + charge.ID, ChargeID: charge.ID, MemberID: member.ID, ActorID: member.ID, Kind: "reserve", Amount: -price.Points}).Error; err != nil {
			return err
		}
		return applyGenerationAcceptance(tx, charge, accept)
	})
	return charge, replayed, err
}
