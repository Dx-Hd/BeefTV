package task

import (
	"gorm.io/gorm"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/taskruntime"
)

// ProjectTeamRefundedOutcome keeps the task API and saved canvas on the same
// conclusion. Only a refund for this attempt and definitive no-send evidence
// can replace the failure reason, without changing its retry policy.
func ProjectTeamRefundedOutcome(db *gorm.DB, task model.Task, outcome Outcome) (Outcome, error) {
	if task.Status != model.TaskStatusFailed || outcome.Phase != "failed" ||
		outcome.Regenerate == "blocked" || outcome.Reason == ReasonChargedResultUnrecoverable {
		return outcome, nil
	}
	var charge model.TeamGenerationCharge
	found := db.Where("task_id = ? AND team_id = ? AND route_run = ? AND status = ? AND kind IN ?",
		task.ID, task.UserID, task.RouteRun, "refunded", []string{"image", "video", "audio", "upscale", "text"}).Limit(1).Find(&charge)
	if found.Error != nil || found.RowsAffected == 0 {
		return outcome, found.Error
	}
	notSent, err := TeamGenerationDefinitelyNotSent(db, charge, &task)
	if notSent {
		outcome.Reason = "request_not_sent_refunded"
	}
	return outcome, err
}

// TeamGenerationDefinitelyNotSent is shared with team point settlement.
func TeamGenerationDefinitelyNotSent(tx *gorm.DB, charge model.TeamGenerationCharge, task *model.Task) (bool, error) {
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
