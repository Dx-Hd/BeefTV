package team

import (
	"encoding/json"

	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

func (s *CanvasWorkspace) CanvasHistory(token, canvasID string) (canvas.CanvasHistoryList, error) {
	var result canvas.CanvasHistoryList
	err := s.scoped(token, false, func(service *canvas.Service, member model.TeamMember) error {
		var err error
		result, err = service.CanvasHistory(member.TeamID, canvasID)
		return err
	})
	return result, err
}

func (s *CanvasWorkspace) CanvasHistorySnapshot(token, canvasID, snapshotID string) (*model.CanvasSnapshot, error) {
	var result *model.CanvasSnapshot
	err := s.scoped(token, false, func(service *canvas.Service, member model.TeamMember) error {
		var err error
		result, err = service.CanvasHistorySnapshot(member.TeamID, canvasID, snapshotID)
		return err
	})
	return result, err
}

func (s *CanvasWorkspace) RestoreCanvasHistory(token, canvasID, snapshotID string, revision *int64) (canvas.UserDataSummary, error) {
	var result canvas.UserDataSummary
	err := s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		service := s.canvas.WithRepository(repository.New(tx))
		snapshot, err := service.CanvasHistorySnapshot(member.TeamID, canvasID, snapshotID)
		if err != nil {
			return err
		}
		var document map[string]json.RawMessage
		if err := json.Unmarshal([]byte(snapshot.PayloadJSON), &document); err != nil {
			return err
		}
		nodes := document["nodes"]
		if len(nodes) == 0 {
			nodes = json.RawMessage(`[]`)
		}
		if err := protectGenerationNodes(tx, service, member.TeamID, canvasID, nodes); err != nil {
			return err
		}
		result, err = service.RestoreCanvasHistory(member.TeamID, canvasID, snapshotID, revision)
		return err
	})
	return result, err
}
