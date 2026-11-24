package team

import (
	"context"
	"encoding/json"
	"errors"
	"time"

	"infinite-canvas/backend/internal/artcritique"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"

	"gorm.io/gorm"
)

type ArtCritiqueReceipt struct {
	OperationID    string                   `json:"operationId"`
	Stage          string                   `json:"stage"`
	State          string                   `json:"state"`
	Points         int64                    `json:"points"`
	Confirmation   string                   `json:"confirmation"`
	ResourceID     string                   `json:"resourceId"`
	ContentSHA256  string                   `json:"contentSha256"`
	CanvasRevision int64                    `json:"canvasRevision"`
	ConfigRevision int64                    `json:"configRevision"`
	Response       *artCritiqueToolResponse `json:"response,omitempty"`
}

const artCritiqueTaskPending model.TaskStatus = "art_critique_pending"

var artCritiqueStageOrder = []string{"analyze_art_scene", "review_art_composition", "review_art_color", "review_art_lighting", "review_art_structure", "aggregate_art_critique", "ground_art_critique_issues", "verify_art_critique", "generate_art_edit_prompts"}

func artCritiqueCompletePricing(tx *gorm.DB, request ArtCritiqueStageRequest, prepared artCritiquePrepared, revision int64) error {
	rates, err := points.New(tx).LoadArtCritiqueRates()
	if err != nil {
		return err
	}
	if rates.Revision != revision {
		return ErrGenerationChanged
	}
	matched := make(map[string]bool, len(artCritiqueStageOrder))
	for _, rate := range rates.Items {
		if rate.ModelKey == request.ModelKey && rate.MaxOutputTokens >= request.MaxOutputTokens && rate.MaxImageBytes >= prepared.imageBytes && rate.MaxImagePixels >= prepared.imagePixels {
			matched[rate.Stage] = true
		}
	}
	for _, stage := range artCritiqueStageOrder {
		if !matched[stage] {
			return ErrGenerationPricing
		}
	}
	return nil
}

func artCritiqueNextStage(tx *gorm.DB, run artcritique.Run, next string) error {
	var stages []artcritique.Stage
	if err := tx.Where("run_id = ? AND team_id = ?", run.ID, run.TeamID).Find(&stages).Error; err != nil {
		return err
	}
	if len(stages) >= len(artCritiqueStageOrder) || next != artCritiqueStageOrder[len(stages)] {
		return ErrGenerationReview
	}
	seen := make(map[string]bool, len(stages))
	for _, stage := range stages {
		if stage.MemberID != run.MemberID || stage.State != "received" || seen[stage.Name] {
			return ErrGenerationReview
		}
		if _, err := artCritiqueReceipt(tx, run, stage); err != nil {
			return err
		}
		seen[stage.Name] = true
	}
	for _, name := range artCritiqueStageOrder[:len(stages)] {
		if !seen[name] {
			return ErrGenerationReview
		}
	}
	return nil
}

func artCritiqueReceipt(tx *gorm.DB, run artcritique.Run, stage artcritique.Stage) (ArtCritiqueReceipt, error) {
	var charge model.TeamGenerationCharge
	var task model.Task
	if stage.TeamID != run.TeamID || stage.MemberID != run.MemberID || stage.RunID != run.ID || tx.Where("id = ? AND team_id = ? AND member_id = ? AND task_id = ? AND operation_id = ? AND kind = ?", stage.ChargeID, run.TeamID, run.MemberID, stage.TaskID, stage.OperationID, "art-critique").First(&charge).Error != nil || charge.RequestHash != stage.RequestHash || charge.Points != stage.Points || charge.RateRevision != stage.RateRevision || charge.CanvasID != run.CanvasID || charge.CanvasRevision != run.CanvasRevision || charge.ConfigRevision != run.ConfigRevision || charge.ModelKey != run.ModelKey || charge.NodeID != run.NodeID || model.TeamGenerationChargeFingerprint(charge) != stage.ChargeFingerprint || tx.Where("id = ? AND user_id = ? AND project_id = ? AND type = ? AND route_run = ?", stage.TaskID, run.TeamID, run.CanvasID, "team_art_critique", charge.RouteRun).First(&task).Error != nil {
		return ArtCritiqueReceipt{}, ErrGenerationReview
	}
	view := ArtCritiqueReceipt{OperationID: stage.OperationID, Stage: stage.Name, State: stage.State, Points: stage.Points, Confirmation: stage.Confirmation, ResourceID: run.ResourceID, ContentSHA256: run.ContentSHA256, CanvasRevision: run.CanvasRevision, ConfigRevision: run.ConfigRevision}
	switch stage.State {
	case "ready", "sending", "unknown":
		if charge.Status != "reserved" || task.Status != artCritiqueTaskPending || (stage.State == "sending") != (stage.SendToken != "") {
			return ArtCritiqueReceipt{}, ErrGenerationReview
		}
	case "not_sent":
		if charge.Status != "refunded" || task.Status != model.TaskStatusCancelled || stage.SendToken != "" {
			return ArtCritiqueReceipt{}, ErrGenerationReview
		}
	case "received":
		if charge.Status != "settled" || task.Status != model.TaskStatusSucceeded || stage.SendToken != "" || stage.ResponseSHA256 != artCritiqueDigest([]byte(stage.ResponseJSON)) {
			return ArtCritiqueReceipt{}, ErrGenerationReview
		}
		var response artCritiqueToolResponse
		if json.Unmarshal([]byte(stage.ResponseJSON), &response) != nil || response.ToolCalls == nil || !validArtCritiqueToolResponse(response, stage.Name) {
			return ArtCritiqueReceipt{}, ErrGenerationReview
		}
		view.Response = &response
	default:
		return ArtCritiqueReceipt{}, ErrGenerationReview
	}
	return view, nil
}

