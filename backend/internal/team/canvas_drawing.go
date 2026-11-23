package team

import (
	"encoding/json"
	"net/http"
	"strings"

	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

func (s *CanvasWorkspace) DrawingMaxBodyBytes() (int64, error) {
	if s.policy == nil {
		return canvas.HardRequestMaxBodyBytes, nil
	}
	policy, err := s.policy.RuntimePolicy()
	if err != nil {
		return 0, err
	}
	return (policy.Resource.StructuredDataMB << 20) + (64 << 10), nil
}

func (s *CanvasWorkspace) Drawing(token, canvasID, drawingID string) (canvas.CanvasDrawingDocument, error) {
	var drawing canvas.CanvasDrawingDocument
	err := s.scoped(token, false, func(service *canvas.Service, member model.TeamMember) error {
		var err error
		drawing, err = service.UserCanvasDrawing(member.TeamID, canvasID, drawingID)
		return err
	})
	return drawing, err
}

func (s *CanvasWorkspace) SaveDrawing(token, canvasID, drawingID string, raw json.RawMessage) (canvas.CanvasDrawingDocument, error) {
	var result canvas.CanvasDrawingDocument
	err := s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		if canvasID == "" || canvasID != strings.TrimSpace(canvasID) || drawingID == "" || drawingID != strings.TrimSpace(drawingID) {
			return ErrInvalid
		}
		var payload struct {
			Render *canvas.CanvasDrawingRender `json:"render"`
		}
		if json.Unmarshal(raw, &payload) != nil {
			return ErrInvalid
		}
		if payload.Render != nil && payload.Render.StorageKey != "" && (payload.Render.ResourceID == "" || payload.Render.StorageKey != "resource:"+payload.Render.ResourceID) {
			return ErrInvalid
		}
		service := s.canvas.WithRepository(repository.New(tx))
		if _, err := service.UserCanvasProject(member.TeamID, canvasID); err != nil {
			return err
		}
		locked := tx.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ?", canvasID, member.TeamID).UpdateColumn("revision", gorm.Expr("revision"))
		if locked.Error != nil {
			return locked.Error
		}
		if locked.RowsAffected != 1 {
			return kernel.NotFound("画布不存在或无权访问")
		}
		var other int64
		if err := tx.Model(&model.CanvasDrawing{}).Unscoped().Where("user_id = ? AND drawing_id = ? AND canvas_id <> ?", member.TeamID, drawingID, canvasID).Count(&other).Error; err != nil {
			return err
		}
		if other != 0 {
			return kernel.NewAppError(http.StatusConflict, "绘图属于其他画布，不能在此保存")
		}
		var err error
		result, err = service.UpsertUserCanvasDrawing(member.TeamID, canvasID, drawingID, raw)
		return err
	})
	return result, err
}

func (s *CanvasWorkspace) DeleteDrawing(token, canvasID, drawingID string) error {
	return s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		service := s.canvas.WithRepository(repository.New(tx))
		if _, err := service.UserCanvasDrawing(member.TeamID, canvasID, drawingID); err != nil {
			return err
		}
		return s.protectCanvasDrawingsFromDelete(tx, member.TeamID, canvasID)
	})
}

func (s *CanvasWorkspace) protectCanvasDrawingsFromDelete(tx *gorm.DB, teamID, canvasID string) error {
	service := s.canvas.WithRepository(repository.New(tx))
	document, err := service.UserCanvasProject(teamID, canvasID)
	if err != nil {
		return err
	}
	var graph struct {
		Nodes []struct {
			Type     string `json:"type"`
			Metadata struct {
				DrawingID string `json:"drawingId"`
			} `json:"metadata"`
		} `json:"nodes"`
	}
	if err := json.Unmarshal(document, &graph); err != nil {
		return err
	}
	for _, node := range graph.Nodes {
		if node.Type == "drawing" || node.Metadata.DrawingID != "" {
			return kernel.NewAppError(http.StatusConflict, "团队绘图暂不能删除，请保留共享绘图和成员草稿")
		}
	}
	var count int64
	if err := tx.Model(&model.CanvasDrawing{}).Where("user_id = ? AND canvas_id = ? AND deleted_at IS NULL", teamID, canvasID).Count(&count).Error; err != nil {
		return err
	}
	if count != 0 {
		return kernel.NewAppError(http.StatusConflict, "团队绘图暂不能删除，请保留共享绘图和成员草稿")
	}
	return nil
}
