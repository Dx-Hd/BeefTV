package team

import (
	"encoding/json"
	"errors"
	"net/http"
	"strings"
	"time"

	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/project"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

var ErrProjectNameTaken = errors.New("团队中已有同名项目")

type ProjectSummary struct {
	ID          string              `json:"id"`
	Name        string              `json:"name"`
	Status      model.ProjectStatus `json:"status"`
	Revision    int64               `json:"revision"`
	CanvasCount int                 `json:"canvasCount"`
}

func (s *CanvasWorkspace) Projects(token string) ([]ProjectSummary, error) {
	result := make([]ProjectSummary, 0)
	err := s.scopedDB(token, false, func(tx *gorm.DB, member model.TeamMember) error {
		items, err := project.New(repository.New(tx), project.Dependencies{}).ListProjects(member.TeamID)
		if err != nil {
			return err
		}
		for _, item := range items {
			result = append(result, ProjectSummary{ID: item.Project.ID, Name: item.Project.Name, Status: item.Project.Status, Revision: item.Project.Revision, CanvasCount: item.CanvasCount})
		}
		return nil
	})
	return result, err
}

func (s *CanvasWorkspace) CreateProject(token, name string) (ProjectSummary, error) {
	name = strings.TrimSpace(name)
	if !validName(name) {
		return ProjectSummary{}, ErrInvalid
	}
	var result ProjectSummary
	err := s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		var count int64
		if err := tx.Model(&model.Project{}).Where("user_id = ? AND name = ?", member.TeamID, name).Count(&count).Error; err != nil {
			return err
		}
		if count != 0 {
			return ErrProjectNameTaken
		}
		item, err := project.New(repository.New(tx), project.Dependencies{}).CreateProject(member.TeamID, project.CreateProjectRequest{Name: name})
		if err != nil {
			return err
		}
		result = ProjectSummary{ID: item.ID, Name: item.Name, Status: item.Status, Revision: item.Revision}
		return nil
	})
	return result, err
}

func (s *CanvasWorkspace) RenameProject(token, projectID, name string, revision int64) error {
	name = strings.TrimSpace(name)
	if !validName(name) || revision < 1 {
		return ErrInvalid
	}
	return s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		service := project.New(repository.New(tx), project.Dependencies{})
		current, err := service.Owned(member.TeamID, projectID)
		if err != nil {
			return err
		}
		if current.Revision != revision {
			return kernel.NewAppError(http.StatusConflict, "项目已被其他操作更新，请刷新后重试")
		}
		var count int64
		if err := tx.Model(&model.Project{}).Where("user_id = ? AND name = ? AND id <> ?", member.TeamID, name, projectID).Count(&count).Error; err != nil {
			return err
		}
		if count != 0 {
			return ErrProjectNameTaken
		}
		_, err = service.UpdateProject(member.TeamID, projectID, project.UpdateProjectRequest{Name: name})
		return err
	})
}

func (s *CanvasWorkspace) DeleteProject(token, projectID string, revision int64) error {
	if revision < 1 {
		return ErrInvalid
	}
	return s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		if member.Role != RoleAdmin {
			return ErrForbidden
		}
		service := project.New(repository.New(tx), project.Dependencies{})
		current, err := service.Owned(member.TeamID, projectID)
		if err != nil {
			return err
		}
		if current.Revision != revision {
			return kernel.NewAppError(http.StatusConflict, "项目已被其他操作更新，请刷新后重试")
		}
		return service.DeleteProject(member.TeamID, projectID)
	})
}

func (s *CanvasWorkspace) AssignCanvasProject(token, canvasID, projectID string, revision int64) (json.RawMessage, error) {
	canvasID = strings.TrimSpace(canvasID)
	projectID = strings.TrimSpace(projectID)
	if canvasID == "" || revision < 1 || revision >= 9007199254740991 {
		return nil, ErrInvalid
	}
	var saved json.RawMessage
	err := s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		var current model.CanvasProject
		if err := tx.First(&current, "id = ? AND user_id = ?", canvasID, member.TeamID).Error; err != nil {
			return err
		}
		if current.Revision != revision {
			return kernel.NewAppError(http.StatusConflict, "画布已被其他操作更新，请刷新后重试")
		}
		service := project.New(repository.New(tx), project.Dependencies{})
		if projectID != "" {
			if _, err := service.Active(member.TeamID, projectID); err != nil {
				return err
			}
		}
		if current.ProjectID == projectID {
			var err error
			saved, err = s.canvas.WithRepository(repository.New(tx)).UserCanvasProject(member.TeamID, canvasID)
			return err
		}
		if current.ProjectID != "" {
			if _, err := service.Active(member.TeamID, current.ProjectID); err != nil {
				return err
			}
		}
		var payload map[string]json.RawMessage
		if err := json.Unmarshal([]byte(current.PayloadJSON), &payload); err != nil || payload == nil {
			return kernel.BadAuthRequest("画布数据格式错误，无法更新项目关系")
		}
		if projectID == "" {
			delete(payload, "projectId")
		} else {
			payload["projectId"], _ = json.Marshal(projectID)
		}
		now := time.Now().UTC()
		payload["updatedAt"], _ = json.Marshal(now)
		encoded, err := json.Marshal(payload)
		if err != nil {
			return err
		}
		updated := tx.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ? AND revision = ?", canvasID, member.TeamID, revision).Updates(map[string]any{
			"project_id": projectID, "payload_json": string(encoded), "updated_at": now, "revision": revision + 1,
		})
		if updated.Error != nil {
			return updated.Error
		}
		if updated.RowsAffected != 1 {
			return kernel.NewAppError(http.StatusConflict, "画布已被其他操作更新，请刷新后重试")
		}
		if current.ProjectID != "" {
			if err := tx.Where("project_id = ? AND canvas_id = ?", current.ProjectID, canvasID).Delete(&model.CanvasUnitLink{}).Error; err != nil {
				return err
			}
		}
		for _, id := range []string{current.ProjectID, projectID} {
			if id == "" {
				continue
			}
			if err := tx.Model(&model.Project{}).Where("id = ? AND user_id = ?", id, member.TeamID).Updates(map[string]any{"revision": gorm.Expr("revision + 1"), "updated_at": now}).Error; err != nil {
				return err
			}
		}
		saved, err = s.canvas.WithRepository(repository.New(tx)).UserCanvasProject(member.TeamID, canvasID)
		return err
	})
	return saved, err
}
