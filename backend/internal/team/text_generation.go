package team

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"time"
	"unicode"

	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"

	"gorm.io/gorm"
)

// Keep text-only adapters separate from the media generation domain.
func (g *Generation) WithTextBinder(binder operations.DomainBinder) *Generation {
	if binder == nil {
		binder = g.binder
	}
	return NewGeneration(g.db, binder, g.tasks)
}

type textGenerationDomain interface {
	TeamTextModel(string) (generation.Config, int64, error)
	AdmitTeamText(string, string, string, string, generation.Input, int64) (*model.Task, generation.Input, error)
}

type TextGenerationQuote struct {
	CanvasID             string           `json:"canvasId"`
	NodeID               string           `json:"nodeId"`
	CanvasRevision       int64            `json:"canvasRevision"`
	ConfigRevision       int64            `json:"configRevision"`
	Pricing              points.TextQuote `json:"pricing"`
	ReferenceFingerprint string           `json:"referenceFingerprint,omitempty"`
	EffectivePrompt      string           `json:"effectivePrompt,omitempty"`
}

type TextGenerationRequest struct {
	OperationID          string `json:"operationId"`
	CanvasID             string `json:"canvasId"`
	NodeID               string `json:"nodeId"`
	CanvasRevision       int64  `json:"canvasRevision"`
	ConfigRevision       int64  `json:"configRevision"`
	RateRevision         int64  `json:"rateRevision"`
	MaxOutputTokens      int    `json:"maxOutputTokens"`
	ReferenceFingerprint string `json:"referenceFingerprint,omitempty"`
}

type TextModelView struct {
	ModelKey        string `json:"modelKey"`
	DisplayName     string `json:"displayName"`
	Capability      string `json:"capability"`
	Protocol        string `json:"protocol"`
	PointsPerCall   int64  `json:"pointsPerCall"`
	MaxOutputTokens int    `json:"maxOutputTokens"`
	ConfigRevision  int64  `json:"configRevision"`
	RateRevision    int64  `json:"rateRevision"`
}

func (g *Generation) TextModels(token string) ([]TextModelView, error) {
	models := []TextModelView{}
	err := g.db.Transaction(func(tx *gorm.DB) error {
		member, err := authenticate(tx, token)
		if err != nil {
			return err
		}
		if _, err := authorize(tx, member.TeamID, Principal{MemberID: member.ID}, RoleAdmin, RoleEditor, RoleViewer); err != nil {
			return err
		}
		domain, ok := g.binder.BindDomain(tx).(textGenerationDomain)
		if !ok {
			return ErrGenerationMode
		}
		rates, err := points.New(tx).LoadTextRates()
		if err != nil {
			return err
		}
		for _, rate := range rates.Items {
			config, revision, err := domain.TeamTextModel(rate.ModelKey)
			if err != nil {
				continue
			}
			input := generation.Input{Mode: "text", Prompt: "x", Config: config}
			if _, err := generation.NewTeamTextSubmission(input, rate.ModelKey, rate.MaxOutputTokens); err != nil {
				continue
			}
			_, displayName := modelcatalog.SplitModelKey(rate.ModelKey)
			models = append(models, TextModelView{ModelKey: rate.ModelKey, DisplayName: displayName, Capability: "text", Protocol: string(model.ChannelInterfaceChatCompletion), PointsPerCall: rate.PointsPerCall, MaxOutputTokens: rate.MaxOutputTokens, ConfigRevision: revision, RateRevision: rates.Revision})
		}
		return nil
	})
	return models, err
}

func (g *Generation) QuoteText(token, canvasID, nodeID string, maxOutputTokens int) (TextGenerationQuote, error) {
	var quote TextGenerationQuote
	err := g.db.Transaction(func(tx *gorm.DB) error {
		member, err := generationMember(tx, token)
		if err != nil {
			return err
		}
		quote, _, err = g.inspectText(tx, member, canvasID, nodeID, maxOutputTokens)
		return err
	})
	return quote, err
}

