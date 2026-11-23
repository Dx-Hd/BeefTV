package team

import (
	"encoding/json"
	"errors"
	"strings"
	"time"

	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

func ReconcileTeamText(tx *gorm.DB, charge model.TeamGenerationCharge) (bool, error) {
	if charge.Kind != "text" {
		return false, nil
	}
	if charge.Status != "reserved" {
		return true, nil
	}
	locked := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", charge.TeamID).UpdateColumn("team_id", gorm.Expr("team_id"))
	if locked.Error != nil {
		return true, locked.Error
	}
	if locked.RowsAffected != 1 {
		return true, ErrForbidden
	}
	var task model.Task
	if err := tx.Where("id = ? AND user_id = ? AND project_id = ?", charge.TaskID, charge.TeamID, charge.CanvasID).First(&task).Error; err != nil {
		return true, err
	}
	if task.RouteRun != charge.RouteRun || task.MediaSettlementPending() {
		return true, nil
	}
	if task.Status == model.TaskStatusQueued || task.Status == model.TaskStatusRunning {
		return true, nil
	}
	var submission model.TeamTextSubmission
	if err := tx.Where("task_id = ? AND team_id = ? AND charge_id = ? AND route_run = ?", charge.TaskID, charge.TeamID, charge.ID, charge.RouteRun).First(&submission).Error; err != nil {
		if errors.Is(err, gorm.ErrRecordNotFound) {
			return true, nil
		}
		return true, err
	}
	if submission.ChargeFingerprint != model.TeamGenerationChargeFingerprint(charge) {
		return true, nil
	}
	if task.Status == model.TaskStatusSucceeded && submission.State == model.TeamTextReceived && matchingTextResults(task.ResultJSON, submission.ResultJSON) {
		return true, finalizeCharge(tx, charge, "settled", "generation-settled:"+charge.ID, charge.MemberID, "")
	}
	if task.Status == model.TaskStatusFailed || task.Status == model.TaskStatusCancelled {
		notSent, err := generation.TeamTextDefinitelyNotSent(tx, charge)
		if err != nil {
			return true, err
		}
		if notSent {
			return true, finalizeCharge(tx, charge, "refunded", "generation-refunded:"+charge.ID, charge.MemberID, "")
		}
	}
	return true, tx.Model(&model.TeamGenerationCharge{}).Where("id = ? AND team_id = ? AND status = ?", charge.ID, charge.TeamID, "reserved").UpdateColumn("updated_at", time.Now().UTC()).Error
}

func matchingTextResults(first, second string) bool {
	var left, right struct {
		Mode string `json:"mode"`
		Text string `json:"text"`
	}
	return json.Unmarshal([]byte(first), &left) == nil && json.Unmarshal([]byte(second), &right) == nil && left.Mode == "text" && right.Mode == "text" && strings.TrimSpace(left.Text) != "" && left.Text == right.Text
}
