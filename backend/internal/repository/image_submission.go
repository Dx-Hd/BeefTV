package repository

import (
	"gorm.io/gorm"
	"gorm.io/gorm/clause"
	"infinite-canvas/backend/internal/mediaevidence"
	"infinite-canvas/backend/internal/model"
	"strings"
	"time"
)

func (r *Repository) ImageSubmission(attemptID, taskID, userID string) (*model.ImageSubmission, error) {
	var row model.ImageSubmission
	err := r.db.Where("attempt_id = ? AND task_id = ? AND user_id = ?", attemptID, taskID, userID).First(&row).Error
	return &row, err
}

func (r *Repository) CreateImageSubmission(row *model.ImageSubmission) error {
	return r.db.Clauses(clause.OnConflict{DoNothing: true}).Create(row).Error
}

func (r *Repository) ExpiredImageSubmissionRequests() ([]model.ImageSubmission, error) {
	var rows []model.ImageSubmission
	err := r.db.Select("attempt_id", "task_id", "user_id", "query_cipher", "created_at").Where("created_at < ? AND request_cipher <> ?", time.Now().Add(-24*time.Hour), "").Limit(100).Find(&rows).Error
	return rows, err
}

// The app extracts the small encrypted query identity before removing a large
// frozen request. This update never changes the original send fence.
func (r *Repository) ExpireImageSubmissionRequest(row model.ImageSubmission, queryCipher string) error {
	return r.db.Model(&model.ImageSubmission{}).Where("attempt_id = ? AND task_id = ? AND user_id = ?", row.AttemptID, row.TaskID, row.UserID).
		Updates(map[string]any{"request_cipher": "", "query_cipher": queryCipher}).Error
}

func (r *Repository) SaveImageQueryCipher(row model.ImageSubmission, cipher string) error {
	return r.db.Model(&model.ImageSubmission{}).Where("attempt_id = ? AND task_id = ? AND user_id = ? AND (query_cipher IS NULL OR query_cipher = '')", row.AttemptID, row.TaskID, row.UserID).
		Update("query_cipher", cipher).Error
}

func (r *Repository) CreateImageRetry(attempt *model.RouteAttempt, row *model.ImageSubmission) error {
	return r.db.Transaction(func(tx *gorm.DB) error {
		if err := tx.Create(attempt).Error; err != nil {
			return err
		}
		return tx.Create(row).Error
	})
}

func (r *Repository) MarkImageSubmissionAccepted(row *model.ImageSubmission) error {
	result := r.db.Model(&model.ImageSubmission{}).Where("attempt_id = ? AND task_id = ? AND user_id = ?", row.AttemptID, row.TaskID, row.UserID).Update("response_accepted", true)
	if result.Error != nil {
		return result.Error
	}
	if result.RowsAffected != 1 {
		return ErrTaskStateConflict
	}
	row.ResponseAccepted = true
	return nil
}

func (r *Repository) ClaimImageSubmissionSend(row *model.ImageSubmission, owner string, maxSends int) error {
	return r.db.Transaction(func(tx *gorm.DB) error {
		var count int64
		if err := imageSubmissionTaskWriter(tx, row, owner, maxSends).Count(&count).Error; err != nil {
			return err
		}
		if count != 1 {
			return ErrTaskStateConflict
		}
		query := tx.Model(&model.ImageSubmission{}).Where("attempt_id = ? AND task_id = ? AND user_id = ? AND send_count = ?", row.AttemptID, row.TaskID, row.UserID, row.SendCount)
		if maxSends > 0 {
			query = query.Where("send_count < ? OR response_accepted = ?", maxSends, true)
		}
		result := query.Update("send_count", gorm.Expr("send_count + 1"))
		if result.Error != nil {
			return result.Error
		}
		if result.RowsAffected != 1 {
			return ErrTaskStateConflict
		}
		row.SendCount++
		return nil
	})
}

// TeamMediaCreateReceipts excludes uploads and conservatively includes unknown paths.
func TeamMediaCreateReceipts(tx *gorm.DB, taskID, userID string) *gorm.DB {
	return tx.Model(&model.ApiCallLog{}).
		Where("task_id = ? AND user_id = ? AND request_kind = ? AND method = ?", taskID, userID, "create", "POST").
		Where(mediaevidence.CreatePathSQL)
}

// TeamMediaSendCheck revalidates a caller-specific authorization inside the send transaction.
type TeamMediaSendCheck func(*gorm.DB, model.TeamGenerationCharge) error