func (g *Generation) inspectText(tx *gorm.DB, member model.TeamMember, canvasID, nodeID string, maxOutputTokens int) (TextGenerationQuote, generation.Input, error) {
	canvasID, nodeID = strings.TrimSpace(canvasID), strings.TrimSpace(nodeID)
	if canvasID == "" || nodeID == "" || len(canvasID) > 80 || len(nodeID) > 80 || maxOutputTokens < 1 {
		return TextGenerationQuote{}, generation.Input{}, ErrInvalid
	}
	domain := g.binder.BindDomain(tx)
	textDomain, ok := domain.(textGenerationDomain)
	if !ok {
		return TextGenerationQuote{}, generation.Input{}, ErrGenerationMode
	}
	raw, err := domain.UserCanvasProject(member.TeamID, canvasID)
	if err != nil {
		return TextGenerationQuote{}, generation.Input{}, err
	}
	var doc textGenerationDocument
	if json.Unmarshal(raw, &doc) != nil || doc.Revision < 1 {
		return TextGenerationQuote{}, generation.Input{}, ErrInvalid
	}
	var metadata map[string]any
	found := false
	for _, node := range doc.Nodes {
		if node.ID == nodeID {
			if node.Type != "text" || found || storyboardString(node.Metadata["workflowKind"]) == "character" {
				return TextGenerationQuote{}, generation.Input{}, ErrGenerationMode
			}
			found = true
			metadata = node.Metadata
		}
	}
	if metadata == nil {
		return TextGenerationQuote{}, generation.Input{}, ErrGenerationMode
	}
	for _, key := range []string{"taskId", "taskClientOperationId", "storageKey", "content"} {
		if value, _ := metadata[key].(string); strings.TrimSpace(value) != "" {
			return TextGenerationQuote{}, generation.Input{}, ErrGenerationMode
		}
	}
	if metadata["status"] == "loading" || metadata["taskStatus"] == "queued" || metadata["taskStatus"] == "running" || metadata["generationSubmissionState"] == "submitting" || metadata["generationSubmissionState"] == "unknown" {
		return TextGenerationQuote{}, generation.Input{}, ErrGenerationMode
	}
	for _, key := range []string{"providerOptions", "textOptions", "systemPrompt", "skillSnapshot", "agentRequests", "referenceImages", "referenceVideos", "referenceAudios", "promptTemplateOperation", "promptTemplateVariables", "stylePresetId", "styleProfileJson", "styleExecutionPlan"} {
		if metadata[key] != nil {
			return TextGenerationQuote{}, generation.Input{}, ErrGenerationMode
		}
	}
	for _, key := range []string{"skillIds", "skillVersions", "skillFiles", "references"} {
		if value, ok := metadata[key]; ok && value != nil {
			if values, isArray := value.([]any); !isArray || len(values) != 0 {
				return TextGenerationQuote{}, generation.Input{}, ErrGenerationMode
			}
		}
	}
	if value, exists := metadata["textCount"]; exists && value != nil && fmt.Sprint(value) != "1" {
		return TextGenerationQuote{}, generation.Input{}, ErrGenerationMode
	}
	modelKey, _ := metadata["model"].(string)
	modelKey = strings.TrimSpace(modelKey)
	prompt, referenceFingerprint, err := resolveTextGenerationReferences(tx, domain, member, doc, canvasID, nodeID, teamTextSourcePrompt(metadata))
	if err != nil {
		return TextGenerationQuote{}, generation.Input{}, err
	}
	price, err := points.New(tx).QuoteText(modelKey, maxOutputTokens)
	if errors.Is(err, points.ErrInvalid) {
		return TextGenerationQuote{}, generation.Input{}, ErrGenerationPricing
	}
	if err != nil {
		return TextGenerationQuote{}, generation.Input{}, err
	}
	config, revision, err := textDomain.TeamTextModel(modelKey)
	if err != nil {
		return TextGenerationQuote{}, generation.Input{}, err
	}
	input := generation.Input{Mode: "text", Prompt: prompt, Config: config, Metadata: map[string]any{"nodeId": nodeID, "sourceNodeId": nodeID, "outputNodeIds": []string{nodeID}, "source": "canvas"}}
	if _, err := generation.NewTeamTextSubmission(input, modelKey, maxOutputTokens); err != nil {
		return TextGenerationQuote{}, generation.Input{}, ErrGenerationMode
	}
	quote := TextGenerationQuote{CanvasID: canvasID, NodeID: nodeID, CanvasRevision: doc.Revision, ConfigRevision: revision, Pricing: price, ReferenceFingerprint: referenceFingerprint}
	if referenceFingerprint != "" {
		quote.EffectivePrompt = prompt
	}
	return quote, input, nil
}