func (s *CanvasWorkspace) ReserveArtCritiqueStage(token string, g *Generation, request ArtCritiqueStageRequest, confirmed ArtCritiqueStageQuote, explicitlyConfirmed bool) (ArtCritiqueReceipt, bool, error) {
	if s == nil || s.db == nil || s.canvas == nil || s.resources == nil || g == nil || g.binder == nil || !validArtCritiqueRequest(request) || !explicitlyConfirmed || len(confirmed.Confirmation) != 64 {
		return ArtCritiqueReceipt{}, false, ErrInvalid
	}
	encoded, err := json.Marshal(request)
	if err != nil {
		return ArtCritiqueReceipt{}, false, err
	}
	requestHash := artCritiqueDigest(encoded)
	var view ArtCritiqueReceipt
	replayed := false
	err = s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		if err := checkArtCritiqueSchema(tx); err != nil {
			return err
		}
		locked := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", member.TeamID).UpdateColumn("team_id", gorm.Expr("team_id"))
		if locked.Error != nil {
			return locked.Error
		}
		if locked.RowsAffected != 1 {
			return ErrForbidden
		}
		var previous artcritique.Stage
		err := tx.Where("team_id = ? AND operation_id = ?", member.TeamID, request.OperationID).First(&previous).Error
		if err == nil {
			var run artcritique.Run
			if previous.MemberID != member.ID || previous.Name != request.Stage || previous.RequestHash != requestHash || previous.Confirmation != confirmed.Confirmation || tx.Where("id = ? AND team_id = ? AND member_id = ?", previous.RunID, member.TeamID, member.ID).First(&run).Error != nil {
				return ErrPointOperationConflict
			}
			view, err = artCritiqueReceipt(tx, run, previous)
			replayed = err == nil
			return err
		}
		if !errors.Is(err, gorm.ErrRecordNotFound) {
			return err
		}
		locked = tx.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ? AND revision = ?", request.CanvasID, member.TeamID, request.CanvasRevision).UpdateColumn("id", gorm.Expr("id"))
		if locked.Error != nil {
			return locked.Error
		}
		if locked.RowsAffected != 1 {
			return ErrGenerationChanged
		}
		quote, prepared, err := s.prepareArtCritiqueStage(tx, member, g, request)
		if err != nil {
			return err
		}
		if quote.Confirmation != confirmed.Confirmation || quote.OperationID != confirmed.OperationID || quote.CanvasID != confirmed.CanvasID || quote.CanvasRevision != confirmed.CanvasRevision || quote.NodeID != confirmed.NodeID || quote.SourceNodeID != confirmed.SourceNodeID || quote.ResourceID != confirmed.ResourceID || quote.ContentSHA256 != confirmed.ContentSHA256 || quote.ConfigRevision != confirmed.ConfigRevision || quote.Pricing.RateRevision != confirmed.Pricing.RateRevision || quote.Pricing.Points != confirmed.Pricing.Points || quote.Pricing.ModelKey != confirmed.Pricing.ModelKey || quote.Pricing.Stage != confirmed.Pricing.Stage {
			return ErrGenerationChanged
		}
		_, snapshot, err := artCritiqueWireRequest(context.Background(), prepared)
		if err != nil {
			return err
		}
		clientRunID := artCritiqueRunID(request.OperationID, request.Stage)
		var run artcritique.Run
		err = tx.Where("team_id = ? AND client_run_id = ?", member.TeamID, clientRunID).First(&run).Error
		if errors.Is(err, gorm.ErrRecordNotFound) {
			if request.Stage != artCritiqueStageOrder[0] {
				return ErrGenerationReview
			}
			if err := artCritiqueCompletePricing(tx, request, prepared, quote.Pricing.RateRevision); err != nil {
				return err
			}
			var active int64
			if err := tx.Model(&artcritique.Run{}).Where("team_id = ? AND canvas_id = ? AND node_id = ? AND status IN ?", member.TeamID, request.CanvasID, request.NodeID, []string{"open", "review"}).Count(&active).Error; err != nil {
				return err
			}
			if active != 0 {
				return ErrGenerationReview
			}
			run = artcritique.Run{ID: kernel.NewID(), TeamID: member.TeamID, MemberID: member.ID, ClientRunID: clientRunID, CanvasID: request.CanvasID, CanvasRevision: request.CanvasRevision, NodeID: request.NodeID, SourceNodeID: request.SourceNodeID, ResourceID: quote.ResourceID, ContentSHA256: quote.ContentSHA256, ModelKey: request.ModelKey, ConfigRevision: quote.ConfigRevision, Status: "open"}
			if err := tx.Create(&run).Error; err != nil {
				return err
			}
		} else if err != nil {
			return err
		} else if run.MemberID != member.ID || run.Status != "open" || run.CanvasID != request.CanvasID || run.CanvasRevision != request.CanvasRevision || run.NodeID != request.NodeID || run.SourceNodeID != request.SourceNodeID || run.ResourceID != quote.ResourceID || run.ContentSHA256 != quote.ContentSHA256 || run.ModelKey != request.ModelKey || run.ConfigRevision != quote.ConfigRevision {
			return ErrGenerationChanged
		}
		if err := artCritiqueNextStage(tx, run, request.Stage); err != nil {
			return err
		}
		if err := checkMemberPointLimit(tx, member.TeamID, member.ID, quote.Pricing.Points); err != nil {
			return err
		}
		updated := tx.Model(&model.TeamPointAccount{}).Where("team_id = ? AND balance >= ?", member.TeamID, quote.Pricing.Points).Update("balance", gorm.Expr("balance - ?", quote.Pricing.Points))
		if updated.Error != nil {
			return updated.Error
		}
		if updated.RowsAffected != 1 {
			return ErrGenerationFunds
		}
		now := time.Now().UTC()
		task := model.Task{ID: kernel.NewID(), UserID: member.TeamID, ProjectID: request.CanvasID, Type: "team_art_critique", Status: artCritiqueTaskPending, Stage: "审美批改阶段", Model: request.ModelKey, RouteRun: 1, StartedAt: &now, InputJSON: "{}"}
		charge := model.TeamGenerationCharge{ID: kernel.NewID(), TeamID: member.TeamID, MemberID: member.ID, OperationID: request.OperationID, RequestHash: requestHash, CanvasID: request.CanvasID, NodeID: request.NodeID, TaskID: task.ID, RouteRun: task.RouteRun, Status: "reserved", Kind: "art-critique", ModelKey: request.ModelKey, Points: quote.Pricing.Points, APICostMicros: quote.Pricing.APICostMicros, RateRevision: quote.Pricing.RateRevision, ConfigRevision: quote.ConfigRevision, CanvasRevision: request.CanvasRevision}
		stage := artcritique.Stage{ID: kernel.NewID(), TeamID: member.TeamID, MemberID: member.ID, RunID: run.ID, Name: request.Stage, OperationID: request.OperationID, RequestJSON: string(encoded), RequestHash: requestHash, RequestSHA256: snapshot.RequestSHA256, TargetSHA256: snapshot.TargetSHA256, HeadersSHA256: snapshot.HeadersSHA256, Confirmation: quote.Confirmation, RateRevision: quote.Pricing.RateRevision, Points: quote.Pricing.Points, ChargeID: charge.ID, ChargeFingerprint: model.TeamGenerationChargeFingerprint(charge), TaskID: task.ID, State: "ready"}
		for _, value := range []any{&task, &charge, &stage, &model.TeamPointEvent{ID: kernel.NewID(), TeamID: member.TeamID, OperationID: "generation-reserve:" + charge.ID, ChargeID: charge.ID, MemberID: member.ID, ActorID: member.ID, Kind: "reserve", Amount: -charge.Points}} {
			if err := tx.Create(value).Error; err != nil {
				return err
			}
		}
		view, err = artCritiqueReceipt(tx, run, stage)
		return err
	})
	return view, replayed, err
}
