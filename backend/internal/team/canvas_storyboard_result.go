package team

import (
	"bytes"
	"encoding/json"
	"strings"

	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

type StoryboardGenerationStatus struct {
	Receipt         StoryboardGenerationReceipt `json:"receipt"`
	TaskStatus      model.TaskStatus            `json:"taskStatus"`
	Progress        int                         `json:"progress"`
	RecoveryState   string                      `json:"recoveryState"`
	ResultAvailable bool                        `json:"resultAvailable"`
	ResultText      string                      `json:"resultText,omitempty"`
}

func loadStoryboardRun(tx *gorm.DB, token, operationID string) (model.TeamMember, model.TeamCanvasStoryboardRun, model.TeamGenerationCharge, error) {
	member, err := generationMember(tx, token)
	if err != nil {
		return member, model.TeamCanvasStoryboardRun{}, model.TeamGenerationCharge{}, err
	}
	operationID = strings.TrimSpace(operationID)
	if operationID == "" || len(operationID) > 128 {
		return member, model.TeamCanvasStoryboardRun{}, model.TeamGenerationCharge{}, ErrInvalid
	}
	var run model.TeamCanvasStoryboardRun
	if err := tx.Where("team_id = ? AND operation_id = ?", member.TeamID, operationID).First(&run).Error; err != nil {
		return member, run, model.TeamGenerationCharge{}, err
	}
	if run.MemberID != member.ID {
		return member, run, model.TeamGenerationCharge{}, ErrForbidden
	}
	var charge model.TeamGenerationCharge
	if err := tx.Where("id = ? AND team_id = ? AND member_id = ? AND operation_id = ? AND task_id = ? AND canvas_id = ? AND node_id = ? AND kind = ?", run.ChargeID, member.TeamID, member.ID, run.OperationID, run.TaskID, run.CanvasID, run.NodeID, "text").First(&charge).Error; err != nil {
		return member, run, charge, ErrGenerationReview
	}
	if run.CanvasRevision != charge.CanvasRevision {
		return member, run, charge, ErrGenerationReview
	}
	return member, run, charge, nil
}

func (g *Generation) StoryboardByOperation(token, operationID string) (StoryboardGenerationStatus, error) {
	var status StoryboardGenerationStatus
	err := g.db.Transaction(func(tx *gorm.DB) error {
		member, run, charge, err := loadStoryboardRun(tx, token, operationID)
		if err != nil {
			return err
		}
		if charge.Status == "reserved" {
			if _, err := ReconcileTeamText(tx, charge); err != nil {
				return err
			}
			if err := tx.First(&charge, "id = ?", charge.ID).Error; err != nil {
				return err
			}
		}
		var task model.Task
		if err := tx.Select("id", "user_id", "project_id", "route_run", "status", "progress").Where("id = ? AND user_id = ? AND project_id = ? AND route_run = ?", run.TaskID, member.TeamID, run.CanvasID, charge.RouteRun).First(&task).Error; err != nil {
			return ErrGenerationReview
		}
		var saved model.TeamTextSubmission
		if err := tx.Where("task_id = ? AND team_id = ? AND charge_id = ? AND route_run = ?", task.ID, member.TeamID, charge.ID, charge.RouteRun).First(&saved).Error; err != nil || saved.ChargeFingerprint != model.TeamGenerationChargeFingerprint(charge) {
			return ErrGenerationReview
		}
		status = StoryboardGenerationStatus{Receipt: storyboardReceipt(run, charge), TaskStatus: task.Status, Progress: task.Progress, RecoveryState: saved.State}
		if saved.State == model.TeamTextReceived && task.Status != model.TaskStatusQueued && task.Status != model.TaskStatusRunning {
			var result struct {
				Mode string `json:"mode"`
				Text string `json:"text"`
			}
			if json.Unmarshal([]byte(saved.ResultJSON), &result) != nil || result.Mode != "text" || strings.TrimSpace(result.Text) == "" {
				return ErrGenerationReview
			}
			status.ResultAvailable, status.ResultText = true, result.Text
		}
		return nil
	})
	return status, err
}

func (g *Generation) ApplyStoryboard(token, operationID string, expectedRevision int64) (StoryboardGenerationReceipt, bool, error) {
	if expectedRevision < 1 {
		return StoryboardGenerationReceipt{}, false, ErrInvalid
	}
	status, err := g.StoryboardByOperation(token, operationID)
	if err != nil {
		return StoryboardGenerationReceipt{}, false, err
	}
	if status.Receipt.AppliedRevision > 0 {
		return status.Receipt, true, nil
	}
	if !status.ResultAvailable {
		return StoryboardGenerationReceipt{}, false, ErrGenerationReview
	}
	charge, text, err := g.RecoverTextResult(token, status.Receipt.TaskID)
	if err != nil {
		return StoryboardGenerationReceipt{}, false, err
	}
	if charge.TaskID != status.Receipt.TaskID || text != status.ResultText {
		return StoryboardGenerationReceipt{}, false, ErrGenerationReview
	}
	var receipt StoryboardGenerationReceipt
	replayed := false
	err = g.db.Transaction(func(tx *gorm.DB) error {
		member, run, currentCharge, err := loadStoryboardRun(tx, token, operationID)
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
		if run.AppliedRevision > 0 {
			receipt, replayed = storyboardReceipt(run, currentCharge), true
			return nil
		}
		if currentCharge.ID != charge.ID || currentCharge.Status != "settled" {
			return ErrGenerationReview
		}
		var saved model.TeamTextSubmission
		if err := tx.Where("task_id = ? AND team_id = ? AND charge_id = ? AND route_run = ? AND state = ?", run.TaskID, member.TeamID, currentCharge.ID, currentCharge.RouteRun, model.TeamTextReceived).First(&saved).Error; err != nil || saved.ChargeFingerprint != model.TeamGenerationChargeFingerprint(currentCharge) {
			return ErrGenerationReview
		}
		var result struct {
			Mode string `json:"mode"`
			Text string `json:"text"`
		}
		if json.Unmarshal([]byte(saved.ResultJSON), &result) != nil || result.Mode != "text" || result.Text != text {
			return ErrGenerationReview
		}
		locked = tx.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ? AND revision = ?", run.CanvasID, member.TeamID, expectedRevision).UpdateColumn("revision", gorm.Expr("revision"))
		if locked.Error != nil {
			return locked.Error
		}
		if locked.RowsAffected != 1 {
			return ErrGenerationChanged
		}
		domain := g.binder.BindDomain(tx)
		raw, err := domain.UserCanvasProject(member.TeamID, run.CanvasID)
		if err != nil {
			return err
		}
		content, err := buildTeamStoryboardContextWithSkills(raw, run.CanvasID, run.NodeID, currentCharge.ModelKey, storyboardReferences(tx, domain, member.TeamID, true), storyboardSkills(tx, g, member, true), storyboardNodeReferences(tx, domain, member.TeamID, run.CanvasID, true))
		if err != nil || content.ContextHash != run.ContextHash || content.RowsHash != run.RowsHash {
			return ErrGenerationChanged
		}
		var document map[string]any
		decoder := json.NewDecoder(bytes.NewReader(raw))
		decoder.UseNumber()
		if decoder.Decode(&document) != nil {
			return ErrGenerationChanged
		}
		rows, err := storyboardResultRows(text, document, content)
		if err != nil {
			return err
		}
		if err := replaceStoryboardDocumentRows(document, run.NodeID, rows); err != nil {
			return err
		}
		updated, err := json.Marshal(document)
		if err != nil {
			return err
		}
		summary, _, err := domain.CommitUserCanvasDocument(member.TeamID, run.CanvasID, expectedRevision, updated)
		if err != nil {
			return err
		}
		if summary.Revision <= expectedRevision {
			return ErrGenerationReview
		}
		resultHash, err := storyboardDigest(text)
		if err != nil {
			return err
		}
		applied := tx.Model(&model.TeamCanvasStoryboardRun{}).Where("id = ? AND team_id = ? AND member_id = ? AND applied_revision = 0", run.ID, member.TeamID, member.ID).Updates(map[string]any{"applied_revision": summary.Revision, "result_hash": resultHash})
		if applied.Error != nil {
			return applied.Error
		}
		if applied.RowsAffected != 1 {
			return ErrGenerationReview
		}
		run.AppliedRevision, run.ResultHash = summary.Revision, resultHash
		receipt = storyboardReceipt(run, currentCharge)
		return nil
	})
	return receipt, replayed, err
}