// ClaimTeamMediaSubmissionSend serializes paid dispatch with team refunds.
func (r *Repository) ClaimTeamMediaSubmissionSend(row *model.ImageSubmission, task model.Task, kind string, maxSends int, fingerprint string, expectedInput *string, promotedCipher, token string, expires time.Time, create bool, checks ...TeamMediaSendCheck) (bool, error) {
	previouslyUncertain := false
	err := withImmediateTransaction(r.db, func(tx *gorm.DB) error {
		var count int64
		if err := imageSubmissionTaskWriter(tx, row, task.LeaseOwner, maxSends).Count(&count).Error; err != nil {
			return err
		}
		if count != 1 {
			return ErrTaskStateConflict
		}
		var current model.Task
		if err := tx.Select("id", "user_id", "route_run", "input_json", "beef_billing_state").Where("id = ? AND user_id = ?", task.ID, task.UserID).First(&current).Error; err != nil {
			return err
		}
		if current.RouteRun != task.RouteRun || strings.EqualFold(strings.TrimSpace(current.ProviderBillingState()), "refunded") || (expectedInput != nil && current.InputJSON != *expectedInput) {
			return ErrTaskStateConflict
		}
		var latest model.RouteAttempt
		if err := tx.Select("id", "route_run").Where("task_id = ? AND route_run = ?", task.ID, task.RouteRun).
			Order("attempt_number DESC, id ASC").First(&latest).Error; err != nil {
			return err
		}
		if latest.ID != row.AttemptID {
			return ErrTaskStateConflict
		}
		var teams int64
		if err := tx.Model(&model.Team{}).Where("id = ?", task.UserID).Count(&teams).Error; err != nil {
			return err
		}
		if teams != 1 {
			return ErrTaskStateConflict
		}
		var charge model.TeamGenerationCharge
		if err := tx.Where("team_id = ? AND task_id = ?", task.UserID, task.ID).First(&charge).Error; err != nil {
			return err
		}
		if charge.RouteRun != task.RouteRun || charge.Kind != kind || (charge.Status != "reserved" && charge.Status != "settled") || (create && charge.Status != "reserved") || model.TeamGenerationChargeFingerprint(charge) != fingerprint {
			return ErrTaskStateConflict
		}
		for _, check := range checks {
			if check == nil {
				return ErrTaskStateConflict
			}
			if err := check(tx, charge); err != nil {
				return err
			}
		}
		if create {
			result := tx.Clauses(clause.OnConflict{DoNothing: true}).Create(row)
			if result.Error != nil {
				return result.Error
			}
			if result.RowsAffected != 1 {
				return ErrTaskStateConflict
			}
		}
		var saved model.ImageSubmission
		if err := tx.Where("attempt_id = ? AND task_id = ? AND user_id = ?", row.AttemptID, row.TaskID, row.UserID).First(&saved).Error; err != nil {
			return err
		}
		previouslyUncertain = (saved.TeamSendState != "" && saved.TeamSendState != model.TeamSendNotSent) || saved.ResponseAccepted || (saved.TeamSendState == "" && saved.SendCount > 0)
		var earlier int64
		if err := tx.Table("route_attempts AS a").Joins("LEFT JOIN image_submissions AS s ON s.attempt_id = a.id AND s.user_id = ?", task.UserID).
			Where("a.task_id = ? AND a.route_run = ? AND a.id <> ?", task.ID, task.RouteRun, row.AttemptID).
			Where("a.provider_request_id <> '' OR a.dispatch_state = ? OR (s.team_send_state <> '' AND s.team_send_state <> ?) OR (s.send_count > 0 AND s.team_send_state = '') OR s.response_accepted = ? OR (a.dispatch_state = ? AND (s.attempt_id IS NULL OR s.team_send_state <> ?))", "accepted", model.TeamSendNotSent, true, "submission_unknown", model.TeamSendNotSent).
			Count(&earlier).Error; err != nil {
			return err
		}
		previouslyUncertain = previouslyUncertain || earlier > 0
		if saved.TeamSendState == "" {
			var receipts int64
			if err := TeamMediaCreateReceipts(tx, task.ID, task.UserID).Count(&receipts).Error; err != nil {
				return err
			}
			previouslyUncertain = previouslyUncertain || receipts > 0
		}
		query := tx.Model(&model.ImageSubmission{}).
			Where("attempt_id = ? AND task_id = ? AND user_id = ? AND request_cipher = ? AND send_count = ?", row.AttemptID, row.TaskID, row.UserID, row.RequestCipher, row.SendCount).
			Where("team_send_token = '' OR team_send_token IS NULL OR team_send_expires_at IS NULL OR team_send_expires_at <= ?", time.Now())
		if maxSends > 0 {
			query = query.Where("send_count < ? OR response_accepted = ?", maxSends, true)
		}
		updates := map[string]any{"send_count": gorm.Expr("send_count + 1"), "team_send_token": token, "team_send_expires_at": expires, "team_send_state": model.TeamSendUncertain}
		if promotedCipher != "" {
			updates["request_cipher"] = promotedCipher
		}
		result := query.Updates(updates)
		if result.Error != nil {
			return result.Error
		}
		if result.RowsAffected != 1 {
			return ErrTaskStateConflict
		}
		return nil
	})
	if err == nil {
		row.SendCount++
		row.TeamSendState = model.TeamSendUncertain
		if promotedCipher != "" {
			row.RequestCipher = promotedCipher
		}
	}
	return previouslyUncertain, err
}

func (r *Repository) ReleaseTeamMediaSubmissionSend(row *model.ImageSubmission, token string, definitelyNotSent, previouslyUncertain bool) error {
	state := model.TeamSendUncertain
	if definitelyNotSent && !previouslyUncertain {
		state = model.TeamSendNotSent
	}
	return r.db.Model(&model.ImageSubmission{}).
		Where("attempt_id = ? AND task_id = ? AND user_id = ? AND team_send_token = ?", row.AttemptID, row.TaskID, row.UserID, token).
		Updates(map[string]any{"team_send_token": "", "team_send_expires_at": nil, "team_send_state": state}).Error
}
