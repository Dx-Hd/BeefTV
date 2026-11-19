package repository

import (
	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

// Repository tests exercise storage invariants independently of task policy.
func retryTaskForRepositoryTest(repo *Repository, userID string, task *model.Task, limit int) (*model.Task, error) {
	return repo.RetryTaskGuarded(userID, task, limit, nil, func(*gorm.DB, *model.Task) error { return nil })
}
