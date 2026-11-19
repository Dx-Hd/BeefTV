package team

import (
	"context"
	"encoding/json"
	"errors"
	"time"

	"infinite-canvas/backend/internal/artcritique"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

func artCritiqueStoredStage(tx *gorm.DB, member model.TeamMember, request ArtCritiqueStageRequest) (artcritique.Run, artcritique.Stage, error) {
	var run artcritique.Run
	var stage artcritique.Stage
	encoded, err := json.Marshal(request)
	if err != nil {
		return run, stage, err
	}
	if err := tx.Where("team_id = ? AND operation_id = ?", member.TeamID, request.OperationID).First(&stage).Error; err != nil {
		return run, stage, err
	}
	if stage.MemberID != member.ID || stage.Name != request.Stage || stage.RequestHash != artCritiqueDigest(encoded) || tx.Where("id = ? AND team_id = ? AND member_id = ?", stage.RunID, member.TeamID, member.ID).First(&run).Error != nil || run.ClientRunID != artCritiqueRunID(request.OperationID, request.Stage) {
		return run, stage, ErrPointOperationConflict
	}
	return run, stage, nil
}

func (s *CanvasWorkspace) ArtCritiqueStageByOperation(token string, request ArtCritiqueStageRequest) (ArtCritiqueReceipt, error) {
	var view ArtCritiqueReceipt
	if s == nil || s.db == nil || !validArtCritiqueRequest(request) {
		return view, ErrInvalid
	}
	err := s.scopedDB(token, false, func(tx *gorm.DB, member model.TeamMember) error {
		run, stage, err := artCritiqueStoredStage(tx, member, request)
		if errors.Is(err, gorm.ErrRecordNotFound) {
			view.State = "missing"
			return nil
		}
		if err != nil {
			return err
		}
		view, err = artCritiqueReceipt(tx, run, stage)
		return err
	})
	return view, err
}

func artCritiqueStageSnapshot(run artcritique.Run, stage artcritique.Stage) artCritiqueWireSnapshot {
	return artCritiqueWireSnapshot{RequestSHA256: stage.RequestSHA256, TargetSHA256: stage.TargetSHA256, HeadersSHA256: stage.HeadersSHA256, ResourceID: run.ResourceID, ContentSHA256: run.ContentSHA256, Stage: stage.Name}
}

func (s *CanvasWorkspace) claimArtCritiqueStage(token string, g *Generation, request ArtCritiqueStageRequest, stageID, sendToken string, expected artCritiqueWireSnapshot) error {
	return s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		if err := checkArtCritiqueSchema(tx); err != nil {
			return err
		}
		locked := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", member.TeamID).UpdateColumn("team_id", gorm.Expr("team_id"))
		if locked.Error != nil {
			return locked.Error
		}
		if locked.RowsAffected != 1 {
			return ErrForbidden
		}
		run, stage, err := artCritiqueStoredStage(tx, member, request)
		if err != nil || run.Status != "open" || stage.ID != stageID || stage.State != "ready" || artCritiqueStageSnapshot(run, stage) != expected {
			return ErrGenerationChanged
		}
		if _, err := artCritiqueReceipt(tx, run, stage); err != nil {
			return err
		}
		locked = tx.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ? AND revision = ?", run.CanvasID, run.TeamID, run.CanvasRevision).UpdateColumn("id", gorm.Expr("id"))
		if locked.Error != nil || locked.RowsAffected != 1 {
			return ErrGenerationChanged
		}
		locked = tx.Model(&model.Resource{}).Where("id = ? AND user_id = ? AND kind = ? AND status = ? AND provider = ?", run.ResourceID, run.TeamID, "image", model.ResourceStatusReady, "local").UpdateColumn("id", gorm.Expr("id"))
		if locked.Error != nil || locked.RowsAffected != 1 {
			return ErrGenerationChanged
		}
		quote, prepared, err := s.prepareArtCritiqueStage(tx, member, g, request)
		if err != nil || quote.Confirmation != stage.Confirmation || quote.Pricing.RateRevision != stage.RateRevision || quote.Pricing.Points != stage.Points || quote.ConfigRevision != run.ConfigRevision || quote.ContentSHA256 != run.ContentSHA256 {
			return ErrGenerationChanged
		}
		_, actual, err := artCritiqueWireRequest(context.Background(), prepared)
		if err != nil || actual != expected {
			return ErrGenerationChanged
		}
		updated := tx.Model(&artcritique.Stage{}).Where("id = ? AND team_id = ? AND member_id = ? AND state = ? AND charge_fingerprint = ?", stage.ID, run.TeamID, run.MemberID, "ready", stage.ChargeFingerprint).Updates(map[string]any{"state": "sending", "send_token": sendToken})
		if updated.Error != nil {
			return updated.Error
		}
		if updated.RowsAffected != 1 {
			return ErrGenerationChanged
		}
		return nil
	})
}