func (g *Generation) SubmitText(token string, request TextGenerationRequest) (model.TeamGenerationCharge, bool, error) {
	request.OperationID = strings.TrimSpace(request.OperationID)
	if request.OperationID == "" || len(request.OperationID) > 128 || strings.IndexFunc(request.OperationID, unicode.IsControl) >= 0 || request.CanvasRevision < 1 || request.ConfigRevision < 0 || request.RateRevision < 0 || request.MaxOutputTokens < 1 {
		return model.TeamGenerationCharge{}, false, ErrInvalid
	}
	encoded, err := json.Marshal(request)
	if err != nil {
		return model.TeamGenerationCharge{}, false, err
	}
	digest := sha256.Sum256(encoded)
	requestHash := hex.EncodeToString(digest[:])
	var charge model.TeamGenerationCharge
	replayed := false
	err = g.db.Transaction(func(tx *gorm.DB) error {
		member, err := generationMember(tx, token)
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
		err = tx.Where("team_id = ? AND operation_id = ?", member.TeamID, request.OperationID).First(&charge).Error
		if err == nil {
			if charge.MemberID != member.ID || charge.Kind != "text" || charge.RequestHash != requestHash {
				return ErrPointOperationConflict
			}
			replayed = true
			return nil
		}
		if !errors.Is(err, gorm.ErrRecordNotFound) {
			return err
		}
		quoted, input, err := g.inspectText(tx, member, request.CanvasID, request.NodeID, request.MaxOutputTokens)
		if err != nil {
			return err
		}
		if quoted.CanvasRevision != request.CanvasRevision || quoted.ConfigRevision != request.ConfigRevision || quoted.Pricing.RateRevision != request.RateRevision || quoted.ReferenceFingerprint != request.ReferenceFingerprint {
			return ErrGenerationChanged
		}
		if err := checkMemberPointLimit(tx, member.TeamID, member.ID, quoted.Pricing.Points); err != nil {
			return err
		}
		updated := tx.Model(&model.TeamPointAccount{}).Where("team_id = ? AND balance >= ?", member.TeamID, quoted.Pricing.Points).Update("balance", gorm.Expr("balance - ?", quoted.Pricing.Points))
		if updated.Error != nil {
			return updated.Error
		}
		if updated.RowsAffected != 1 {
			return ErrGenerationFunds
		}
		domain := g.binder.BindDomain(tx)
		admitter, ok := domain.(textGenerationDomain)
		if !ok {
			return ErrGenerationMode
		}
		operationKey := fmt.Sprintf("team-text:%x", sha256.Sum256([]byte(member.TeamID+"\x00"+request.OperationID)))
		input.Metadata["clientOperationId"] = operationKey
		expected, err := generation.NewTeamTextSubmission(input, quoted.Pricing.ModelKey, request.MaxOutputTokens)
		if err != nil {
			return ErrGenerationMode
		}
		task, admitted, err := admitter.AdmitTeamText(member.TeamID, quoted.CanvasID, quoted.NodeID, operationKey, input, quoted.CanvasRevision)
		if err != nil {
			return err
		}
		if task == nil || task.UserID != member.TeamID || task.ProjectID != quoted.CanvasID || task.Type != "canvas_text" {
			return ErrGenerationChanged
		}
		actual, err := generation.NewTeamTextSubmission(admitted, quoted.Pricing.ModelKey, request.MaxOutputTokens)
		if err != nil || expected.InputFingerprint != actual.InputFingerprint || expected.RequestFingerprint != actual.RequestFingerprint || expected.TargetFingerprint != actual.TargetFingerprint || expected.HeaderFingerprint != actual.HeaderFingerprint {
			return ErrGenerationChanged
		}
		_, configRevision, err := admitter.TeamTextModel(quoted.Pricing.ModelKey)
		if err != nil || configRevision != quoted.ConfigRevision {
			return ErrGenerationChanged
		}
		charge = model.TeamGenerationCharge{ID: kernel.NewID(), TeamID: member.TeamID, MemberID: member.ID, OperationID: request.OperationID, RequestHash: requestHash, CanvasID: quoted.CanvasID, NodeID: quoted.NodeID, TaskID: task.ID, RouteRun: task.RouteRun, Status: "reserved", Kind: "text", ModelKey: quoted.Pricing.ModelKey, Points: quoted.Pricing.Points, RateRevision: quoted.Pricing.RateRevision, ConfigRevision: quoted.ConfigRevision, CanvasRevision: quoted.CanvasRevision, MediaReferenceSnapshot: quoted.ReferenceFingerprint}
		if err := tx.Create(&charge).Error; err != nil {
			return err
		}
		actual.TaskID, actual.TeamID, actual.ChargeID, actual.RouteRun = task.ID, member.TeamID, charge.ID, task.RouteRun
		actual.ChargeFingerprint = model.TeamGenerationChargeFingerprint(charge)
		if err := tx.Create(&actual).Error; err != nil {
			return err
		}
		return tx.Create(&model.TeamPointEvent{ID: kernel.NewID(), TeamID: member.TeamID, OperationID: "generation-reserve:" + charge.ID, ChargeID: charge.ID, MemberID: member.ID, ActorID: member.ID, Kind: "reserve", Amount: -charge.Points}).Error
	})
	return charge, replayed, err
}

