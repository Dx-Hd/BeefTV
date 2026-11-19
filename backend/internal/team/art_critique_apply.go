package team

import (
	"infinite-canvas/backend/internal/artcritique"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type ArtCritiqueDeliveryReceipt struct {
	RunID    string `json:"runId"`
	CanvasID string `json:"canvasId"`
	NodeID   string `json:"nodeId"`
	Revision int64  `json:"revision"`
	Replayed bool   `json:"replayed"`
}

func artCritiqueRunMatchesDelivery(run artcritique.Run, member model.TeamMember, input ArtCritiqueDeliveryRequest) bool {
	return run.TeamID == member.TeamID && run.MemberID == member.ID && run.ClientRunID == input.RunID && run.CanvasID == input.CanvasID && run.CanvasRevision == input.CanvasRevision && run.NodeID == input.NodeID && run.SourceNodeID == input.SourceNodeID && run.ResourceID == input.ResourceID && run.ContentSHA256 == input.ContentSHA256
}

func (s *CanvasWorkspace) ApplyArtCritiqueRun(token string, input ArtCritiqueDeliveryRequest) (ArtCritiqueDeliveryReceipt, error) {
	var result ArtCritiqueDeliveryReceipt
	if s == nil || s.db == nil || !workflowIdentifier(input.RunID, 80) {
		return result, ErrInvalid
	}
	state, err := artCritiqueDeliveryState(input)
	if err != nil {
		return result, err
	}
	stateHash := artCritiqueDigest(state)
	replayed := false
	err = s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		if err := checkArtCritiqueSchema(tx); err != nil {
			return err
		}
		var run artcritique.Run
		if err := tx.Where("team_id = ? AND client_run_id = ?", member.TeamID, input.RunID).First(&run).Error; err != nil {
			return err
		}
		if !artCritiqueRunMatchesDelivery(run, member, input) {
			return ErrGenerationChanged
		}
		if run.Status == "delivered" {
			if run.DeliverySHA256 != stateHash || run.DeliveredRevision != input.CanvasRevision+1 {
				return ErrGenerationReview
			}
			result = ArtCritiqueDeliveryReceipt{RunID: input.RunID, CanvasID: input.CanvasID, NodeID: input.NodeID, Revision: run.DeliveredRevision, Replayed: true}
			replayed = true
			return nil
		}
		if run.Status != "open" {
			return ErrGenerationReview
		}
		return nil
	})
	if err != nil || replayed {
		return result, err
	}
	applied, err := s.applyArtCritiqueDelivery(token, input, func(tx *gorm.DB, member model.TeamMember, expected ArtCritiqueDeliveryRequest, digest string) error {
		if err := checkArtCritiqueSchema(tx); err != nil {
			return err
		}
		var run artcritique.Run
		if tx.Where("team_id = ? AND client_run_id = ? AND status = ?", member.TeamID, expected.RunID, "open").First(&run).Error != nil || !artCritiqueRunMatchesDelivery(run, member, expected) || digest != stateHash {
			return ErrGenerationReview
		}
		var stages []artcritique.Stage
		if err := tx.Where("run_id = ? AND team_id = ?", run.ID, run.TeamID).Find(&stages).Error; err != nil {
			return err
		}
		if len(stages) != 5 && len(stages) != 6 && len(stages) != 9 {
			return ErrGenerationReview
		}
		seen := make(map[string]bool, len(stages))
		for _, stage := range stages {
			if stage.State != "received" || seen[stage.Name] {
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
		document, err := s.canvas.WithRepository(repository.New(tx)).UserCanvasProject(run.TeamID, run.CanvasID)
		if err != nil {
			return err
		}
		if err := verifyArtCritiqueStoredRequests(tx, run, stages, document, "open"); err != nil {
			return err
		}
		if err := verifyArtCritiqueReport(run, stages, expected.State); err != nil {
			return err
		}
		updated := tx.Model(&artcritique.Run{}).Where("id = ? AND team_id = ? AND member_id = ? AND status = ?", run.ID, run.TeamID, run.MemberID, "open").Updates(map[string]any{"status": "delivered", "delivery_sha256": digest, "delivered_revision": expected.CanvasRevision + 1})
		if updated.Error != nil {
			return updated.Error
		}
		if updated.RowsAffected != 1 {
			return ErrGenerationReview
		}
		return nil
	})
	if err != nil {
		return result, err
	}
	return ArtCritiqueDeliveryReceipt{RunID: input.RunID, CanvasID: input.CanvasID, NodeID: input.NodeID, Revision: applied.Revision}, nil
}