func (s *CanvasWorkspace) finishArtCritiqueStage(run artcritique.Run, stage artcritique.Stage, sendToken, state string, response artCritiqueToolResponse) (ArtCritiqueReceipt, error) {
	var view ArtCritiqueReceipt
	err := s.db.Transaction(func(tx *gorm.DB) error {
		if err := checkArtCritiqueSchema(tx); err != nil {
			return err
		}
		locked := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", run.TeamID).UpdateColumn("team_id", gorm.Expr("team_id"))
		if locked.Error != nil || locked.RowsAffected != 1 {
			return ErrGenerationReview
		}
		var saved artcritique.Stage
		if tx.Where("id = ? AND team_id = ? AND member_id = ? AND run_id = ? AND state = ? AND send_token = ?", stage.ID, run.TeamID, run.MemberID, run.ID, "sending", sendToken).First(&saved).Error != nil {
			return ErrGenerationReview
		}
		if _, err := artCritiqueReceipt(tx, run, saved); err != nil {
			return err
		}
		values := map[string]any{"state": state, "send_token": ""}
		if state == "received" {
			encoded, err := json.Marshal(response)
			if err != nil {
				return err
			}
			values["response_json"], values["response_sha256"] = string(encoded), artCritiqueDigest(encoded)
		} else if state != "unknown" {
			return ErrInvalid
		}
		updated := tx.Model(&artcritique.Stage{}).Where("id = ? AND state = ? AND send_token = ?", saved.ID, "sending", sendToken).Updates(values)
		if updated.Error != nil || updated.RowsAffected != 1 {
			return ErrGenerationReview
		}
		if state == "received" {
			var charge model.TeamGenerationCharge
			if err := tx.Where("id = ? AND team_id = ? AND status = ?", saved.ChargeID, run.TeamID, "reserved").First(&charge).Error; err != nil || model.TeamGenerationChargeFingerprint(charge) != saved.ChargeFingerprint {
				return ErrGenerationReview
			}
			updated = tx.Model(&model.Task{}).Where("id = ? AND user_id = ? AND type = ? AND status = ? AND route_run = ?", saved.TaskID, run.TeamID, "team_art_critique", artCritiqueTaskPending, charge.RouteRun).Updates(map[string]any{"status": model.TaskStatusSucceeded, "completed_at": time.Now().UTC()})
			if updated.Error != nil || updated.RowsAffected != 1 {
				return ErrGenerationReview
			}
			if err := finalizeCharge(tx, charge, "settled", "generation-settled:"+charge.ID, run.MemberID, ""); err != nil {
				return err
			}
			if err := tx.Model(&artcritique.Run{}).Where("id = ? AND team_id = ? AND member_id = ? AND status = ?", run.ID, run.TeamID, run.MemberID, "review").Update("status", "cancelled").Error; err != nil {
				return err
			}
		}
		if err := tx.First(&saved, "id = ?", saved.ID).Error; err != nil {
			return err
		}
		var err error
		view, err = artCritiqueReceipt(tx, run, saved)
		return err
	})
	return view, err
}