func (g *Generation) TextByOperation(token, operationID string) (model.TeamGenerationCharge, error) {
	var result model.TeamGenerationCharge
	err := g.db.Transaction(func(tx *gorm.DB) error {
		member, err := generationMember(tx, token)
		if err != nil {
			return err
		}
		if err := tx.Where("team_id = ? AND operation_id = ? AND kind = ?", member.TeamID, strings.TrimSpace(operationID), "text").First(&result).Error; err != nil {
			return err
		}
		if member.Role != RoleAdmin && member.ID != result.MemberID {
			return ErrForbidden
		}
		return nil
	})
	return result, err
}

func (g *Generation) TextStatus(token, taskID string) (GenerationStatus, error) {
	status, err := g.StatusByTask(token, taskID)
	if err != nil {
		return GenerationStatus{}, err
	}
	charge := status.Charge
	if charge.Kind != "text" {
		return GenerationStatus{}, ErrGenerationMode
	}
	var submission model.TeamTextSubmission
	if err := g.db.Where("task_id = ? AND team_id = ? AND charge_id = ? AND route_run = ?", taskID, charge.TeamID, charge.ID, charge.RouteRun).First(&submission).Error; err != nil || submission.ChargeFingerprint != model.TeamGenerationChargeFingerprint(charge) {
		status.Outcome = &model.TaskOutcome{Phase: "retrievable", Regenerate: "blocked", Reason: "evidence_unavailable"}
		return status, nil
	}
	if status.Task != model.TaskStatusQueued && status.Task != model.TaskStatusRunning && (status.Charge.Status == "reserved" || submission.State == model.TeamTextSending || submission.State == model.TeamTextUnknown || (submission.State == model.TeamTextReceived && status.Task != model.TaskStatusSucceeded)) {
		status.Outcome = &model.TaskOutcome{Phase: "retrievable", Regenerate: "blocked", Reason: "text_result_pending"}
	}
	return status, nil
}

