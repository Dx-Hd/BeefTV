package team

import (
	"encoding/json"
	"strings"

	cw "infinite-canvas/backend/internal/canvasworkflow"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"
	localtask "infinite-canvas/backend/internal/task"

	"gorm.io/gorm"
)

// The original operation is stable per run/step. Each retry is additionally
// tied to its failed task so that replaying prepare cannot start another attempt.
func workflowRetryParent(operation string) (string, bool) {
	_, digest, _ := strings.Cut(operation, ":")
	_, taskID, found := strings.Cut(digest, ":")
	return taskID, found
}

func validWorkflowAttempt(operation, base string) bool {
	if operation == base {
		return true
	}
	parent, found := strings.CutPrefix(operation, base+":")
	return found && workflowIdentifier(parent, 36) && !strings.Contains(parent, ":")
}

func workflowRetryAllowed(tx *gorm.DB, teamID, memberID, canvasID, nodeID, taskID string) (bool, error) {
	var charge model.TeamGenerationCharge
	if err := tx.Where("team_id = ? AND member_id = ? AND canvas_id = ? AND node_id = ? AND task_id = ?", teamID, memberID, canvasID, nodeID, taskID).First(&charge).Error; err != nil {
		return false, err
	}
	if charge.Kind != "image" || (charge.Status != "settled" && charge.Status != "refunded") {
		return false, nil
	}
	repo := repository.New(tx)
	parent, err := repo.TaskForUser(teamID, taskID)
	if err != nil {
		return false, err
	}
	if parent.ProjectID != canvasID || parent.Status != model.TaskStatusFailed || parent.RouteRun != charge.RouteRun {
		return false, nil
	}
	outcome, err := localtask.RetryOutcomeTx(repo, parent)
	return err == nil && localtask.RegenerableFailure(outcome), err
}

func checkWorkflowRetryAdmission(tx *gorm.DB, row model.TeamCanvasWorkflowRun) error {
	parent, retry := workflowRetryParent(row.StepOperationID)
	if !retry {
		return nil
	}
	ok, err := workflowRetryAllowed(tx, row.TeamID, row.MemberID, row.CanvasID, row.CanvasNodeID, parent)
	if err != nil {
		return err
	}
	if !ok {
		return ErrGenerationReview
	}
	return nil
}

func clearFailedWorkflowSlot(slot map[string]any, node cw.Node, prompt, failedTaskID string) error {
	old, _ := slot["metadata"].(map[string]any)
	if old["taskId"] != failedTaskID || canvasCopyTruthy(old["storageKey"]) || canvasCopyTruthy(old["content"]) ||
		old["model"] != node.Config["modelOption"] || old["prompt"] != prompt || old["composerContent"] != prompt ||
		old["size"] != node.Config["size"] || old["quality"] != node.Config["quality"] || old["count"] != "1" {
		return ErrGenerationChanged
	}
	return sanitizeCanvasCopyNode(old)
}

