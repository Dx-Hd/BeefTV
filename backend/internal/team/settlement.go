package team

import (
	"context"
	"errors"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/taskruntime"

	"gorm.io/gorm"
)

var ErrGenerationReview = errors.New("任务状态已变化或仍在处理中，请刷新后核对")

func (s *Service) ResolveGeneration(teamID, chargeID string, principal Principal, status, note string) (model.TeamGenerationCharge, error) {
	if principal.WorkspaceID == "" || principal.MemberID != "" {
		return model.TeamGenerationCharge{}, ErrForbidden
	}
	chargeID, note = strings.TrimSpace(chargeID), strings.TrimSpace(note)
	if chargeID == "" || len(chargeID) > 80 || (status != "settled" && status != "refunded") || note == "" || utf8.RuneCountInString(note) > 200 || strings.IndexFunc(note, unicode.IsControl) >= 0 {
		return model.TeamGenerationCharge{}, ErrInvalid
	}
	var charge model.TeamGenerationCharge
	changed := false
	err := s.db.Transaction(func(tx *gorm.DB) error {
		if _, err := authorize(tx, teamID, principal, RoleAdmin); err != nil {
			return err
		}
		locked := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", teamID).UpdateColumn("team_id", gorm.Expr("team_id"))
		if locked.Error != nil {
			return locked.Error
		}
		if locked.RowsAffected != 1 {
			return ErrForbidden
		}
		if err := tx.Where("id = ? AND team_id = ?", chargeID, teamID).First(&charge).Error; err != nil {
			return err
		}
		if ArtCritiqueGenericResolutionBlocked(charge) {
			return ErrGenerationReview
		}
		operationID := "generation-manual:" + charge.ID
		var previous model.TeamPointEvent
		err := tx.Where("team_id = ? AND operation_id = ?", teamID, operationID).First(&previous).Error
		if err == nil {
			if previous.ActorID != principal.WorkspaceID || previous.Kind != status || previous.Note != note || charge.Status != status {
				return ErrPointOperationConflict
			}
			return nil
		}
		if !errors.Is(err, gorm.ErrRecordNotFound) {
			return err
		}
		if charge.Status != "reserved" {
			return ErrGenerationReview
		}
		if err := reconcileCharge(tx, charge); err != nil {
			return err
		}
		if err := tx.First(&charge, "id = ?", charge.ID).Error; err != nil {
			return err
		}
		if charge.Status != "reserved" {
			changed = true
			return nil
		}
		var task model.Task
		if err := tx.Where("id = ? AND user_id = ?", charge.TaskID, teamID).First(&task).Error; err != nil {
			return err
		}
		if task.RouteRun != charge.RouteRun || (task.Status != model.TaskStatusFailed && task.Status != model.TaskStatusCancelled) || task.MediaSettlementPending() {
			return ErrGenerationReview
		}
		if status == "refunded" {
			busy, err := mediaRefundBlocked(tx, charge, task)
			if err != nil {
				return err
			}
			if busy {
				return ErrGenerationReview
			}
		}
		if err := finalizeCharge(tx, charge, status, operationID, principal.WorkspaceID, note); err != nil {
			return err
		}
		charge.Status = status
		return nil
	})
	if err != nil {
		return model.TeamGenerationCharge{}, err
	}
	if changed {
		return charge, ErrGenerationReview
	}
	return charge, nil
}

func (s *Service) ReconcileBatch(ctx context.Context, after string) (string, error) {
	const batchSize = 100
	var candidates []struct {
		ID     string
		TeamID string
	}
	err := s.db.WithContext(ctx).Table("dxtv_team_generation_charges AS charges").Select("charges.id, charges.team_id").
		Joins("JOIN tasks ON tasks.id = charges.task_id AND tasks.user_id = charges.team_id").
		Where("charges.status = ? AND charges.id > ? AND tasks.status IN ?", "reserved", after, []model.TaskStatus{model.TaskStatusSucceeded, model.TaskStatusFailed, model.TaskStatusCancelled}).
		Order("charges.id ASC").Limit(batchSize).Scan(&candidates).Error
	if err != nil {
		return after, err
	}
	var failures []error
	for _, candidate := range candidates {
		if err := ctx.Err(); err != nil {
			return after, errors.Join(append(failures, err)...)
		}
		err := s.db.WithContext(ctx).Transaction(func(tx *gorm.DB) error {
			locked := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", candidate.TeamID).UpdateColumn("team_id", gorm.Expr("team_id"))
			if locked.Error != nil {
				return locked.Error
			}
			if locked.RowsAffected != 1 {
				return ErrForbidden
			}
			var charge model.TeamGenerationCharge
			err := tx.Where("id = ? AND team_id = ? AND status = ?", candidate.ID, candidate.TeamID, "reserved").First(&charge).Error
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return nil
			}
			if err != nil {
				return err
			}
			return reconcileCharge(tx, charge)
		})
		after = candidate.ID
		if err != nil {
			failures = append(failures, err)
		}
	}
	if len(candidates) < batchSize {
		after = ""
	}
	return after, errors.Join(failures...)
}

