package team

import (
	"encoding/json"
	"errors"
	"strings"

	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type ArtCritiqueDeliveryRequest struct {
	RunID          string          `json:"runId"`
	CanvasID       string          `json:"canvasId"`
	CanvasRevision int64           `json:"canvasRevision"`
	NodeID         string          `json:"nodeId"`
	SourceNodeID   string          `json:"sourceNodeId"`
	ResourceID     string          `json:"resourceId"`
	ContentSHA256  string          `json:"contentSha256"`
	State          json.RawMessage `json:"state"`
}

type artCritiqueDeliveryGuard func(*gorm.DB, model.TeamMember, ArtCritiqueDeliveryRequest, string) error

func artCritiqueDeliveryState(input ArtCritiqueDeliveryRequest) ([]byte, error) {
	var fields map[string]json.RawMessage
	if len(input.State) == 0 || len(input.State) > 1<<20 || json.Unmarshal(input.State, &fields) != nil || fields == nil {
		return nil, ErrInvalid
	}
	var state struct {
		SchemaVersion     int    `json:"schemaVersion"`
		Status            string `json:"status"`
		SourceNodeID      string `json:"sourceNodeId"`
		SourceFingerprint string `json:"sourceFingerprint"`
		LastRunID         string `json:"lastRunId"`
		Report            struct {
			SchemaVersion     int               `json:"schemaVersion"`
			SourceFingerprint string            `json:"sourceFingerprint"`
			Summary           string            `json:"summary"`
			Strengths         []string          `json:"strengths"`
			Issues            []json.RawMessage `json:"issues"`
		} `json:"report"`
	}
	if json.Unmarshal(input.State, &state) != nil || state.SchemaVersion != 1 || state.Status != "completed" || state.SourceNodeID != input.SourceNodeID || state.LastRunID != input.RunID || state.SourceFingerprint == "" || state.Report.SchemaVersion != 1 || state.Report.SourceFingerprint != state.SourceFingerprint || strings.TrimSpace(state.Report.Summary) == "" || state.Report.Strengths == nil || state.Report.Issues == nil {
		return nil, ErrInvalid
	}
	value, err := artCritiqueValue(input.State)
	if err != nil {
		return nil, err
	}
	return json.Marshal(value)
}

// The guard must verify persisted, settled stage receipts and bind this exact state digest to the run.
func (s *CanvasWorkspace) applyArtCritiqueDelivery(token string, input ArtCritiqueDeliveryRequest, guard artCritiqueDeliveryGuard) (canvas.UserDataSummary, error) {
	var result canvas.UserDataSummary
	if s == nil || s.db == nil || s.canvas == nil || s.resources == nil || guard == nil || !workflowIdentifier(input.RunID, 80) || !workflowIdentifier(input.CanvasID, 80) || !workflowIdentifier(input.NodeID, 80) || !workflowIdentifier(input.SourceNodeID, 80) || !workflowIdentifier(input.ResourceID, 36) || input.CanvasRevision < 1 || len(input.ContentSHA256) != 64 {
		return result, ErrInvalid
	}
	state, err := artCritiqueDeliveryState(input)
	if err != nil {
		return result, err
	}
	err = s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		locked := tx.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ? AND revision = ?", input.CanvasID, member.TeamID, input.CanvasRevision).UpdateColumn("id", gorm.Expr("id"))
		if locked.Error != nil {
			return locked.Error
		}
		if locked.RowsAffected != 1 {
			return ErrGenerationChanged
		}
		service := s.canvas.WithRepository(repository.New(tx))
		document, err := service.UserCanvasProject(member.TeamID, input.CanvasID)
		if err != nil {
			return err
		}
		resourceID, err := artCritiqueSource(document, input.NodeID, input.SourceNodeID, input.CanvasRevision)
		if err != nil || resourceID != input.ResourceID {
			return ErrGenerationChanged
		}
		locked = tx.Model(&model.Resource{}).Where("id = ? AND user_id = ? AND kind = ? AND status = ? AND provider = ?", resourceID, member.TeamID, "image", model.ResourceStatusReady, "local").UpdateColumn("id", gorm.Expr("id"))
		if locked.Error != nil {
			return locked.Error
		}
		if locked.RowsAffected != 1 {
			return ErrGenerationChanged
		}
		imageBytes, _, _, err := s.artCritiqueImage(tx, member.TeamID, resourceID)
		if err != nil || artCritiqueDigest(imageBytes) != input.ContentSHA256 {
			return ErrGenerationChanged
		}
		if err := guard(tx, member, input, artCritiqueDigest(state)); err != nil {
			return err
		}
		var doc struct {
			Nodes []json.RawMessage `json:"nodes"`
		}
		if json.Unmarshal(document, &doc) != nil || doc.Nodes == nil {
			return ErrGenerationChanged
		}
		matched := false
		for index, raw := range doc.Nodes {
			var node map[string]json.RawMessage
			var id string
			if json.Unmarshal(raw, &node) != nil || json.Unmarshal(node["id"], &id) != nil {
				return ErrGenerationChanged
			}
			if id != input.NodeID {
				continue
			}
			if matched {
				return ErrGenerationChanged
			}
			matched = true
			var metadata map[string]json.RawMessage
			if len(node["metadata"]) == 0 || string(node["metadata"]) == "null" {
				metadata = make(map[string]json.RawMessage)
			} else if json.Unmarshal(node["metadata"], &metadata) != nil || metadata == nil {
				return ErrGenerationChanged
			}
			metadata["artCritique"] = state
			node["metadata"], err = json.Marshal(metadata)
			if err != nil {
				return err
			}
			doc.Nodes[index], err = json.Marshal(node)
			if err != nil {
				return err
			}
		}
		if !matched {
			return ErrGenerationChanged
		}
		nodes, err := json.Marshal(doc.Nodes)
		if err != nil {
			return err
		}
		patch, err := json.Marshal(map[string]json.RawMessage{"nodes": nodes})
		if err != nil {
			return err
		}
		result, _, err = service.CommitUserCanvasDocument(member.TeamID, input.CanvasID, input.CanvasRevision, patch)
		if errors.Is(err, gorm.ErrRecordNotFound) {
			return ErrGenerationChanged
		}
		return err
	})
	return result, err
}
