package team

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/topaz"

	"gorm.io/gorm"
)

// reserveUpscaleTx rechecks the frozen source and quote in the same transaction
// as the task, canvas mutation and points reservation. Source decoding is done
// before entering this transaction.
func (g *Generation) reserveUpscaleTx(ctx context.Context, tx *gorm.DB, member model.TeamMember, request UpscaleRequest, requestHash string, verified *upscaleInspection, charge *model.TeamGenerationCharge, replayed *bool) error {
	locked := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", member.TeamID).UpdateColumn("team_id", gorm.Expr("team_id"))
	if locked.Error != nil {
		return locked.Error
	}
	if locked.RowsAffected != 1 {
		return ErrForbidden
	}
	err := tx.Where("team_id = ? AND operation_id = ?", member.TeamID, request.OperationID).First(charge).Error
	if err == nil {
		if charge.MemberID != member.ID || charge.RequestHash != requestHash || charge.Kind != "upscale" {
			return ErrPointOperationConflict
		}
		*replayed = true
		return nil
	}
	if !errors.Is(err, gorm.ErrRecordNotFound) {
		return err
	}
	inspection, err := g.inspectUpscale(ctx, tx, member, request.UpscaleTarget, verified)
	if err != nil {
		return err
	}
	quote := inspection.quote
	if quote.CanvasRevision != request.CanvasRevision || quote.Pricing.RateRevision != request.RateRevision || quote.QuoteHash != request.QuoteHash {
		return ErrGenerationChanged
	}
	if err := checkMemberPointLimit(tx, member.TeamID, member.ID, quote.Pricing.Points); err != nil {
		return err
	}
	updated := tx.Model(&model.TeamPointAccount{}).Where("team_id = ? AND balance >= ?", member.TeamID, quote.Pricing.Points).Update("balance", gorm.Expr("balance - ?", quote.Pricing.Points))
	if updated.Error != nil {
		return updated.Error
	}
	if updated.RowsAffected != 1 {
		return ErrGenerationFunds
	}
	domain := g.binder.BindDomain(tx)
	admission, ok := domain.(operations.TeamUpscaleAdmission)
	if !ok {
		return ErrGenerationMode
	}
	operationHash := sha256.Sum256([]byte(member.TeamID + "\x00" + request.OperationID))
	operationKey := fmt.Sprintf("team-upscale:%x", operationHash)
	modelID := topaz.ModelID(quote.Pricing.Model)
	task, err := admission.CreateTeamUpscaleTask(member.TeamID, operations.TeamUpscaleTask{CanvasID: request.CanvasID, CanvasRevision: request.CanvasRevision, ProcessorNodeID: request.ProcessorNodeID, SourceNodeID: request.SourceNodeID, OutputNodeID: request.OutputNodeID, ResourceID: inspection.resource.ID, MediaType: inspection.resource.Kind, SourceMIME: inspection.facts.MIME, SourceSize: inspection.facts.Size, SourceWidth: inspection.facts.Width, SourceHeight: inspection.facts.Height, SourceDurationMs: inspection.facts.DurationMs, ModelID: modelID, Scale: quote.Pricing.Scale, OutputFormat: quote.Pricing.OutputFormat, OperationKey: operationKey})
	if err != nil {
		return err
	}
	var stored model.Task
	if task == nil || tx.Where("id = ? AND user_id = ? AND project_id = ?", task.ID, member.TeamID, request.CanvasID).First(&stored).Error != nil {
		return ErrGenerationChanged
	}
	var admitted generation.Input
	mediaType := inspection.resource.Kind
	if json.Unmarshal([]byte(stored.InputJSON), &admitted) != nil || stored.Operation != "media.upscale.topaz" || stored.Type != "canvas_"+mediaType || admitted.Mode != mediaType || admitted.Config.CredentialRef != beeftv.CredentialRef || admitted.Config.MediaProtocolVersion != beeftv.MediaProtocolVersion || admitted.Config.Model != modelID || generation.ValidateUpscaleInput(admitted) != nil || admitted.Upscale.Factor != quote.Pricing.Scale || admitted.Metadata["clientOperationId"] != operationKey || admitted.Metadata["nodeId"] != request.OutputNodeID {
		return ErrGenerationChanged
	}
	refs, outputFormat := admitted.ReferenceImages, quote.Pricing.OutputFormat
	if mediaType == "video" {
		refs, outputFormat = admitted.ReferenceVideos, ""
	}
	if admitted.Upscale.OutputFormat != outputFormat || len(refs) != 1 || refs[0].StorageKey != "resource:"+inspection.resource.ID || refs[0].Width != int(inspection.facts.Width) || refs[0].Height != int(inspection.facts.Height) || refs[0].DurationMs != inspection.facts.DurationMs {
		return ErrGenerationChanged
	}
	*charge = model.TeamGenerationCharge{ID: kernel.NewID(), TeamID: member.TeamID, MemberID: member.ID, OperationID: request.OperationID, RequestHash: requestHash, CanvasID: request.CanvasID, NodeID: request.OutputNodeID, TaskID: task.ID, RouteRun: stored.RouteRun, Status: "reserved", Kind: "upscale", ModelKey: beeftv.ChannelID + "::" + modelID, Resolution: fmt.Sprintf("%dx%d", inspection.facts.Width, inspection.facts.Height), Points: quote.Pricing.Points, APICostMicros: quote.Pricing.APICostMicros, RateRevision: quote.Pricing.RateRevision, CanvasRevision: quote.CanvasRevision}
	if err := tx.Create(charge).Error; err != nil {
		return err
	}
	binding := model.TeamUpscaleSubmission{TaskID: task.ID, ChargeID: charge.ID, TeamID: member.TeamID, MemberID: member.ID, CanvasID: request.CanvasID, ProcessorNodeID: request.ProcessorNodeID, SourceNodeID: request.SourceNodeID, OutputNodeID: request.OutputNodeID, ResourceID: inspection.resource.ID, SourceSHA256: inspection.facts.SHA256, SourceMIME: inspection.facts.MIME, SourceSize: inspection.facts.Size, SourceWidth: inspection.facts.Width, SourceHeight: inspection.facts.Height, SourceDurationMs: inspection.facts.DurationMs, MediaType: mediaType, Mode: quote.Pricing.Mode, Model: quote.Pricing.Model, ModelID: modelID, Scale: quote.Pricing.Scale, OutputFormat: quote.Pricing.OutputFormat, CanvasRevision: quote.CanvasRevision, RateRevision: quote.Pricing.RateRevision, Points: quote.Pricing.Points, RequestHash: requestHash, ChargeFingerprint: model.TeamGenerationChargeFingerprint(*charge), RouteRun: stored.RouteRun}
	if err := tx.Create(&binding).Error; err != nil {
		return err
	}
	return tx.Create(&model.TeamPointEvent{ID: kernel.NewID(), TeamID: member.TeamID, OperationID: "generation-reserve:" + charge.ID, ChargeID: charge.ID, MemberID: member.ID, ActorID: member.ID, Kind: "reserve", Amount: -quote.Pricing.Points}).Error
}
