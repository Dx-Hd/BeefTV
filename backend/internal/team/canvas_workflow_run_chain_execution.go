package team

import (
	"context"
	"errors"

	cw "infinite-canvas/backend/internal/canvasworkflow"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

func currentWorkflowChainStep(steps []model.TeamCanvasWorkflowRunStep, row model.TeamCanvasWorkflowRun) (int, model.TeamCanvasWorkflowRunStep, error) {
	for i, step := range steps {
		if step.StepOperationID == row.StepOperationID && step.NodeID == row.NodeID && step.CanvasNodeID == row.CanvasNodeID && step.CanvasRevision == row.CanvasRevision {
			return i, step, nil
		}
	}
	return 0, model.TeamCanvasWorkflowRunStep{}, ErrGenerationReview
}

func (s *CanvasWorkspace) quoteTeamWorkflowChain(token, id string, generation *Generation) (GenerationQuote, error) {
	var quote GenerationQuote
	err := generation.db.Transaction(func(tx *gorm.DB) error {
		member, err := generationMember(tx, token)
		if err != nil {
			return err
		}
		var row model.TeamCanvasWorkflowRun
		if err := tx.Where("id = ? AND team_id = ?", id, member.TeamID).First(&row).Error; err != nil {
			return err
		}
		if row.MemberID != member.ID {
			return ErrForbidden
		}
		if !isTeamWorkflowChain(row) || row.Status != "waiting_confirmation" {
			return cw.BadRequest("请先核对原工作流操作")
		}
		steps, err := workflowChainSteps(tx, row)
		if err != nil {
			return err
		}
		index, step, err := currentWorkflowChainStep(steps, row)
		if err != nil || step.Status != "waiting_confirmation" {
			return ErrGenerationReview
		}
		service := s.canvas.WithRepository(repository.New(tx))
		raw, err := service.UserCanvasProject(member.TeamID, row.CanvasID)
		if err != nil {
			return err
		}
		doc, err := readWorkflowChainCanvas(raw)
		if err != nil || doc.Revision != row.CanvasRevision {
			return ErrGenerationChanged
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
		if err := workflowGraphTextMatches(slots, graph, row.InstanceID); err != nil {
			return err
		}
		slot := slots[step.NodeID]
		if slot["id"] != step.CanvasNodeID || validateWorkflowImageSlot(slot) != nil {
			return ErrGenerationChanged
		}
		metadata, _ := slot["metadata"].(map[string]any)
		node := graph.Order[index]
		prompt, err := workflowGraphPrompt(graph, node)
		if err != nil {
			return err
		}
		if metadata["model"] != node.Config["modelOption"] || metadata["prompt"] != prompt || metadata["composerContent"] != prompt || metadata["size"] != node.Config["size"] || metadata["quality"] != node.Config["quality"] || metadata["count"] != "1" {
			return ErrGenerationChanged
		}
		references, err := workflowImageReferences(steps, graph, step)
		if err != nil {
			return err
		}
		for _, reference := range references {
			var parent *model.TeamCanvasWorkflowRunStep
			for i := range steps {
				if steps[i].NodeID == reference.NodeID {
					parent = &steps[i]
					break
				}
			}
			metadata, _ := slots[reference.NodeID]["metadata"].(map[string]any)
			if parent == nil || parent.Status != "succeeded" || parent.ResourceID != reference.ResourceID || parent.ResourceFingerprint != reference.Fingerprint || metadata["taskId"] != parent.TaskID || metadata["storageKey"] != "resource:"+reference.ResourceID || !workflowChainReferenceReady(metadata) {
				return ErrGenerationChanged
			}
			fingerprint, err := s.workflowResourceFingerprint(tx, member.TeamID, reference.ResourceID)
			if err != nil || fingerprint != reference.Fingerprint {
				return ErrGenerationChanged
			}
		}
		quote, _, err = generation.inspect(tx, member, row.CanvasID, row.CanvasNodeID)
		if err != nil {
			return err
		}
		if quote.CanvasRevision != row.CanvasRevision || quote.Pricing.Kind != "image" || quote.MaskNodeID != "" || quote.PromptFingerprint != "" || quote.EffectivePrompt != "" {
			return ErrGenerationChanged
		}
		if len(quote.ReferenceNodeIDs) != len(references) || quote.Pricing.ReferenceImages != len(references) {
			return ErrGenerationChanged
		}
		for index, reference := range references {
			if quote.ReferenceNodeIDs[index] != reference.CanvasID {
				return ErrGenerationChanged
			}
		}
		return nil
	})
	return quote, err
}

func workflowChainChargeMatches(row model.TeamCanvasWorkflowRun, charge model.TeamGenerationCharge, references []workflowImageReference) bool {
	if !workflowChargeMatches(row, charge) {
		return false
	}
	if len(references) == 0 {
		return charge.ImageReferenceSnapshot == ""
	}
	keys := make([]string, 0, len(references))
	for _, reference := range references {
		keys = append(keys, "resource:"+reference.ResourceID)
	}
	return charge.ImageReferenceSnapshot == model.TeamImageReferenceSnapshot(keys)
}

func (s *CanvasWorkspace) submitWorkflowChainStep(generation *Generation, token string, row model.TeamCanvasWorkflowRun, confirmation TeamWorkflowConfirmation, request GenerationRequest) error {
	return generation.db.Transaction(func(tx *gorm.DB) error {
		member, err := generationMember(tx, token)
		if err != nil {
			return err
		}
		var current model.TeamCanvasWorkflowRun
		if err := tx.Where("id = ? AND team_id = ? AND member_id = ? AND status = ? AND step_operation_id = ?", row.ID, member.TeamID, member.ID, "waiting_confirmation", row.StepOperationID).First(&current).Error; err != nil {
			return err
		}
		var saved model.TeamCanvasWorkflowRunStep
		if err := tx.Where("team_id = ? AND run_id = ? AND status = ? AND step_operation_id = ?", member.TeamID, row.ID, "waiting_confirmation", row.StepOperationID).First(&saved).Error; err != nil {
			return err
		}
		steps, err := workflowChainSteps(tx, current)
		if err != nil {
			return err
		}
		graph, err := frozenWorkflowImageGraph(steps)
		if err != nil {
			return err
		}
		references, err := workflowImageReferences(steps, graph, saved)
		if err != nil {
			return err
		}
		for _, reference := range references {
			if err := s.lockWorkflowResource(tx, member.TeamID, reference.ResourceID, reference.Fingerprint); err != nil {
				return err
			}
		}
		bound := *generation
		bound.db = tx
		_, _, err = bound.submit(token, request, func(tx *gorm.DB, charge model.TeamGenerationCharge) error {
			return acceptWorkflowChainConfirmation(tx, current, saved, confirmation, charge, references)
		})
		return err
	})
}

func (s *CanvasWorkspace) recoverWorkflowChainConfirmation(token string, row model.TeamCanvasWorkflowRun, confirmation TeamWorkflowConfirmation, generation *Generation) (TeamWorkflowRun, error) {
	var prior model.TeamCanvasWorkflowRunStep
	if err := s.db.Where("team_id = ? AND run_id = ? AND step_operation_id = ?", row.TeamID, row.ID, confirmation.StepOperationID).First(&prior).Error; err != nil {
		return TeamWorkflowRun{}, ErrGenerationChanged
	}
	if prior.CanvasRevision != confirmation.CanvasRevision || prior.ConfigRevision != confirmation.ConfigRevision || prior.RateRevision != confirmation.RateRevision || prior.ConfirmedPoints != confirmation.Points || prior.Status == "pending" || prior.Status == "waiting_confirmation" || (prior.Status == "cancelled" && prior.ChargeID == "") {
		return TeamWorkflowRun{}, ErrGenerationChanged
	}
	return s.GetTeamWorkflowRun(token, row.ID, generation)
}

func (s *CanvasWorkspace) confirmTeamWorkflowChain(token string, row model.TeamCanvasWorkflowRun, confirmation TeamWorkflowConfirmation, generation *Generation) (TeamWorkflowRun, error) {
	if !workflowIdentifier(confirmation.StepOperationID, 128) {
		return TeamWorkflowRun{}, ErrInvalid
	}
	if confirmation.StepOperationID != row.StepOperationID {
		return s.recoverWorkflowChainConfirmation(token, row, confirmation, generation)
	}
	if row.Status != "waiting_confirmation" {
		return s.recoverWorkflowChainConfirmation(token, row, confirmation, generation)
	}
	quote, err := s.quoteTeamWorkflowChain(token, row.ID, generation)
	if err != nil {
		current, member, readErr := s.teamWorkflowRunRow(token, row.ID, true)
		if readErr == nil && member.ID == row.MemberID && (current.Status != "waiting_confirmation" || current.StepOperationID != row.StepOperationID) {
			return s.recoverWorkflowChainConfirmation(token, current, confirmation, generation)
		}
		return TeamWorkflowRun{}, err
	}
	if quote.CanvasRevision != confirmation.CanvasRevision || quote.ConfigRevision != confirmation.ConfigRevision || quote.Pricing.RateRevision != confirmation.RateRevision || quote.Pricing.Points != confirmation.Points {
		return TeamWorkflowRun{}, ErrGenerationChanged
	}
	request := GenerationRequest{OperationID: row.StepOperationID, CanvasID: row.CanvasID, NodeID: row.CanvasNodeID, CanvasRevision: row.CanvasRevision, ConfigRevision: confirmation.ConfigRevision, RateRevision: confirmation.RateRevision}
	if err = s.submitWorkflowChainStep(generation, token, row, confirmation, request); err != nil {
		current, member, readErr := s.teamWorkflowRunRow(token, row.ID, true)
		if readErr == nil && member.ID == row.MemberID && (current.Status != "waiting_confirmation" || current.StepOperationID != row.StepOperationID) {
			return s.recoverWorkflowChainConfirmation(token, current, confirmation, generation)
		}
		return TeamWorkflowRun{}, err
	}
	return s.GetTeamWorkflowRun(token, row.ID, generation)
}

func (s *CanvasWorkspace) finishWorkflowChainStep(row model.TeamCanvasWorkflowRun, step model.TeamCanvasWorkflowRunStep, charge model.TeamGenerationCharge, status, resourceID, message string) error {
	return s.db.Transaction(func(tx *gorm.DB) error {
		var current model.TeamCanvasWorkflowRun
		if err := tx.Where("id = ? AND team_id = ? AND status = ? AND step_operation_id = ? AND charge_id = ?", row.ID, row.TeamID, "running", row.StepOperationID, charge.ID).First(&current).Error; err != nil {
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return nil
			}
			return err
		}
		updates := map[string]any{"status": status, "error": message}
		parentStatus := status
		if status == "succeeded" {
			locked := tx.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ?", row.CanvasID, row.TeamID).UpdateColumn("revision", gorm.Expr("revision"))
			if locked.Error != nil || locked.RowsAffected != 1 {
				return ErrGenerationReview
			}
			lockedResource := tx.Model(&model.Resource{}).Where("id = ? AND user_id = ? AND kind = ? AND status = ?", resourceID, row.TeamID, "image", model.ResourceStatusReady).UpdateColumn("id", gorm.Expr("id"))
			if lockedResource.Error != nil || lockedResource.RowsAffected != 1 {
				return ErrGenerationReview
			}
			fingerprint, err := s.workflowResourceFingerprint(tx, row.TeamID, resourceID)
			if err != nil {
				return err
			}
			service := s.canvas.WithRepository(repository.New(tx))
			raw, err := service.UserCanvasProject(row.TeamID, row.CanvasID)
			if err != nil {
				return err
			}
			doc, err := readWorkflowChainCanvas(raw)
			if err != nil || doc.Revision < row.CanvasRevision {
				return ErrGenerationReview
			}
			steps, err := workflowChainSteps(tx, row)
			if err != nil {
				return err
			}
			index, _, err := currentWorkflowChainStep(steps, row)
			if err != nil {
				return err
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
			metadata, _ := slots[step.NodeID]["metadata"].(map[string]any)
			if slots[step.NodeID]["id"] != step.CanvasNodeID || metadata["taskId"] != charge.TaskID || metadata["storageKey"] != "resource:"+resourceID || !workflowChainReferenceReady(metadata) {
				return ErrGenerationReview
			}
			updates["resource_id"], updates["resource_fingerprint"], updates["delivery_canvas_revision"] = resourceID, fingerprint, doc.Revision
			if index+1 < len(steps) {
				parentStatus = "waiting_next"
			}
		}
		updated := tx.Model(&model.TeamCanvasWorkflowRunStep{}).Where("id = ? AND team_id = ? AND run_id = ? AND status IN ?", step.ID, row.TeamID, row.ID, []string{"running", "submitting"}).Updates(updates)
		if updated.Error != nil {
			return updated.Error
		}
		if updated.RowsAffected != 1 {
			return ErrGenerationReview
		}
		updated = tx.Model(&model.TeamCanvasWorkflowRun{}).Where("id = ? AND team_id = ? AND status = ? AND step_operation_id = ? AND charge_id = ?", row.ID, row.TeamID, "running", row.StepOperationID, charge.ID).Updates(map[string]any{"status": parentStatus, "resource_id": resourceID, "error": message})
		if updated.Error != nil {
			return updated.Error
		}
		if updated.RowsAffected != 1 {
			return ErrGenerationReview
		}
		return nil
	})
}

func (s *CanvasWorkspace) getTeamWorkflowChain(token string, row model.TeamCanvasWorkflowRun, generation *Generation) (TeamWorkflowRun, error) {
	steps, err := workflowChainSteps(s.db, row)
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	_, step, err := currentWorkflowChainStep(steps, row)
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	if row.Status != "submitting" && row.Status != "running" {
		return workflowChainView(s.db, row)
	}
	if generation == nil {
		return TeamWorkflowRun{}, ErrGenerationMode
	}
	graph, err := frozenWorkflowImageGraph(steps)
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	references, err := workflowImageReferences(steps, graph, step)
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	var charge model.TeamGenerationCharge
	err = s.db.Where("team_id = ? AND operation_id = ?", row.TeamID, row.StepOperationID).First(&charge).Error
	if errors.Is(err, gorm.ErrRecordNotFound) && row.Status == "submitting" {
		view, viewErr := workflowChainView(s.db, row)
		view.Error = "尚未找到原操作回执，请继续核对，暂勿重新生成"
		return view, viewErr
	}
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	if !workflowChainChargeMatches(row, charge, references) || (row.ChargeID != "" && row.ChargeID != charge.ID) || (row.TaskID != "" && row.TaskID != charge.TaskID) || (step.ChargeID != "" && step.ChargeID != charge.ID) || (step.TaskID != "" && step.TaskID != charge.TaskID) {
		return TeamWorkflowRun{}, ErrGenerationReview
	}
	err = s.db.Transaction(func(tx *gorm.DB) error {
		updated := tx.Model(&model.TeamCanvasWorkflowRun{}).Where("id = ? AND team_id = ? AND step_operation_id = ? AND status IN ?", row.ID, row.TeamID, row.StepOperationID, []string{"submitting", "running"}).Updates(map[string]any{"status": "running", "charge_id": charge.ID, "task_id": charge.TaskID})
		if updated.Error != nil {
			return updated.Error
		}
		if updated.RowsAffected == 0 {
			return nil
		}
		updated = tx.Model(&model.TeamCanvasWorkflowRunStep{}).Where("id = ? AND team_id = ? AND run_id = ? AND status IN ?", step.ID, row.TeamID, row.ID, []string{"submitting", "running"}).Updates(map[string]any{"status": "running", "charge_id": charge.ID, "task_id": charge.TaskID})
		if updated.Error != nil {
			return updated.Error
		}
		if updated.RowsAffected != 1 {
			return ErrGenerationReview
		}
		return nil
	})
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	status, err := generation.Status(token, charge.ID)
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	if !workflowChainChargeMatches(row, status.Charge, references) {
		return TeamWorkflowRun{}, ErrGenerationReview
	}
	terminal, resourceID, message := "", "", ""
	if status.Outcome != nil && status.Task == model.TaskStatusSucceeded && status.Outcome.Phase == "ready" && status.Charge.Status == "settled" {
		resourceID, err = s.teamWorkflowDeliveredResource(row, status.Charge, generation)
		if err != nil {
			return TeamWorkflowRun{}, err
		}
		if resourceID != "" {
			terminal = "succeeded"
		} else {
			message = "任务已完成，正在核对团队画布中的原任务产物"
		}
	} else if status.Outcome != nil && status.Outcome.Phase == "failed" && status.Charge.Status != "reserved" {
		terminal, message = "failed", status.Error
		if message == "" {
			message = "原任务失败，请核对扣费回执"
		}
	} else if status.Task == model.TaskStatusCancelled && status.Charge.Status != "reserved" && status.Outcome != nil && status.Outcome.Phase != "retrievable" {
		terminal = "cancelled"
	} else if status.Outcome != nil && status.Outcome.Phase == "retrievable" {
		message = "原任务仍需核对或取回，请勿重新生成"
	}
	if terminal != "" {
		if err := s.finishWorkflowChainStep(row, step, charge, terminal, resourceID, message); err != nil {
			return TeamWorkflowRun{}, err
		}
	}
	row, _, err = s.teamWorkflowRunRow(token, row.ID, false)
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	view, err := workflowChainView(s.db, row)
	if terminal == "" && message != "" {
		view.Error = message
	}
	return view, err
}

func (s *CanvasWorkspace) cancelTeamWorkflowChain(ctx context.Context, token string, row model.TeamCanvasWorkflowRun, member model.TeamMember, generation *Generation) (TeamWorkflowRun, error) {
	if row.MemberID != member.ID && member.Role != RoleAdmin {
		return TeamWorkflowRun{}, ErrForbidden
	}
	if row.Status == "waiting_confirmation" || row.Status == "waiting_next" {
		err := s.scopedDB(token, true, func(tx *gorm.DB, current model.TeamMember) error {
			if current.TeamID != row.TeamID || (current.ID != row.MemberID && current.Role != RoleAdmin) {
				return ErrForbidden
			}
			updated := tx.Model(&model.TeamCanvasWorkflowRun{}).Where("id = ? AND team_id = ? AND status = ? AND step_operation_id = ?", row.ID, row.TeamID, row.Status, row.StepOperationID).Update("status", "cancelled")
			if updated.Error != nil || updated.RowsAffected == 0 {
				return updated.Error
			}
			return tx.Model(&model.TeamCanvasWorkflowRunStep{}).Where("team_id = ? AND run_id = ? AND status IN ?", row.TeamID, row.ID, []string{"waiting_confirmation", "pending"}).Update("status", "cancelled").Error
		})
		if err != nil {
			return TeamWorkflowRun{}, err
		}
	}
	view, err := s.GetTeamWorkflowRun(token, row.ID, generation)
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	if view.Status == "running" && view.TaskID != "" {
		if _, err := generation.Cancel(ctx, token, view.TaskID); err != nil {
			return TeamWorkflowRun{}, err
		}
		return s.GetTeamWorkflowRun(token, row.ID, generation)
	}
	return view, nil
}
