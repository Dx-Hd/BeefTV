package team

import (
	"encoding/json"
	"errors"

	"infinite-canvas/backend/internal/artcritique"
	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

type ArtCritiqueActiveRun struct {
	State          string                   `json:"state"`
	RunID          string                   `json:"runId,omitempty"`
	CanvasID       string                   `json:"canvasId,omitempty"`
	CanvasRevision int64                    `json:"canvasRevision,omitempty"`
	NodeID         string                   `json:"nodeId,omitempty"`
	SourceNodeID   string                   `json:"sourceNodeId,omitempty"`
	ResourceID     string                   `json:"resourceId,omitempty"`
	ContentSHA256  string                   `json:"contentSha256,omitempty"`
	ModelKey       string                   `json:"modelKey,omitempty"`
	ConfigRevision int64                    `json:"configRevision"`
	Request        *ArtCritiqueStageRequest `json:"request,omitempty"`
	Receipt        *ArtCritiqueReceipt      `json:"receipt,omitempty"`
}

func (s *CanvasWorkspace) ActiveArtCritiqueRun(token, canvasID, nodeID string) (ArtCritiqueActiveRun, error) {
	view := ArtCritiqueActiveRun{State: "missing"}
	if s == nil || s.db == nil || !workflowIdentifier(canvasID, 80) || !workflowIdentifier(nodeID, 80) {
		return ArtCritiqueActiveRun{}, ErrInvalid
	}
	err := s.scopedDB(token, false, func(tx *gorm.DB, member model.TeamMember) error {
		if err := checkArtCritiqueSchema(tx); err != nil {
			return err
		}
		var runs []artcritique.Run
		if err := tx.Where("team_id = ? AND canvas_id = ? AND node_id = ? AND status IN ?", member.TeamID, canvasID, nodeID, []string{"open", "review"}).Limit(2).Find(&runs).Error; err != nil {
			return err
		}
		if len(runs) == 0 {
			return nil
		}
		if len(runs) != 1 || runs[0].MemberID != member.ID {
			return ErrGenerationReview
		}
		run := runs[0]
		var stages []artcritique.Stage
		if err := tx.Where("team_id = ? AND run_id = ?", run.TeamID, run.ID).Find(&stages).Error; err != nil {
			return err
		}
		if len(stages) < 1 || len(stages) > len(artCritiqueStageOrder) {
			return ErrGenerationReview
		}
		byName := make(map[string]artcritique.Stage, len(stages))
		for _, stage := range stages {
			if _, exists := byName[stage.Name]; exists {
				return ErrGenerationReview
			}
			if _, err := artCritiqueReceipt(tx, run, stage); err != nil {
				return err
			}
			byName[stage.Name] = stage
		}
		for _, name := range artCritiqueStageOrder[:len(stages)] {
			if _, exists := byName[name]; !exists {
				return ErrGenerationReview
			}
		}
		stage := byName[artCritiqueStageOrder[len(stages)-1]]
		var request ArtCritiqueStageRequest
		if json.Unmarshal([]byte(stage.RequestJSON), &request) != nil || !validArtCritiqueRequest(request) {
			return ErrGenerationReview
		}
		storedRun, storedStage, err := artCritiqueStoredStage(tx, member, request)
		if err != nil || storedRun.ID != run.ID || storedStage.ID != stage.ID {
			return ErrGenerationReview
		}
		receipt, err := artCritiqueReceipt(tx, run, stage)
		if err != nil {
			return err
		}
		view = ArtCritiqueActiveRun{State: run.Status, RunID: run.ClientRunID, CanvasID: run.CanvasID, CanvasRevision: run.CanvasRevision, NodeID: run.NodeID, SourceNodeID: run.SourceNodeID, ResourceID: run.ResourceID, ContentSHA256: run.ContentSHA256, ModelKey: run.ModelKey, ConfigRevision: run.ConfigRevision, Request: &request, Receipt: &receipt}
		return nil
	})
	if errors.Is(err, gorm.ErrRecordNotFound) {
		return ArtCritiqueActiveRun{}, ErrGenerationReview
	}
	return view, err
}
