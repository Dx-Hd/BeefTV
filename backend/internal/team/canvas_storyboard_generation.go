package team

import (
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"unicode"

	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"

	"gorm.io/gorm"
)

type storyboardGenerationDomain interface {
	TeamTextModel(string) (generation.Config, int64, error)
	AdmitTeamStoryboard(string, string, generation.Input) (*model.Task, generation.Input, error)
}

type StoryboardGenerationQuote struct {
	CanvasID       string           `json:"canvasId"`
	NodeID         string           `json:"nodeId"`
	CanvasRevision int64            `json:"canvasRevision"`
	ContextHash    string           `json:"contextHash"`
	RowsHash       string           `json:"rowsHash"`
	ConfigRevision int64            `json:"configRevision"`
	Pricing        points.TextQuote `json:"pricing"`
	Confirmation   string           `json:"confirmation"`
}

type StoryboardGenerationRequest struct {
	OperationID     string `json:"operationId"`
	CanvasID        string `json:"canvasId"`
	NodeID          string `json:"nodeId"`
	ModelKey        string `json:"modelKey"`
	CanvasRevision  int64  `json:"canvasRevision"`
	ContextHash     string `json:"contextHash"`
	RowsHash        string `json:"rowsHash"`
	ConfigRevision  int64  `json:"configRevision"`
	RateRevision    int64  `json:"rateRevision"`
	MaxOutputTokens int    `json:"maxOutputTokens"`
	ConfirmedPoints int64  `json:"confirmedPoints"`
	Confirmation    string `json:"confirmation"`
	Confirmed       bool   `json:"confirmed"`
}

type StoryboardGenerationReceipt struct {
	OperationID     string `json:"operationId"`
	CanvasID        string `json:"canvasId"`
	NodeID          string `json:"nodeId"`
	TaskID          string `json:"taskId"`
	Points          int64  `json:"points"`
	Status          string `json:"status"`
	AppliedRevision int64  `json:"appliedRevision"`
}

func (g *Generation) QuoteStoryboard(token, canvasID, nodeID, modelKey string, maxOutputTokens int) (StoryboardGenerationQuote, error) {
	var quote StoryboardGenerationQuote
	err := g.db.Transaction(func(tx *gorm.DB) error {
		member, err := generationMember(tx, token)
		if err != nil {
			return err
		}
		quote, _, err = g.inspectStoryboard(tx, member, canvasID, nodeID, modelKey, maxOutputTokens, false)
		return err
	})
	return quote, err
}

