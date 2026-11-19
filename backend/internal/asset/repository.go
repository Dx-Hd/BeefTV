package asset

import (
	"encoding/json"
	"errors"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"
)

type gormRepository struct {
	*repository.Repository
}

// NewRepository adapts the GORM resource store to the domain port.
func NewRepository(repo *repository.Repository) Repository {
	if repo == nil {
		return nil
	}
	return gormRepository{Repository: repo}
}

func (r gormRepository) CanvasImportReservationProtected(userID string, identity string) (bool, error) {
	var rows []model.TeamCanvasImport
	if err := r.DB().Select("staging_json").Where("team_id = ?", userID).Find(&rows).Error; err != nil {
		return false, err
	}
	for _, row := range rows {
		var stages []struct {
			AttemptID string `json:"attemptId"`
			Items     []struct {
				Identity string `json:"identity"`
				Resource struct {
					UserID string `json:"userId"`
				} `json:"resource"`
			} `json:"items"`
		}
		if err := json.Unmarshal([]byte(row.StagingJSON), &stages); err != nil || stages == nil {
			return false, errors.New("团队导入暂存记录无效，无法安全恢复上传配额")
		}
		for _, stage := range stages {
			if stage.AttemptID == "" {
				return false, errors.New("团队导入暂存记录无效，无法安全恢复上传配额")
			}
			for _, item := range stage.Items {
				if item.Identity == "" || item.Resource.UserID != userID {
					return false, errors.New("团队导入暂存记录无效，无法安全恢复上传配额")
				}
				if item.Identity == identity {
					return true, nil
				}
			}
		}
	}
	return false, nil
}
