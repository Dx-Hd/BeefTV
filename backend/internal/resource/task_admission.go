package resource

import (
	"sync"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/platform"
	"infinite-canvas/backend/internal/repository"
)

// TaskAdmission applies the same quota lock to normal and guarded inserts.
type TaskAdmission struct {
	Repo       *repository.Repository
	Lock       *sync.Mutex
	LoadPolicy func() (platform.RuntimePolicySetting, error)
}

func (a TaskAdmission) CreateAdmitted(task *model.Task, limit int) error {
	return a.CreateAdmittedWithGuard(task, limit, nil)
}

func (a TaskAdmission) CreateAdmittedWithGuard(task *model.Task, limit int, guard repository.TaskAdmissionGuard) error {
	policy, err := a.LoadPolicy()
	if err != nil {
		return err
	}
	policy.Task.ActiveTaskLimit = limit
	return CreateTaskWithinStorageQuota(a.Repo, a.Lock, task, policy, guard)
}
