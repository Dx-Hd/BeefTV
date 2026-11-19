package team

import (
	"encoding/json"
	"errors"
	"reflect"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/transcription"

	"gorm.io/gorm"
)

func TeamTranscriptionRefundBlocked(tx *gorm.DB, charge model.TeamGenerationCharge) (bool, error) {
	if charge.Kind != "transcription" {
		return false, nil
	}
	var submission model.TeamTranscriptionSubmission
	if err := tx.Where("task_id = ? AND team_id = ? AND charge_id = ? AND route_run = ?", charge.TaskID, charge.TeamID, charge.ID, charge.RouteRun).First(&submission).Error; err != nil {
		if errors.Is(err, gorm.ErrRecordNotFound) {
			return true, nil
		}
		return true, err
	}
	if submission.ChargeFingerprint != model.TeamGenerationChargeFingerprint(charge) || (submission.State != model.TeamTranscriptionReady && submission.State != model.TeamTranscriptionNotSent) {
		return true, nil
	}
	var quote model.TeamTranscriptionQuote
	if err := tx.Where("id = ? AND team_id = ? AND member_id = ?", submission.QuoteID, charge.TeamID, charge.MemberID).First(&quote).Error; err != nil || model.TeamTranscriptionQuoteFingerprint(quote) != submission.QuoteFingerprint {
		return true, nil
	}
	var attempts int64
	if err := tx.Model(&model.RouteAttempt{}).Where("task_id = ? AND route_run = ? AND (dispatch_state IN ? OR provider_request_id <> '')", charge.TaskID, charge.RouteRun, []string{"accepted", "submission_unknown"}).Count(&attempts).Error; err != nil || attempts != 0 {
		return true, err
	}
	var receipts int64
	if err := tx.Model(&model.ApiCallLog{}).Where("task_id = ? AND user_id = ? AND method = ? AND (status_code > 0 OR provider_request_id <> '')", charge.TaskID, charge.TeamID, "POST").Count(&receipts).Error; err != nil {
		return true, err
	}
	return receipts != 0, nil
}

func ReconcileTeamTranscription(tx *gorm.DB, charge model.TeamGenerationCharge) (bool, error) {
	if charge.Kind != "transcription" {
		return false, nil
	}
	if charge.Status != "reserved" {
		return true, nil
	}
	var task model.Task
	if err := tx.Where("id = ? AND user_id = ? AND project_id = ? AND route_run = ?", charge.TaskID, charge.TeamID, charge.CanvasID, charge.RouteRun).First(&task).Error; err != nil {
		return true, err
	}
	if task.Status == model.TaskStatusQueued || task.Status == model.TaskStatusRunning {
		return true, nil
	}
	var submission model.TeamTranscriptionSubmission
	if err := tx.Where("task_id = ? AND team_id = ? AND charge_id = ? AND route_run = ?", charge.TaskID, charge.TeamID, charge.ID, charge.RouteRun).First(&submission).Error; err != nil || submission.ChargeFingerprint != model.TeamGenerationChargeFingerprint(charge) {
		return true, nil
	}
	if task.Status == model.TaskStatusSucceeded && submission.State == model.TeamTranscriptionReceived {
		var saved, received transcription.Result
		if json.Unmarshal([]byte(task.ResultJSON), &saved) == nil && json.Unmarshal([]byte(submission.ResultJSON), &received) == nil && len(saved.Segments) > 0 && reflect.DeepEqual(saved, received) {
			return true, finalizeCharge(tx, charge, "settled", "generation-settled:"+charge.ID, charge.MemberID, "")
		}
	}
	if task.Status == model.TaskStatusFailed || task.Status == model.TaskStatusCancelled {
		blocked, err := TeamTranscriptionRefundBlocked(tx, charge)
		if err != nil {
			return true, err
		}
		if !blocked {
			return true, finalizeCharge(tx, charge, "refunded", "generation-refunded:"+charge.ID, charge.MemberID, "")
		}
	}
	return true, nil
}