func (s *CanvasWorkspace) DispatchArtCritiqueStage(ctx context.Context, token string, g *Generation, request ArtCritiqueStageRequest) (ArtCritiqueReceipt, error) {
	var view ArtCritiqueReceipt
	if s == nil || s.db == nil || s.canvas == nil || s.resources == nil || g == nil || g.binder == nil || !validArtCritiqueRequest(request) {
		return view, ErrInvalid
	}
	var run artcritique.Run
	var stage artcritique.Stage
	var prepared artCritiquePrepared
	err := s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		var err error
		run, stage, err = artCritiqueStoredStage(tx, member, request)
		if err != nil {
			return err
		}
		view, err = artCritiqueReceipt(tx, run, stage)
		if err != nil || stage.State != "ready" {
			return err
		}
		if run.Status != "open" {
			return ErrGenerationReview
		}
		var quote ArtCritiqueStageQuote
		quote, prepared, err = s.prepareArtCritiqueStage(tx, member, g, request)
		if err != nil || quote.Confirmation != stage.Confirmation {
			return ErrGenerationChanged
		}
		return nil
	})
	if err != nil || stage.State != "ready" {
		return view, err
	}
	sendToken := kernel.NewID()
	expected := artCritiqueStageSnapshot(run, stage)
	state, response, err := dispatchArtCritiqueWire(ctx, prepared, expected, func() error {
		return s.claimArtCritiqueStage(token, g, request, stage.ID, sendToken, expected)
	})
	if state == "unclaimed" {
		return view, err
	}
	view, finishErr := s.finishArtCritiqueStage(run, stage, sendToken, state, response)
	if finishErr != nil {
		return ArtCritiqueReceipt{}, ErrGenerationReview
	}
	return view, nil
}

func (s *CanvasWorkspace) CancelArtCritiqueRun(token string, request ArtCritiqueStageRequest) (ArtCritiqueReceipt, error) {
	var view ArtCritiqueReceipt
	if s == nil || s.db == nil || !validArtCritiqueRequest(request) {
		return view, ErrInvalid
	}
	err := s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		if err := checkArtCritiqueSchema(tx); err != nil {
			return err
		}
		locked := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", member.TeamID).UpdateColumn("team_id", gorm.Expr("team_id"))
		if locked.Error != nil || locked.RowsAffected != 1 {
			return ErrGenerationReview
		}
		run, stage, err := artCritiqueStoredStage(tx, member, request)
		if err != nil {
			return err
		}
		if _, err := artCritiqueReceipt(tx, run, stage); err != nil {
			return err
		}
		var active []artcritique.Stage
		if err := tx.Where("run_id = ? AND team_id = ? AND state IN ?", run.ID, run.TeamID, []string{"ready", "sending", "unknown"}).Find(&active).Error; err != nil {
			return err
		}
		if len(active) > 1 || (len(active) == 1 && active[0].ID != stage.ID) {
			return ErrGenerationReview
		}
		if stage.State == "ready" {
			updated := tx.Model(&artcritique.Stage{}).Where("id = ? AND state = ?", stage.ID, "ready").Update("state", "not_sent")
			if updated.Error != nil || updated.RowsAffected != 1 {
				return ErrGenerationReview
			}
			var charge model.TeamGenerationCharge
			if tx.Where("id = ? AND team_id = ? AND status = ?", stage.ChargeID, run.TeamID, "reserved").First(&charge).Error != nil || model.TeamGenerationChargeFingerprint(charge) != stage.ChargeFingerprint {
				return ErrGenerationReview
			}
			updated = tx.Model(&model.Task{}).Where("id = ? AND user_id = ? AND type = ? AND status = ? AND route_run = ?", stage.TaskID, run.TeamID, "team_art_critique", artCritiqueTaskPending, charge.RouteRun).Updates(map[string]any{"status": model.TaskStatusCancelled, "completed_at": time.Now().UTC()})
			if updated.Error != nil || updated.RowsAffected != 1 {
				return ErrGenerationReview
			}
			if err := finalizeCharge(tx, charge, "refunded", "generation-refunded:"+charge.ID, member.ID, ""); err != nil {
				return err
			}
			stage.State = "not_sent"
		}
		if run.Status == "open" {
			status := "cancelled"
			if stage.State == "sending" || stage.State == "unknown" {
				status = "review"
			}
			updated := tx.Model(&artcritique.Run{}).Where("id = ? AND team_id = ? AND member_id = ? AND status = ?", run.ID, run.TeamID, run.MemberID, "open").Update("status", status)
			if updated.Error != nil || updated.RowsAffected != 1 {
				return ErrGenerationReview
			}
			run.Status = status
		}
		view, err = artCritiqueReceipt(tx, run, stage)
		return err
	})
	return view, err
}