func reconcileTeamCharges(tx *gorm.DB, teamID string) error {
	var charges []model.TeamGenerationCharge
	if err := tx.Where("team_id = ? AND status = ?", teamID, "reserved").Order("updated_at, id").Limit(200).Find(&charges).Error; err != nil {
		return err
	}
	for _, charge := range charges {
		if err := reconcileCharge(tx, charge); err != nil {
			return err
		}
	}
	return nil
}

func reconcileCharge(tx *gorm.DB, charge model.TeamGenerationCharge) error {
	if handled, err := ReconcileArtCritiqueCharge(tx, charge); handled || err != nil {
		return err
	}
	if handled, err := ReconcileTeamTranscription(tx, charge); handled || err != nil {
		return err
	}
	if handled, err := ReconcileTeamText(tx, charge); handled || err != nil {
		return err
	}
	var task model.Task
	if err := tx.Where("id = ? AND user_id = ?", charge.TaskID, charge.TeamID).First(&task).Error; err != nil {
		return err
	}
	status := ""
	if task.RouteRun == charge.RouteRun && task.Status != model.TaskStatusQueued && task.Status != model.TaskStatusRunning && !task.MediaSettlementPending() {
		billing := strings.ToLower(strings.TrimSpace(task.ProviderBillingState()))
		usage := strings.ToLower(strings.TrimSpace(task.ProviderUsageState()))
		switch {
		case billing == "refunded":
			if task.Status != model.TaskStatusSucceeded {
				status = "refunded"
			}
		case task.Status == model.TaskStatusSucceeded || billing == "settled" || usage == "completed":
			status = "settled"
		}
		if status == "" {
			notSent, err := teamGenerationDefinitelyNotSent(tx, charge, &task)
			if err != nil {
				return err
			}
			if notSent {
				status = "refunded"
			}
		}
	}
	if status == "" {
		return tx.Model(&model.TeamGenerationCharge{}).Where("id = ? AND status = ?", charge.ID, "reserved").UpdateColumn("updated_at", time.Now().UTC()).Error
	}
	if status == "refunded" {
		busy, err := mediaRefundBlocked(tx, charge, task)
		if err != nil {
			return err
		}
		if busy {
			return nil
		}
	}
	return finalizeCharge(tx, charge, status, "generation-"+status+":"+charge.ID, charge.MemberID, "")
}

func teamGenerationDefinitelyNotSent(tx *gorm.DB, charge model.TeamGenerationCharge, task *model.Task) (bool, error) {
	if task.ProviderRequestID != "" || task.ImageJobID != "" {
		return false, nil
	}
	if charge.Kind == "text" {
		return generation.TeamTextDefinitelyNotSent(tx, charge)
	}
	if task.Status != model.TaskStatusSucceeded &&
		(task.Stage == taskruntime.StageRequestNotSent || task.Status == model.TaskStatusCancelled && task.StartedAt == nil) {
		var attempts int64
		if err := tx.Model(&model.RouteAttempt{}).Where("task_id = ? AND route_run = ? AND (dispatch_state IN ? OR provider_request_id <> '')", task.ID, task.RouteRun, []string{"accepted", "submission_unknown"}).Count(&attempts).Error; err != nil {
			return false, err
		}
		var receipts int64
		if err := tx.Model(&model.ApiCallLog{}).Where("task_id = ? AND user_id = ? AND request_kind = ? AND method = ?", task.ID, task.UserID, "create", "POST").Count(&receipts).Error; err != nil {
			return false, err
		}
		if attempts == 0 && receipts == 0 {
			return true, nil
		}
	}
	return teamMediaDefinitelyNotSent(tx, charge)
}