func (g *Generation) RecoverTextResult(token, taskID string) (model.TeamGenerationCharge, string, error) {
	var charge model.TeamGenerationCharge
	var text string
	err := g.db.Transaction(func(tx *gorm.DB) error {
		member, err := generationMember(tx, token)
		if err != nil {
			return err
		}
		locked := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", member.TeamID).UpdateColumn("team_id", gorm.Expr("team_id"))
		if locked.Error != nil || locked.RowsAffected != 1 {
			return ErrForbidden
		}
		if err := tx.Where("team_id = ? AND task_id = ? AND kind = ?", member.TeamID, taskID, "text").First(&charge).Error; err != nil {
			return err
		}
		if member.Role != RoleAdmin && member.ID != charge.MemberID {
			return ErrForbidden
		}
		var storyboard model.TeamCanvasStoryboardRun
		if err := tx.Where("task_id = ?", taskID).First(&storyboard).Error; err == nil {
			if storyboard.TeamID != member.TeamID || storyboard.MemberID != member.ID {
				return ErrForbidden
			}
			if storyboard.ChargeID != charge.ID || storyboard.CanvasID != charge.CanvasID || storyboard.NodeID != charge.NodeID || storyboard.MemberID != charge.MemberID {
				return ErrGenerationReview
			}
		} else if !errors.Is(err, gorm.ErrRecordNotFound) {
			return err
		}
		if charge.Status != "reserved" && charge.Status != "settled" {
			return ErrGenerationReview
		}
		var saved model.TeamTextSubmission
		if err := tx.Where("task_id = ? AND team_id = ? AND charge_id = ? AND route_run = ? AND state = ?", taskID, member.TeamID, charge.ID, charge.RouteRun, model.TeamTextReceived).First(&saved).Error; err != nil || saved.ChargeFingerprint != model.TeamGenerationChargeFingerprint(charge) {
			return ErrGenerationReview
		}
		var result struct {
			Mode string `json:"mode"`
			Text string `json:"text"`
		}
		if json.Unmarshal([]byte(saved.ResultJSON), &result) != nil || result.Mode != "text" || strings.TrimSpace(result.Text) == "" {
			return ErrGenerationReview
		}
		var task model.Task
		if err := tx.Where("id = ? AND user_id = ? AND project_id = ? AND route_run = ?", taskID, member.TeamID, charge.CanvasID, charge.RouteRun).First(&task).Error; err != nil {
			return err
		}
		if task.Status == model.TaskStatusQueued || task.Status == model.TaskStatusRunning {
			return ErrGenerationReview
		}
		if task.Status != model.TaskStatusSucceeded {
			if task.Status != model.TaskStatusFailed && task.Status != model.TaskStatusCancelled {
				return ErrGenerationReview
			}
			updated := tx.Model(&model.Task{}).Where("id = ? AND user_id = ? AND route_run = ? AND status = ?", taskID, member.TeamID, charge.RouteRun, task.Status).Updates(map[string]any{"status": model.TaskStatusSucceeded, "stage": "生成完成", "progress": 100, "result_json": saved.ResultJSON, "error": "", "completed_at": time.Now().UTC()})
			if updated.Error != nil || updated.RowsAffected != 1 {
				return ErrGenerationReview
			}
		} else {
			var persisted struct {
				Mode string `json:"mode"`
				Text string `json:"text"`
			}
			if json.Unmarshal([]byte(task.ResultJSON), &persisted) != nil || persisted.Mode != result.Mode || persisted.Text != result.Text {
				return ErrGenerationReview
			}
		}
		if charge.Status == "reserved" {
			if err := finalizeCharge(tx, charge, "settled", "generation-settled:"+charge.ID, charge.MemberID, ""); err != nil {
				return err
			}
			charge.Status = "settled"
		}
		text = result.Text
		return nil
	})
	return charge, text, err
}
