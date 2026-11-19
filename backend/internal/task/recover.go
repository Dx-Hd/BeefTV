package task

import (
	"context"
	"strings"

	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
)

const (
	DrainRecoverMessage          = "服务正在重启，暂不执行结果取回"
	RecoverUnsupportedStatusText = "仅支持对失败或待入库任务执行结果取回"
	RecoverUnsupportedTypeText   = "该任务类型不支持免费结果取回"
)

type manualRecoveryKey struct{}
type teamRecoveryKey struct{}

type teamRecoveryIdentity struct {
	userID      string
	taskID      string
	chargeID    string
	memberID    string
	sessionHash string
	routeRun    int
}

// WithTeamManualRecovery binds a manual recovery to the authorized charge and route.
func WithTeamManualRecovery(ctx context.Context, userID, taskID, chargeID, memberID, sessionHash string, routeRun int) context.Context {
	ctx = WithManualRecovery(ctx)
	return context.WithValue(ctx, teamRecoveryKey{}, teamRecoveryIdentity{userID: userID, taskID: taskID, chargeID: chargeID, memberID: memberID, sessionHash: sessionHash, routeRun: routeRun})
}

// TeamRecoveryActor supplies the session identity for the atomic send fence.
func TeamRecoveryActor(ctx context.Context) (string, string, bool) {
	expected, ok := ctx.Value(teamRecoveryKey{}).(teamRecoveryIdentity)
	if !ok {
		return "", "", false
	}
	return expected.memberID, expected.sessionHash, true
}

// CheckTeamRecoveryTask prevents a later task read from switching recovery routes.
func CheckTeamRecoveryTask(ctx context.Context, task model.Task) error {
	expected, ok := ctx.Value(teamRecoveryKey{}).(teamRecoveryIdentity)
	if ok && (expected.userID != task.UserID || expected.taskID != task.ID || expected.routeRun != task.RouteRun) {
		return kernel.BadAuthRequest("原任务状态已变化，无法取回原结果")
	}
	return nil
}

// CheckTeamRecoveryCharge binds an optional replay to the same billed operation.
func CheckTeamRecoveryCharge(ctx context.Context, task model.Task, charge *model.TeamGenerationCharge) error {
	expected, ok := ctx.Value(teamRecoveryKey{}).(teamRecoveryIdentity)
	if !ok {
		return nil
	}
	if err := CheckTeamRecoveryTask(ctx, task); err != nil {
		return err
	}
	if charge == nil || charge.ID != expected.chargeID || charge.TaskID != expected.taskID || charge.TeamID != expected.userID || charge.RouteRun != expected.routeRun {
		return kernel.BadAuthRequest("原任务积分记录已变化，无法取回原结果")
	}
	return nil
}

// WithManualRecovery 标记这次恢复由用户手动发起（继续取回）。只有手动恢复才允许
// 把冻结的原请求按原编号补交；后台恢复只查询，避免几小时后突然开始生成、扣费。
func WithManualRecovery(ctx context.Context) context.Context {
	return context.WithValue(ctx, manualRecoveryKey{}, true)
}

// ManualRecovery 报告这次恢复是否由用户手动发起。
func ManualRecovery(ctx context.Context) bool {
	manual, _ := ctx.Value(manualRecoveryKey{}).(bool)
	return manual
}

