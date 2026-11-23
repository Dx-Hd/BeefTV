package app

import (
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/resource"
	localtask "infinite-canvas/backend/internal/task"

	"gorm.io/gorm"
)

// All database collaborators use the operation-bound repository. The normal
// task domain owns execution after commit; no new worker or paid request exists.
func (s *operationSession) CreateCanvasTimelineRender(userID string, req localtask.TimelineRenderCreateRequest) (*model.Task, error) {
	policy, err := s.service.runtimePolicyWithRepo(s.repo)
	if err != nil {
		return nil, err
	}
	adapter := operationRenderDependencies{s: s, policy: policy}
	domain := localtask.NewService(localtask.NewStore(s.repo), localtask.Dependencies{
		Projects: adapter, Policy: adapter, Persist: adapter, Runtime: taskRuntimeAdapter{s.service}, Present: operationRenderPresenter{}, NewID: newID,
	})
	return domain.CreateTimelineRenderTask(userID, req)
}

type operationRenderDependencies struct {
	s      *operationSession
	policy RuntimePolicySetting
}

func (a operationRenderDependencies) ActiveTaskLimit() (int, error) {
	return a.policy.Task.ActiveTaskLimit, nil
}
func (a operationRenderDependencies) EnsureActive(userID, scopeID string) error {
	if a.s.tx == nil {
		return operations.PreconditionFailed("render_transaction_required", "本地渲染需要业务事务", nil)
	}
	return repository.RequireTaskScopeActiveTx(a.s.tx, userID, scopeID)
}
func (a operationRenderDependencies) CreateAdmitted(task *model.Task, limit int) error {
	return a.CreateAdmittedWithGuard(task, limit, nil)
}
func (a operationRenderDependencies) CreateAdmittedWithGuard(task *model.Task, limit int, guard repository.TaskAdmissionGuard) error {
	policy := a.policy
	policy.Task.ActiveTaskLimit = limit
	return resource.CreateTaskWithStorageQuota(a.s.repo, task, policy, guard)
}

type operationRenderPresenter struct{}

func (operationRenderPresenter) Task(task model.Task) *model.Task { return &task }
func (operationRenderPresenter) Summaries(tasks []model.Task) []localtask.Summary {
	return taskSummariesForOutput(tasks)
}
func (operationRenderPresenter) Logs(logs []model.TaskLog) []model.TaskLog { return logs }

func (s *Service) TeamTextDomainBinder() operations.DomainBinder {
	return operations.TeamTextDomainBinder{Base: s, Load: s.assistantConfig, Build: s.assistantGenerationConfig, Resolve: s.resolveProviderConfig, CreateTask: operations.TeamTextTaskCreator(s.teamTaskDependencies, s.decryptTaskInputJSON, s.resolveProviderConfig)}
}

func (s *Service) TeamUpscaleDomainBinder() operations.DomainBinder {
	return operations.TeamUpscaleDomainBinder{Base: s, Config: s.upscaleConfig, CreateTask: operations.TeamUpscaleTaskCreator(s.teamTaskDependencies), Recover: s.RecoverMediaUpscale}
}

func (s *Service) teamTaskDependencies(tx *gorm.DB) (*repository.Repository, localtask.Dependencies, error) {
	session := s.BindDomain(tx).(*operationSession)
	policy, err := s.runtimePolicyWithRepo(session.repo)
	if err != nil {
		return nil, localtask.Dependencies{}, err
	}
	adapter := operationRenderDependencies{s: session, policy: policy}
	deps := s.taskDependencies()
	deps.Projects, deps.Policy, deps.Persist = adapter, adapter, adapter
	deps.Present, deps.Logs, deps.Activity = operationRenderPresenter{}, nil, nil
	return session.repo, deps, nil
}

var _ operations.TimelineRenderAdmission = (*operationSession)(nil)