func (g *Generation) inspectStoryboard(tx *gorm.DB, member model.TeamMember, canvasID, nodeID, modelKey string, maxOutputTokens int, lockReferences bool) (StoryboardGenerationQuote, generation.Input, error) {
	canvasID, nodeID, modelKey = strings.TrimSpace(canvasID), strings.TrimSpace(nodeID), strings.TrimSpace(modelKey)
	if canvasID == "" || nodeID == "" || modelKey == "" || len(canvasID) > 80 || len(nodeID) > 80 || len(modelKey) > 240 || maxOutputTokens < 1 {
		return StoryboardGenerationQuote{}, generation.Input{}, ErrInvalid
	}
	domain := g.binder.BindDomain(tx)
	textDomain, ok := domain.(storyboardGenerationDomain)
	if !ok {
		return StoryboardGenerationQuote{}, generation.Input{}, ErrGenerationMode
	}
	raw, err := domain.UserCanvasProject(member.TeamID, canvasID)
	if err != nil {
		return StoryboardGenerationQuote{}, generation.Input{}, err
	}
	var header struct {
		Revision int64 `json:"revision"`
	}
	if json.Unmarshal(raw, &header) != nil || header.Revision < 1 {
		return StoryboardGenerationQuote{}, generation.Input{}, ErrInvalid
	}
	content, err := buildTeamStoryboardContextWithSkills(raw, canvasID, nodeID, modelKey, storyboardReferences(tx, domain, member.TeamID, lockReferences), storyboardSkills(tx, g, member, lockReferences), storyboardNodeReferences(tx, domain, member.TeamID, canvasID, lockReferences))
	if err != nil {
		return StoryboardGenerationQuote{}, generation.Input{}, err
	}
	price, err := points.New(tx).QuoteText(modelKey, maxOutputTokens)
	if errors.Is(err, points.ErrInvalid) {
		return StoryboardGenerationQuote{}, generation.Input{}, ErrGenerationPricing
	}
	if err != nil {
		return StoryboardGenerationQuote{}, generation.Input{}, err
	}
	config, revision, err := textDomain.TeamTextModel(modelKey)
	if err != nil {
		return StoryboardGenerationQuote{}, generation.Input{}, err
	}
	input := generation.Input{Mode: "text", Prompt: content.Prompt, Config: config, Metadata: map[string]any{}}
	fence, err := generation.NewTeamTextSubmission(input, modelKey, maxOutputTokens)
	if err != nil {
		return StoryboardGenerationQuote{}, generation.Input{}, ErrGenerationMode
	}
	quote := StoryboardGenerationQuote{CanvasID: canvasID, NodeID: nodeID, CanvasRevision: header.Revision, ContextHash: content.ContextHash, RowsHash: content.RowsHash, ConfigRevision: revision, Pricing: price}
	quote.Confirmation, err = storyboardDigest([]any{member.TeamID, member.ID, quote.CanvasID, quote.NodeID, quote.CanvasRevision, quote.ContextHash, quote.RowsHash, quote.ConfigRevision, quote.Pricing, fence.InputFingerprint, fence.RequestFingerprint, fence.TargetFingerprint, fence.HeaderFingerprint})
	return quote, input, err
}

