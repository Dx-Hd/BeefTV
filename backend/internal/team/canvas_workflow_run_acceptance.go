package team

import (
	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

// The workflow transition commits with its original reservation and task.
func acceptWorkflowConfirmation(tx *gorm.DB, row model.TeamCanvasWorkflowRun, confirmation TeamWorkflowConfirmation, charge model.TeamGenerationCharge) error {
	var current model.TeamCanvasWorkflowRun
	if err := tx.Where("id = ? AND team_id = ? AND member_id = ? AND step_operation_id = ?", row.ID, row.TeamID, row.MemberID, row.StepOperationID).First(&current).Error; err != nil {
		return err
	}
	if current.CanvasRevision != confirmation.CanvasRevision {
		return ErrGenerationChanged
	}
	if current.Status == "waiting_confirmation" {
		if err := checkWorkflowRetryAdmission(tx, current); err != nil {
			return err
		}
		expected := current
		expected.ConfirmedPoints = confirmation.Points
		expected.ConfigRevision = confirmation.ConfigRevision
		expected.RateRevision = confirmation.RateRevision
		if !workflowChargeMatches(expected, charge) {
			return ErrGenerationChanged
		}
		updated := tx.Model(&model.TeamCanvasWorkflowRun{}).Where("id = ? AND team_id = ? AND member_id = ? AND status = ? AND step_operation_id = ? AND canvas_revision = ?", row.ID, row.TeamID, row.MemberID, "waiting_confirmation", row.StepOperationID, confirmation.CanvasRevision).Updates(map[string]any{
			"status": "submitting", "confirmed_points": confirmation.Points, "config_revision": confirmation.ConfigRevision, "rate_revision": confirmation.RateRevision, "error": "",
		})
		if updated.Error != nil {
			return updated.Error
		}
		if updated.RowsAffected != 1 {
			return ErrGenerationChanged
		}
		return nil
	}
	if current.ConfirmedPoints != confirmation.Points || current.ConfigRevision != confirmation.ConfigRevision || current.RateRevision != confirmation.RateRevision || !workflowChargeMatches(current, charge) {
		return ErrGenerationChanged
	}
	return nil
}

func acceptWorkflowChainConfirmation(tx *gorm.DB, row model.TeamCanvasWorkflowRun, step model.TeamCanvasWorkflowRunStep, confirmation TeamWorkflowConfirmation, charge model.TeamGenerationCharge, references []workflowImageReference) error {
	if err := checkWorkflowRetryAdmission(tx, row); err != nil {
		return err
	}
	expected := row
	expected.ConfirmedPoints = confirmation.Points
	expected.ConfigRevision = confirmation.ConfigRevision
	expected.RateRevision = confirmation.RateRevision
	if row.CanvasRevision != confirmation.CanvasRevision || !workflowChainChargeMatches(expected, charge, references) {
		return ErrGenerationChanged
	}
	updates := map[string]any{"status": "submitting", "confirmed_points": confirmation.Points, "config_revision": confirmation.ConfigRevision, "rate_revision": confirmation.RateRevision, "error": ""}
	parent := tx.Model(&model.TeamCanvasWorkflowRun{}).Where("id = ? AND team_id = ? AND member_id = ? AND status = ? AND step_operation_id = ? AND canvas_revision = ?", row.ID, row.TeamID, row.MemberID, "waiting_confirmation", row.StepOperationID, confirmation.CanvasRevision).Updates(updates)
	if parent.Error != nil {
		return parent.Error
	}
	if parent.RowsAffected != 1 {
		return ErrGenerationChanged
	}
	updated := tx.Model(&model.TeamCanvasWorkflowRunStep{}).Where("id = ? AND team_id = ? AND run_id = ? AND status = ? AND step_operation_id = ?", step.ID, row.TeamID, row.ID, "waiting_confirmation", row.StepOperationID).Updates(updates)
	if updated.Error != nil {
		return updated.Error
	}
	if updated.RowsAffected != 1 {
		return ErrGenerationChanged
	}
	return nil
}
