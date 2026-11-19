package team

import (
	"encoding/json"
	"errors"
	"strings"

	"infinite-canvas/backend/internal/artcritique"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type ArtCritiqueReportVerification struct {
	Status            string          `json:"status"`
	CanvasID          string          `json:"canvasId"`
	NodeID            string          `json:"nodeId"`
	CanvasRevision    int64           `json:"canvasRevision"`
	RunID             string          `json:"runId,omitempty"`
	DeliveredRevision int64           `json:"deliveredRevision,omitempty"`
	StateSHA256       string          `json:"stateSha256,omitempty"`
	VerifiedState     json.RawMessage `json:"verifiedState,omitempty"`
}

func (s *CanvasWorkspace) VerifyArtCritiqueCanvasReport(token, canvasID, nodeID string) (ArtCritiqueReportVerification, error) {
	result := ArtCritiqueReportVerification{Status: "missing", CanvasID: canvasID, NodeID: nodeID}
	if s == nil || s.db == nil || s.canvas == nil || s.resources == nil || !workflowIdentifier(canvasID, 80) || !workflowIdentifier(nodeID, 80) {
		return result, ErrInvalid
	}
	err := s.scopedDB(token, false, func(tx *gorm.DB, member model.TeamMember) error {
		if err := checkArtCritiqueSchema(tx); err != nil {
			return err
		}
		document, err := s.canvas.WithRepository(repository.New(tx)).UserCanvasProject(member.TeamID, canvasID)
		if err != nil {
			return err
		}
		var doc struct {
			Revision int64 `json:"revision"`
			Nodes    []struct {
				ID       string `json:"id"`
				Type     string `json:"type"`
				Metadata struct {
					ArtCritique json.RawMessage `json:"artCritique"`
				} `json:"metadata"`
			} `json:"nodes"`
		}
		if json.Unmarshal(document, &doc) != nil || doc.Revision < 1 || doc.Nodes == nil {
			return ErrGenerationReview
		}
		result.CanvasRevision = doc.Revision
		var raw json.RawMessage
		matched := 0
		for _, node := range doc.Nodes {
			if node.ID == nodeID {
				matched++
				if node.Type != "ai-art-critique" {
					return ErrGenerationMode
				}
				raw = node.Metadata.ArtCritique
			}
		}
		if matched != 1 {
			return ErrGenerationChanged
		}
		if len(raw) == 0 || string(raw) == "null" {
			return nil
		}
		result.Status = "unverified"
		var state struct {
			LastRunID    string `json:"lastRunId"`
			SourceNodeID string `json:"sourceNodeId"`
		}
		if json.Unmarshal(raw, &state) != nil || !workflowIdentifier(state.LastRunID, 80) || !workflowIdentifier(state.SourceNodeID, 80) {
			return nil
		}
		var run artcritique.Run
		err = tx.Where("team_id = ? AND client_run_id = ? AND canvas_id = ? AND node_id = ? AND status = ?", member.TeamID, state.LastRunID, canvasID, nodeID, "delivered").First(&run).Error
		if errors.Is(err, gorm.ErrRecordNotFound) {
			return nil
		}
		if err != nil {
			return err
		}
		if run.SourceNodeID != state.SourceNodeID || run.DeliveredRevision != run.CanvasRevision+1 || doc.Revision < run.DeliveredRevision {
			return nil
		}
		input := ArtCritiqueDeliveryRequest{RunID: run.ClientRunID, CanvasID: canvasID, CanvasRevision: run.CanvasRevision, NodeID: nodeID, SourceNodeID: run.SourceNodeID, ResourceID: run.ResourceID, ContentSHA256: run.ContentSHA256, State: raw}
		canonical, err := artCritiqueDeliveryState(input)
		if err != nil || artCritiqueDigest(canonical) != run.DeliverySHA256 {
			return nil
		}
		var stages []artcritique.Stage
		if err := tx.Where("team_id = ? AND run_id = ?", run.TeamID, run.ID).Find(&stages).Error; err != nil {
			return err
		}
		if len(stages) != 5 && len(stages) != 6 && len(stages) != 9 {
			return nil
		}
		seen := map[string]bool{}
		for _, stage := range stages {
			if stage.State != "received" || seen[stage.Name] {
				return nil
			}
			if _, err := artCritiqueReceipt(tx, run, stage); err != nil {
				return nil
			}
			seen[stage.Name] = true
		}
		for _, name := range artCritiqueStageOrder[:len(stages)] {
			if !seen[name] {
				return nil
			}
		}
		var first ArtCritiqueStageRequest
		for _, stage := range stages {
			if stage.Name == artCritiqueStageOrder[0] {
				if json.Unmarshal([]byte(stage.RequestJSON), &first) != nil {
					return nil
				}
				break
			}
		}
		const titlePrefix = "请理解这张图片的场景上下文，不要寻找缺陷。图片名称："
		if !strings.HasPrefix(first.Text, titlePrefix) || len(first.Text) == len(titlePrefix) {
			return nil
		}
		originalDocument, err := json.Marshal(map[string]any{"nodes": []any{map[string]any{"id": run.SourceNodeID, "title": strings.TrimPrefix(first.Text, titlePrefix)}}})
		if err != nil {
			return err
		}
		if verifyArtCritiqueStoredRequests(tx, run, stages, originalDocument, "delivered") != nil || verifyArtCritiqueReport(run, stages, canonical) != nil {
			return nil
		}
		result.Status = "verified"
		result.RunID, result.DeliveredRevision = run.ClientRunID, run.DeliveredRevision
		result.StateSHA256, result.VerifiedState = run.DeliverySHA256, canonical
		resourceID, err := artCritiqueSource(document, nodeID, run.SourceNodeID, doc.Revision)
		if err != nil || resourceID != run.ResourceID {
			result.Status = "stale"
			return nil
		}
		image, _, _, err := s.artCritiqueImage(tx, member.TeamID, resourceID)
		if err != nil {
			if errors.Is(err, ErrGenerationChanged) || errors.Is(err, ErrGenerationMode) {
				result.Status = "stale"
				return nil
			}
			return err
		}
		if artCritiqueDigest(image) != run.ContentSHA256 {
			result.Status = "stale"
		}
		return nil
	})
	return result, err
}