func (g *Generation) SubmitStoryboard(token string, request StoryboardGenerationRequest) (StoryboardGenerationReceipt, bool, error) {
	request.OperationID = strings.TrimSpace(request.OperationID)
	if request.OperationID == "" || len(request.OperationID) > 128 || strings.IndexFunc(request.OperationID, unicode.IsControl) >= 0 || !request.Confirmed || request.CanvasRevision < 1 || request.ConfigRevision < 0 || request.RateRevision < 0 || request.MaxOutputTokens < 1 || request.ConfirmedPoints < 0 || len(request.ContextHash) != 64 || len(request.RowsHash) != 64 || len(request.Confirmation) != 64 {
		return StoryboardGenerationReceipt{}, false, ErrInvalid
	}
	requestHash, err := storyboardDigest(request)
	if err != nil {
		return StoryboardGenerationReceipt{}, false, err
	}
	var receipt StoryboardGenerationReceipt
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
		var charge model.TeamGenerationCharge
		err = tx.Where("team_id = ? AND operation_id = ?", member.TeamID, request.OperationID).First(&charge).Error
		if err == nil {
			var run model.TeamCanvasStoryboardRun
			if charge.MemberID != member.ID || charge.Kind != "text" || charge.RequestHash != requestHash || tx.Where("team_id = ? AND member_id = ? AND operation_id = ? AND charge_id = ? AND task_id = ?", member.TeamID, member.ID, request.OperationID, charge.ID, charge.TaskID).First(&run).Error != nil {
				return ErrPointOperationConflict
			}
			receipt, replayed = storyboardReceipt(run, charge), true
			return nil
		}
		if !errors.Is(err, gorm.ErrRecordNotFound) {
			return err
		}
		locked = tx.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ? AND revision = ?", request.CanvasID, member.TeamID, request.CanvasRevision).UpdateColumn("revision", gorm.Expr("revision"))
		if locked.Error != nil {
			return locked.Error
		}
		if locked.RowsAffected != 1 {
			return ErrGenerationChanged
		}
		quoted, input, err := g.inspectStoryboard(tx, member, request.CanvasID, request.NodeID, request.ModelKey, request.MaxOutputTokens, true)
		if err != nil {
			return err
		}
		if quoted.CanvasRevision != request.CanvasRevision || quoted.ContextHash != request.ContextHash || quoted.RowsHash != request.RowsHash || quoted.ConfigRevision != request.ConfigRevision || quoted.Pricing.RateRevision != request.RateRevision || quoted.Pricing.Points != request.ConfirmedPoints || quoted.Confirmation != request.Confirmation {
			return ErrGenerationChanged
		}
		var pending int64
		if err := tx.Table("team_canvas_storyboard_runs AS r").Joins("JOIN dxtv_team_generation_charges AS c ON c.id = r.charge_id").Where("r.team_id = ? AND r.canvas_id = ? AND r.node_id = ? AND c.status = ?", member.TeamID, quoted.CanvasID, quoted.NodeID, "reserved").Count(&pending).Error; err != nil {
			return err
		}
		if pending > 0 {
			return ErrGenerationReview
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
		domain, ok := g.binder.BindDomain(tx).(storyboardGenerationDomain)
		if !ok {
			return ErrGenerationMode
		}
		operationKey := fmt.Sprintf("team-storyboard:%x", sha256.Sum256([]byte(member.TeamID+"\x00"+request.OperationID)))
		input.Metadata["clientOperationId"] = operationKey
		expected, err := generation.NewTeamTextSubmission(input, quoted.Pricing.ModelKey, request.MaxOutputTokens)
		if err != nil {
			return ErrGenerationMode
		}
		task, admitted, err := domain.AdmitTeamStoryboard(member.TeamID, quoted.CanvasID, input)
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
		_, currentRevision, err := domain.TeamTextModel(quoted.Pricing.ModelKey)
		if err != nil || currentRevision != quoted.ConfigRevision {
			return ErrGenerationChanged
		}
		charge = model.TeamGenerationCharge{ID: kernel.NewID(), TeamID: member.TeamID, MemberID: member.ID, OperationID: request.OperationID, RequestHash: requestHash, CanvasID: quoted.CanvasID, NodeID: quoted.NodeID, TaskID: task.ID, RouteRun: task.RouteRun, Status: "reserved", Kind: "text", ModelKey: quoted.Pricing.ModelKey, Points: quoted.Pricing.Points, RateRevision: quoted.Pricing.RateRevision, ConfigRevision: quoted.ConfigRevision, CanvasRevision: quoted.CanvasRevision}
		if err := tx.Create(&charge).Error; err != nil {
			return err
		}
		actual.TaskID, actual.TeamID, actual.ChargeID, actual.RouteRun = task.ID, member.TeamID, charge.ID, task.RouteRun
		actual.ChargeFingerprint = model.TeamGenerationChargeFingerprint(charge)
		if err := tx.Create(&actual).Error; err != nil {
			return err
		}
		run := model.TeamCanvasStoryboardRun{ID: kernel.NewID(), TeamID: member.TeamID, MemberID: member.ID, OperationID: request.OperationID, CanvasID: quoted.CanvasID, NodeID: quoted.NodeID, CanvasRevision: quoted.CanvasRevision, ContextHash: quoted.ContextHash, RowsHash: quoted.RowsHash, ChargeID: charge.ID, TaskID: task.ID}
		if err := tx.Create(&run).Error; err != nil {
			return err
		}
		if err := tx.Create(&model.TeamPointEvent{ID: kernel.NewID(), TeamID: member.TeamID, OperationID: "generation-reserve:" + charge.ID, ChargeID: charge.ID, MemberID: member.ID, ActorID: member.ID, Kind: "reserve", Amount: -charge.Points}).Error; err != nil {
			return err
		}
		receipt = storyboardReceipt(run, charge)
		return nil
	})
	return receipt, replayed, err
}

func storyboardReceipt(run model.TeamCanvasStoryboardRun, charge model.TeamGenerationCharge) StoryboardGenerationReceipt {
	return StoryboardGenerationReceipt{OperationID: run.OperationID, CanvasID: run.CanvasID, NodeID: run.NodeID, TaskID: run.TaskID, Points: charge.Points, Status: charge.Status, AppliedRevision: run.AppliedRevision}
}