// RecoverTask performs a recovery pass (delivery resume, accepted image
// replay, or upstream video/upscale/audio status query) after resetting any poll
// backoff. It never creates a new task. When the caller marks the context with
// WithManualRecovery (only the user's 继续取回, POST /api/tasks/:id/recover),
// a managed submission BeefTV never received may be resubmitted once with its
// original key, reference and body; BeefTV deduplicates it, so the original
// generation is charged at most once. Structurally, it never references Store.Retry, Store.CreateWithLimit,
// Persistence.CreateAdmitted, or Service.Retry.
func (s *Service) RecoverTask(ctx context.Context, userID, id string) (*model.Task, error) {
	if s.store == nil {
		return nil, kernel.WrapAppError(kernel.CodeInternal, "任务服务不可用", errStoreRequired)
	}
	if s.deps.Runtime == nil || s.deps.Recovery == nil || s.deps.Present == nil {
		return nil, unavailable()
	}
	if s.deps.Runtime.IsDraining() {
		return nil, drainError(DrainRecoverMessage)
	}
	task, err := s.store.TaskForUser(userID, id)
	if mapped := mapTaskScopeError(err); mapped != nil {
		return nil, mapped
	}
	if mapped := mapTaskResourceError(err); mapped != nil {
		return nil, mapped
	}
	if err != nil {
		return nil, err
	}
	if RetiredAgentTask(task) {
		return nil, kernel.BadAuthRequest(RetiredAgentBoundaryMessage)
	}
	if err := CheckTeamRecoveryTask(ctx, *task); err != nil {
		return nil, err
	}
	s.hydrateProviderRequestID(task)

	switch task.Status {
	case model.TaskStatusQueued, model.TaskStatusRunning:
		return presentTask(s.deps.Present, *task)
	case model.TaskStatusSucceeded:
		return s.resumeSucceededDelivery(ctx, *task)
	case model.TaskStatusFailed:
		if expected, ok := ctx.Value(teamRecoveryKey{}).(teamRecoveryIdentity); ok {
			store, supported := s.store.(interface {
				ResetRecoveryBackoffForRoute(string, string, int) error
			})
			if !supported {
				return nil, unavailable()
			}
			if err := store.ResetRecoveryBackoffForRoute(userID, task.ID, expected.routeRun); err != nil {
				return nil, err
			}
		} else if err := s.deps.Recovery.ResetBackoff(userID, task.ID); err != nil {
			return nil, err
		}
		var recovered *model.Task
		switch {
		case task.Type == "canvas_image" && !task.IsUpscale():
			recovered, err = s.deps.Recovery.RecoverImage(ctx, userID, task.ID)
		case task.Type == "canvas_video" || task.Type == "canvas_audio" || strings.HasPrefix(task.Type, "video_") || task.IsUpscale():
			recovered, err = s.deps.Recovery.RecoverVideoOrUpscale(ctx, userID, task.ID)
		default:
			return nil, kernel.BadAuthRequest(RecoverUnsupportedTypeText)
		}
		if err != nil {
			return nil, err
		}
		if recovered == nil {
			return nil, unavailable()
		}
		if err := CheckTeamRecoveryTask(ctx, *recovered); err != nil {
			return nil, err
		}
		return presentTask(s.deps.Present, *recovered)
	default:
		return nil, kernel.BadAuthRequest(RecoverUnsupportedStatusText)
	}
}

func (s *Service) ResumeSucceededDelivery(ctx context.Context, userID, id string, routeRun int) (*model.Task, error) {
	if s.store == nil || s.deps.Runtime == nil || s.deps.Recovery == nil || s.deps.Present == nil {
		return nil, unavailable()
	}
	if s.deps.Runtime.IsDraining() {
		return nil, drainError(DrainRecoverMessage)
	}
	task, err := s.store.TaskForUser(userID, id)
	if err != nil {
		return nil, err
	}
	if task.Status != model.TaskStatusSucceeded || task.RouteRun != routeRun || RetiredAgentTask(task) {
		return nil, kernel.BadAuthRequest("任务状态已变化，无法取回原结果")
	}
	return s.resumeSucceededDelivery(ctx, *task)
}

func (s *Service) resumeSucceededDelivery(ctx context.Context, task model.Task) (*model.Task, error) {
	recovered, err := s.deps.Recovery.ResumeDelivery(ctx, task.UserID, task.ID)
	if err != nil {
		return nil, err
	}
	if recovered == nil {
		return nil, unavailable()
	}
	return presentTask(s.deps.Present, *recovered)
}