func (s *CanvasWorkspace) PrepareRetryTeamWorkflowStep(token, id, failedTaskID string, generation *Generation) (TeamWorkflowRun, error) {
	if generation == nil || !workflowIdentifier(id, 36) || !workflowIdentifier(failedTaskID, 36) || strings.Contains(failedTaskID, ":") {
		return TeamWorkflowRun{}, ErrInvalid
	}
	err := s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		var row model.TeamCanvasWorkflowRun
		if err := tx.Where("id = ? AND team_id = ?", id, member.TeamID).First(&row).Error; err != nil {
			return err
		}
		if row.MemberID != member.ID {
			return ErrForbidden
		}
		if parent, retry := workflowRetryParent(row.StepOperationID); retry && parent == failedTaskID {
			return nil
		}
		if row.Status != "failed" || row.TaskID != failedTaskID || row.ChargeID == "" {
			return ErrGenerationReview
		}
		allowed, err := workflowRetryAllowed(tx, row.TeamID, row.MemberID, row.CanvasID, row.CanvasNodeID, failedTaskID)
		if err != nil {
			return err
		}
		if !allowed {
			return ErrGenerationReview
		}
		var other int64
		if err := tx.Model(&model.TeamCanvasWorkflowRun{}).Where("team_id = ? AND canvas_id = ? AND instance_id = ? AND id <> ? AND status IN ?", row.TeamID, row.CanvasID, row.InstanceID, row.ID, []string{"waiting_confirmation", "waiting_next", "submitting", "running"}).Count(&other).Error; err != nil {
			return err
		}
		if other != 0 {
			return ErrGenerationReview
		}
		service := s.canvas.WithRepository(repository.New(tx))
		raw, err := service.UserCanvasProject(row.TeamID, row.CanvasID)
		if err != nil {
			return err
		}
		doc, err := readWorkflowChainCanvas(raw)
		if err != nil {
			return err
		}
		if err := prepareRetryWorkflowSlot(tx, row, doc); err != nil {
			return err
		}
		nodes, err := json.Marshal(doc.Nodes)
		if err != nil {
			return err
		}
		if err := protectGenerationNodes(tx, service, row.TeamID, row.CanvasID, nodes); err != nil {
			return err
		}
		patch, err := json.Marshal(map[string]json.RawMessage{"nodes": nodes})
		if err != nil {
			return err
		}
		summary, _, err := service.CommitUserCanvasDocument(row.TeamID, row.CanvasID, doc.Revision, patch)
		if err != nil {
			return err
		}
		// Strip the previous attempt suffix before appending the failed task.
		parts := strings.SplitN(row.StepOperationID, ":", 3)
		if len(parts) < 2 {
			return ErrGenerationReview
		}
		operation := parts[0] + ":" + parts[1] + ":" + failedTaskID
		updates := map[string]any{"status": "waiting_confirmation", "step_operation_id": operation, "canvas_revision": summary.Revision, "confirmed_points": 0, "config_revision": 0, "rate_revision": 0, "charge_id": "", "task_id": "", "resource_id": "", "error": ""}
		if isTeamWorkflowChain(row) {
			updated := tx.Model(&model.TeamCanvasWorkflowRunStep{}).Where("team_id = ? AND run_id = ? AND step_operation_id = ? AND task_id = ? AND status = 'failed'", row.TeamID, row.ID, row.StepOperationID, failedTaskID).Updates(updates)
			if updated.Error != nil {
				return updated.Error
			}
			if updated.RowsAffected != 1 {
				return ErrGenerationChanged
			}
		}
		updated := tx.Model(&model.TeamCanvasWorkflowRun{}).Where("id = ? AND team_id = ? AND status = 'failed' AND task_id = ? AND step_operation_id = ?", row.ID, row.TeamID, failedTaskID, row.StepOperationID).Updates(updates)
		if updated.Error != nil {
			return updated.Error
		}
		if updated.RowsAffected != 1 {
			return ErrGenerationChanged
		}
		// Validate the frozen edges, delivered parent resources and current pricing
		// before committing the prepared retry. Confirmation obtains a fresh quote.
		bound := *generation
		bound.db = tx
		workspace := *s
		workspace.db = tx
		_, err = workspace.QuoteTeamWorkflowRun(token, id, &bound)
		return err
	})
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	return s.GetTeamWorkflowRun(token, id, generation)
}

func prepareRetryWorkflowSlot(tx *gorm.DB, row model.TeamCanvasWorkflowRun, doc workflowChainCanvas) error {
	if !isTeamWorkflowChain(row) {
		template, err := teamWorkflowRow(tx, row.TeamID, row.TemplateID, row.TemplateRevision)
		if err != nil {
			return err
		}
		var def cw.Definition
		if err := json.Unmarshal([]byte(template.DefinitionJSON), &def); err != nil {
			return err
		}
		node, input, text, err := teamWorkflowTextImage(def)
		if err != nil {
			return err
		}
		if !text {
			node, err = teamWorkflowImage(def)
			if err != nil {
				return err
			}
		}
		slotID, err := prepareSingleWorkflowSlot(doc, row.InstanceID, row.TemplateID, row.TemplateRevision, def, node, input, text, row.TaskID)
		if err != nil {
			return err
		}
		if slotID != row.CanvasNodeID {
			return ErrGenerationChanged
		}
		return nil
	}
	steps, err := workflowChainSteps(tx, row)
	if err != nil {
		return err
	}
	index, step, err := currentWorkflowChainStep(steps, row)
	if err != nil || step.Status != "failed" || step.TaskID != row.TaskID {
		return ErrGenerationReview
	}
	graph, err := frozenWorkflowImageGraph(steps)
	if err != nil {
		return err
	}
	slots, err := workflowChainSlots(doc, row.InstanceID, row.TemplateID, row.TemplateRevision, graph, false)
	if err != nil {
		return err
	}
	if !workflowChainSlotsMatchSteps(slots, steps) {
		return ErrGenerationChanged
	}
	node := graph.Order[index]
	prompt, err := workflowGraphPrompt(graph, node)
	if err != nil {
		return err
	}
	slot := slots[node.ID]
	if err := clearFailedWorkflowSlot(slot, node, prompt, row.TaskID); err != nil {
		return err
	}
	return prepareWorkflowImageSlot(slot, node, prompt)
}
