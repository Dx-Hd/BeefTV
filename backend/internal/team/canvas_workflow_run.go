package team

import (
	"context"
	"encoding/json"
	"errors"
	"strings"
	"time"

	cw "infinite-canvas/backend/internal/canvasworkflow"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type TeamWorkflowRun struct {
	CanRetryStep         bool        `json:"canRetryStep,omitempty"`
	ID                   string      `json:"id"`
	TeamID               string      `json:"teamId"`
	MemberID             string      `json:"memberId"`
	ClientOperationID    string      `json:"clientOperationId"`
	CanvasID             string      `json:"canvasId"`
	InstanceID           string      `json:"instanceId"`
	CanvasNodeID         string      `json:"canvasNodeId"`
	StepOperationID      string      `json:"stepOperationId,omitempty"`
	StepIndex            int         `json:"stepIndex,omitempty"`
	StepCount            int         `json:"stepCount,omitempty"`
	ReferenceNodeID      string      `json:"referenceNodeId,omitempty"`
	ReferenceResourceID  string      `json:"referenceResourceId,omitempty"`
	ReferenceNodeIDs     []string    `json:"referenceNodeIds,omitempty"`
	ReferenceResourceIDs []string    `json:"referenceResourceIds,omitempty"`
	SourceCanvasRevision int64       `json:"sourceCanvasRevision"`
	CanvasRevision       int64       `json:"canvasRevision"`
	TemplateID           string      `json:"templateId"`
	TemplateName         string      `json:"templateName"`
	TemplateRevision     int         `json:"templateRevision"`
	Status               string      `json:"status"`
	Error                string      `json:"error,omitempty"`
	ChargeID             string      `json:"chargeId,omitempty"`
	TaskID               string      `json:"taskId,omitempty"`
	Points               int64       `json:"points"`
	Steps                []cw.Step   `json:"steps"`
	Outputs              []cw.Output `json:"outputs"`
	CreatedAt            time.Time   `json:"createdAt"`
	UpdatedAt            time.Time   `json:"updatedAt"`
}

type TeamWorkflowConfirmation struct {
	CanvasRevision  int64  `json:"canvasRevision"`
	ConfigRevision  int64  `json:"configRevision"`
	RateRevision    int64  `json:"rateRevision"`
	Points          int64  `json:"points"`
	StepOperationID string `json:"stepOperationId,omitempty"`
}

func teamWorkflowRunView(row model.TeamCanvasWorkflowRun) TeamWorkflowRun {
	status, stepStatus := row.Status, "pending"
	switch row.Status {
	case "submitting":
		status, stepStatus = "checking", "running"
	case "running":
		stepStatus = "running"
	case "succeeded":
		stepStatus = "succeeded"
	case "failed", "cancelled":
		stepStatus = row.Status
	}
	step := cw.Step{NodeID: row.NodeID, Title: row.NodeTitle, Status: stepStatus, TaskID: row.TaskID, ResourceID: row.ResourceID, Error: row.Error}
	outputs := []cw.Output{}
	if row.Status == "succeeded" && row.ResourceID != "" {
		outputs = append(outputs, cw.Output{NodeID: row.NodeID, MediaType: "image", ResourceID: row.ResourceID})
	}
	view := TeamWorkflowRun{ID: row.ID, TeamID: row.TeamID, MemberID: row.MemberID, ClientOperationID: row.ClientOperationID, CanvasID: row.CanvasID, InstanceID: row.InstanceID, CanvasNodeID: row.CanvasNodeID,
		SourceCanvasRevision: row.SourceCanvasRevision, CanvasRevision: row.CanvasRevision, TemplateID: row.TemplateID, TemplateName: row.TemplateName,
		TemplateRevision: row.TemplateRevision, Status: status, Error: row.Error, ChargeID: row.ChargeID, TaskID: row.TaskID,
		Points: row.ConfirmedPoints, Steps: []cw.Step{step}, Outputs: outputs, CreatedAt: row.CreatedAt, UpdatedAt: row.UpdatedAt}
	if _, retry := workflowRetryParent(row.StepOperationID); retry {
		view.StepOperationID = row.StepOperationID
	}
	return view
}

func (s *CanvasWorkspace) teamWorkflowRunRow(token, id string, write bool) (model.TeamCanvasWorkflowRun, model.TeamMember, error) {
	var row model.TeamCanvasWorkflowRun
	var member model.TeamMember
	if !workflowIdentifier(id, 36) {
		return row, member, ErrInvalid
	}
	err := s.scopedDB(token, write, func(tx *gorm.DB, current model.TeamMember) error {
		member = current
		return tx.Where("id = ? AND team_id = ?", id, current.TeamID).First(&row).Error
	})
	return row, member, err
}

func (s *CanvasWorkspace) QuoteTeamWorkflowRun(token, id string, generation *Generation) (GenerationQuote, error) {
	if generation == nil {
		return GenerationQuote{}, ErrGenerationMode
	}
	row, member, err := s.teamWorkflowRunRow(token, id, true)
	if err != nil {
		return GenerationQuote{}, err
	}
	if row.MemberID != member.ID {
		return GenerationQuote{}, ErrForbidden
	}
	if isTeamWorkflowChain(row) {
		return s.quoteTeamWorkflowChain(token, id, generation)
	}
	if row.Status != "waiting_confirmation" {
		return GenerationQuote{}, cw.BadRequest("请先核对原工作流操作")
	}
	quote, err := generation.Quote(token, row.CanvasID, row.CanvasNodeID)
	if err != nil {
		return GenerationQuote{}, err
	}
	if quote.CanvasRevision != row.CanvasRevision || quote.Pricing.Kind != "image" || len(quote.ReferenceNodeIDs) != 0 || quote.MaskNodeID != "" || quote.PromptFingerprint != "" || quote.EffectivePrompt != "" {
		return GenerationQuote{}, ErrGenerationChanged
	}
	return quote, nil
}

func (s *CanvasWorkspace) ConfirmTeamWorkflowRun(token, id string, confirmation TeamWorkflowConfirmation, generation *Generation) (TeamWorkflowRun, error) {
	if generation == nil || confirmation.CanvasRevision < 1 || confirmation.ConfigRevision < 0 || confirmation.RateRevision < 0 || confirmation.Points < 0 {
		return TeamWorkflowRun{}, ErrInvalid
	}
	row, member, err := s.teamWorkflowRunRow(token, id, true)
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	if row.MemberID != member.ID {
		return TeamWorkflowRun{}, ErrForbidden
	}
	if isTeamWorkflowChain(row) {
		return s.confirmTeamWorkflowChain(token, row, confirmation, generation)
	}
	if _, retry := workflowRetryParent(row.StepOperationID); (retry || confirmation.StepOperationID != "") && confirmation.StepOperationID != row.StepOperationID {
		return TeamWorkflowRun{}, ErrGenerationChanged
	}
	if row.Status != "waiting_confirmation" {
		return s.GetTeamWorkflowRun(token, id, generation)
	}
	quote, err := s.QuoteTeamWorkflowRun(token, id, generation)
	if err != nil {
		current, currentMember, readErr := s.teamWorkflowRunRow(token, row.ID, true)
		if readErr == nil && currentMember.ID == row.MemberID && current.Status != "waiting_confirmation" {
			return s.GetTeamWorkflowRun(token, id, generation)
		}
		return TeamWorkflowRun{}, err
	}
	if quote.CanvasRevision != confirmation.CanvasRevision || quote.ConfigRevision != confirmation.ConfigRevision || quote.Pricing.RateRevision != confirmation.RateRevision || quote.Pricing.Points != confirmation.Points {
		return TeamWorkflowRun{}, ErrGenerationChanged
	}
	request := GenerationRequest{OperationID: row.StepOperationID, CanvasID: row.CanvasID, NodeID: row.CanvasNodeID, CanvasRevision: row.CanvasRevision, ConfigRevision: confirmation.ConfigRevision, RateRevision: confirmation.RateRevision}
	_, _, err = generation.submit(token, request, func(tx *gorm.DB, charge model.TeamGenerationCharge) error {
		return acceptWorkflowConfirmation(tx, row, confirmation, charge)
	})
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	return s.GetTeamWorkflowRun(token, id, generation)
}

func workflowChargeMatches(row model.TeamCanvasWorkflowRun, charge model.TeamGenerationCharge) bool {
	request := GenerationRequest{OperationID: row.StepOperationID, CanvasID: row.CanvasID, NodeID: row.CanvasNodeID, CanvasRevision: row.CanvasRevision, ConfigRevision: row.ConfigRevision, RateRevision: row.RateRevision}
	hash, err := workflowDigest(request)
	return err == nil && charge.ID != "" && charge.TaskID != "" && charge.TeamID == row.TeamID && charge.MemberID == row.MemberID && charge.OperationID == row.StepOperationID && charge.RequestHash == hash && charge.CanvasID == row.CanvasID && charge.NodeID == row.CanvasNodeID && charge.CanvasRevision == row.CanvasRevision && charge.ConfigRevision == row.ConfigRevision && charge.RateRevision == row.RateRevision && charge.Points == row.ConfirmedPoints && charge.Kind == "image"
}

func (s *CanvasWorkspace) FindTeamWorkflowRun(token, canvasID, instanceID string, generation *Generation) (*TeamWorkflowRun, error) {
	if !workflowIdentifier(canvasID, 80) || !workflowIdentifier(instanceID, 80) {
		return nil, ErrInvalid
	}
	var row model.TeamCanvasWorkflowRun
	err := s.scopedDB(token, false, func(tx *gorm.DB, member model.TeamMember) error {
		return tx.Where("team_id = ? AND canvas_id = ? AND instance_id = ?", member.TeamID, canvasID, instanceID).
			Order("CASE WHEN status IN ('waiting_confirmation','waiting_next','submitting','running') THEN 0 ELSE 1 END").
			Order("created_at DESC").Order("id DESC").First(&row).Error
	})
	if errors.Is(err, gorm.ErrRecordNotFound) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	view, err := s.GetTeamWorkflowRun(token, row.ID, generation)
	if err != nil {
		return nil, err
	}
	return &view, nil
}

func (s *CanvasWorkspace) GetTeamWorkflowRun(token, id string, generation *Generation) (TeamWorkflowRun, error) {
	view, err := s.readTeamWorkflowRun(token, id, generation)
	if err != nil || view.Status != "failed" || view.TaskID == "" {
		return view, err
	}
	err = s.scopedDB(token, false, func(tx *gorm.DB, member model.TeamMember) error {
		if member.ID != view.MemberID || member.Role == RoleViewer {
			return nil
		}
		can, err := workflowRetryAllowed(tx, view.TeamID, view.MemberID, view.CanvasID, view.CanvasNodeID, view.TaskID)
		view.CanRetryStep = can
		return err
	})
	return view, err
}

func (s *CanvasWorkspace) readTeamWorkflowRun(token, id string, generation *Generation) (TeamWorkflowRun, error) {
	row, _, err := s.teamWorkflowRunRow(token, id, false)
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	if isTeamWorkflowChain(row) {
		return s.getTeamWorkflowChain(token, row, generation)
	}
	if row.Status != "submitting" && row.Status != "running" {
		return teamWorkflowRunView(row), nil
	}
	if generation == nil {
		return TeamWorkflowRun{}, ErrGenerationMode
	}
	var charge model.TeamGenerationCharge
	err = s.db.Where("team_id = ? AND operation_id = ?", row.TeamID, row.StepOperationID).First(&charge).Error
	if errors.Is(err, gorm.ErrRecordNotFound) && row.Status == "submitting" {
		view := teamWorkflowRunView(row)
		view.Error = "尚未找到原操作回执，请继续核对，暂勿重新生成"
		return view, nil
	}
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	if !workflowChargeMatches(row, charge) || (row.ChargeID != "" && row.ChargeID != charge.ID) || (row.TaskID != "" && row.TaskID != charge.TaskID) {
		return TeamWorkflowRun{}, ErrGenerationReview
	}
	updated := s.db.Model(&model.TeamCanvasWorkflowRun{}).Where("id = ? AND team_id = ? AND step_operation_id = ? AND status IN ?", row.ID, row.TeamID, row.StepOperationID, []string{"submitting", "running"}).Updates(map[string]any{"status": "running", "charge_id": charge.ID, "task_id": charge.TaskID})
	if updated.Error != nil {
		return TeamWorkflowRun{}, updated.Error
	}
	status, err := generation.Status(token, charge.ID)
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	if !workflowChargeMatches(row, status.Charge) {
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
		if err := s.db.Model(&model.TeamCanvasWorkflowRun{}).Where("id = ? AND team_id = ? AND status = ? AND charge_id = ?", row.ID, row.TeamID, "running", charge.ID).Updates(map[string]any{"status": terminal, "resource_id": resourceID, "error": message}).Error; err != nil {
			return TeamWorkflowRun{}, err
		}
	}
	row, _, err = s.teamWorkflowRunRow(token, id, false)
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	view := teamWorkflowRunView(row)
	if terminal == "" && message != "" {
		view.Error = message
	}
	return view, nil
}

func (s *CanvasWorkspace) teamWorkflowDeliveredResource(row model.TeamCanvasWorkflowRun, charge model.TeamGenerationCharge, generation *Generation) (string, error) {
	if generation.tasks == nil {
		return "", ErrGenerationMode
	}
	task, err := generation.tasks.Get(row.TeamID, charge.TaskID)
	if err != nil {
		return "", err
	}
	if task.ID != charge.TaskID || task.UserID != row.TeamID || task.ProjectID != row.CanvasID || task.RouteRun != charge.RouteRun {
		return "", ErrGenerationReview
	}
	service := s.canvas.WithRepository(repository.New(s.db))
	raw, err := service.UserCanvasProject(row.TeamID, row.CanvasID)
	if err != nil {
		return "", err
	}
	var doc struct {
		Nodes []struct {
			ID       string `json:"id"`
			Type     string `json:"type"`
			Metadata struct {
				TaskID     string `json:"taskId"`
				StorageKey string `json:"storageKey"`
			} `json:"metadata"`
		} `json:"nodes"`
	}
	if err := json.Unmarshal(raw, &doc); err != nil {
		return "", err
	}
	resourceID := ""
	seen := false
	for _, node := range doc.Nodes {
		if node.ID != row.CanvasNodeID {
			continue
		}
		if seen {
			return "", ErrGenerationReview
		}
		seen = true
		if node.Type == "image" && node.Metadata.TaskID == charge.TaskID && strings.HasPrefix(node.Metadata.StorageKey, "resource:") {
			resourceID = strings.TrimPrefix(node.Metadata.StorageKey, "resource:")
		}
	}
	if resourceID == "" {
		return "", nil
	}
	found := false
	for _, output := range task.Outputs {
		if output.OutputIndex == 0 && output.MediaType == "image" && output.ResourceID == resourceID && (output.TargetBinding == nil || output.TargetBinding.NodeID == row.CanvasNodeID) {
			found = true
		}
	}
	if !found {
		return "", nil
	}
	if _, err := cw.ReadyResource(repository.New(s.db), row.TeamID, resourceID, "image"); err != nil {
		return "", nil
	}
	return resourceID, nil
}

func (s *CanvasWorkspace) RecoverTeamWorkflowDelivery(ctx context.Context, token, id string, generation *Generation) (TeamWorkflowRun, error) {
	row, member, err := s.teamWorkflowRunRow(token, id, true)
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	if row.MemberID != member.ID && member.Role != RoleAdmin {
		return TeamWorkflowRun{}, ErrForbidden
	}
	view, err := s.GetTeamWorkflowRun(token, id, generation)
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	if view.Status != "running" || view.TaskID == "" {
		return view, nil
	}
	if _, err := generation.RecoverDelivery(ctx, token, view.TaskID); err != nil {
		return TeamWorkflowRun{}, err
	}
	return s.GetTeamWorkflowRun(token, id, generation)
}

func (s *CanvasWorkspace) CancelTeamWorkflowRun(ctx context.Context, token, id string, generation *Generation) (TeamWorkflowRun, error) {
	row, member, err := s.teamWorkflowRunRow(token, id, true)
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	if isTeamWorkflowChain(row) {
		return s.cancelTeamWorkflowChain(ctx, token, row, member, generation)
	}
	if row.MemberID != member.ID && member.Role != RoleAdmin {
		return TeamWorkflowRun{}, ErrForbidden
	}
	if row.Status == "waiting_confirmation" {
		if err := s.scopedDB(token, true, func(tx *gorm.DB, current model.TeamMember) error {
			if current.TeamID != row.TeamID || (current.ID != row.MemberID && current.Role != RoleAdmin) {
				return ErrForbidden
			}
			return tx.Model(&model.TeamCanvasWorkflowRun{}).Where("id = ? AND team_id = ? AND status = ?", row.ID, current.TeamID, "waiting_confirmation").Update("status", "cancelled").Error
		}); err != nil {
			return TeamWorkflowRun{}, err
		}
	}
	view, err := s.GetTeamWorkflowRun(token, id, generation)
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	if view.Status == "running" && view.TaskID != "" {
		if _, err := generation.Cancel(ctx, token, view.TaskID); err != nil {
			return TeamWorkflowRun{}, err
		}
		return s.GetTeamWorkflowRun(token, id, generation)
	}
	return view, nil
}