func mediaRefundBlocked(tx *gorm.DB, charge model.TeamGenerationCharge, task model.Task) (bool, error) {
	if ArtCritiqueGenericResolutionBlocked(charge) {
		return true, nil
	}
	if charge.Kind == "transcription" {
		return TeamTranscriptionRefundBlocked(tx, charge)
	}
	if charge.Kind == "text" {
		return generation.TeamTextRefundBlocked(tx, charge)
	}
	if charge.Kind != "image" && charge.Kind != "video" && charge.Kind != "audio" && charge.Kind != "upscale" {
		return false, nil
	}
	now := time.Now()
	if strings.HasPrefix(task.LeaseOwner, "manual-recovery:") && task.LeaseExpiresAt != nil && task.LeaseExpiresAt.After(now) {
		return true, nil
	}
	submissions := func() *gorm.DB {
		return tx.Table("image_submissions AS s").Joins("LEFT JOIN route_attempts AS a ON a.id = s.attempt_id").
			Where("s.task_id = ? AND s.user_id = ? AND (a.id IS NULL OR a.route_run = ?)", charge.TaskID, charge.TeamID, charge.RouteRun)
	}
	var count int64
	err := submissions().
		Where("s.team_send_token <> '' AND s.team_send_expires_at > ?", now).
		Count(&count).Error
	if err != nil || count > 0 {
		return count > 0, err
	}
	if strings.EqualFold(strings.TrimSpace(task.ProviderBillingState()), "refunded") {
		return false, nil
	}
	// Local completion is not evidence that a registered write failed upstream.
	err = submissions().
		Where("s.team_send_state <> '' AND s.team_send_state <> ?", model.TeamSendNotSent).
		Count(&count).Error
	return count > 0, err
}

func teamMediaDefinitelyNotSent(tx *gorm.DB, charge model.TeamGenerationCharge) (bool, error) {
	if charge.Kind != "image" && charge.Kind != "video" && charge.Kind != "audio" && charge.Kind != "upscale" {
		return false, nil
	}
	var known int64
	if err := tx.Table("image_submissions AS s").Joins("JOIN route_attempts AS a ON a.id = s.attempt_id").
		Where("s.task_id = ? AND s.user_id = ? AND a.route_run = ? AND s.team_send_state = ?", charge.TaskID, charge.TeamID, charge.RouteRun, model.TeamSendNotSent).Count(&known).Error; err != nil || known == 0 {
		return false, err
	}
	var risk int64
	if err := tx.Table("route_attempts AS a").Joins("LEFT JOIN image_submissions AS s ON s.attempt_id = a.id AND s.user_id = ?", charge.TeamID).
		Where("a.task_id = ? AND a.route_run = ?", charge.TaskID, charge.RouteRun).
		Where("a.provider_request_id <> '' OR a.dispatch_state = ? OR (s.team_send_state <> '' AND s.team_send_state <> ?) OR (s.send_count > 0 AND s.team_send_state = '') OR s.response_accepted = ? OR (a.dispatch_state = ? AND (s.attempt_id IS NULL OR s.team_send_state <> ?))", "accepted", model.TeamSendNotSent, true, "submission_unknown", model.TeamSendNotSent).
		Count(&risk).Error; err != nil || risk > 0 {
		return false, err
	}
	if err := repository.TeamMediaCreateReceipts(tx, charge.TaskID, charge.TeamID).
		Where("status_code > 0 OR provider_request_id <> ''").
		Count(&risk).Error; err != nil {
		return false, err
	}
	return risk == 0, nil
}

func finalizeCharge(tx *gorm.DB, charge model.TeamGenerationCharge, status, operationID, actorID, note string) error {
	updated := tx.Model(&model.TeamGenerationCharge{}).Where("id = ? AND status = ?", charge.ID, "reserved").Updates(map[string]any{"status": status, "updated_at": time.Now().UTC()})
	if updated.Error != nil {
		return updated.Error
	}
	if updated.RowsAffected != 1 {
		return ErrGenerationReview
	}
	amount := int64(0)
	if status == "refunded" {
		result := tx.Model(&model.TeamPointAccount{}).Where("team_id = ? AND balance <= ?", charge.TeamID, maxPoints-charge.Points).Update("balance", gorm.Expr("balance + ?", charge.Points))
		if result.Error != nil {
			return result.Error
		}
		if result.RowsAffected != 1 {
			return ErrPointLimit
		}
		amount = charge.Points
	}
	return tx.Create(&model.TeamPointEvent{ID: kernel.NewID(), TeamID: charge.TeamID, OperationID: operationID, ChargeID: charge.ID, MemberID: charge.MemberID, ActorID: actorID, Kind: status, Amount: amount, Note: note}).Error
}
