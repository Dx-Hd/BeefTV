package task

import (
	"encoding/hex"
	"encoding/json"
	"errors"
	"reflect"
	"strings"

	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/taskruntime"

	"gorm.io/gorm"
)

type retryAdmission struct {
	ID        string
	Outcome   *model.TaskOutcome
	InputHash string
}

func parseRetryAdmission(input map[string]any) (retryAdmission, error) {
	metadata, _ := input["metadata"].(map[string]any)
	var result retryAdmission
	if raw := metadata["retryOf"]; raw != nil {
		value, ok := raw.(string)
		if !ok {
			return result, kernel.BadAuthRequest("retryOf 必须是字符串")
		}
		result.ID = strings.TrimSpace(value)
	}
	if raw := metadata["retryOutcome"]; raw != nil {
		fields, ok := raw.(map[string]any)
		if !ok || result.ID == "" {
			return result, kernel.BadAuthRequest("原任务状态快照无效，请重新核对")
		}
		phase, p := fields["phase"].(string)
		regenerate, r := fields["regenerate"].(string)
		reason, s := fields["reason"].(string)
		if !p || !r || !s || phase == "" || regenerate == "" || reason == "" {
			return result, kernel.BadAuthRequest("原任务状态快照无效，请重新核对")
		}
		result.Outcome = &model.TaskOutcome{Phase: phase, Regenerate: regenerate, Reason: reason}
	}
	if raw := metadata["retryInputHash"]; raw != nil {
		hash, ok := raw.(string)
		decoded, decodeErr := hex.DecodeString(hash)
		if !ok || result.ID == "" || len(hash) != 64 || hash != strings.ToLower(hash) || decodeErr != nil || len(decoded) != 32 {
			return result, kernel.BadAuthRequest("原任务输入快照无效，请重新核对")
		}
		result.InputHash = hash
	}
	if result.Outcome != nil && result.InputHash == "" {
		return result, kernel.BadAuthRequest("原任务缺少输入快照，请重新核对")
	}
	return result, nil
}

func sameRetryAdmission(left, right retryAdmission) bool {
	if left.ID != right.ID || left.InputHash != right.InputHash || (left.Outcome == nil) != (right.Outcome == nil) {
		return false
	}
	return left.Outcome == nil || *left.Outcome == *right.Outcome
}

// RetryAdmissionGuard allows transaction-owning callers to apply the same
// outcome and image-send checks before admitting an already prepared task.
func (s *Service) RetryAdmissionGuard() repository.TaskAdmissionGuard {
	return func(tx *gorm.DB, task *model.Task) error {
		if task == nil {
			return unavailable()
		}
		var input map[string]any
		if json.Unmarshal([]byte(task.InputJSON), &input) != nil {
			return kernel.BadAuthRequest("任务输入无法解析，请重新提交")
		}
		retry, err := parseRetryAdmission(input)
		if err != nil || retry.ID == "" {
			return err
		}
		return s.retryAdmissionGuard(retry, nil)(tx, task)
	}
}

func (s *Service) retryAdmissionGuard(expected retryAdmission, original *model.Task) repository.TaskAdmissionGuard {
	return func(tx *gorm.DB, task *model.Task) error {
		if !repository.IsAtomicTransaction(tx) || task == nil {
			return unavailable()
		}
		var input map[string]any
		if json.Unmarshal([]byte(task.InputJSON), &input) != nil {
			return kernel.BadAuthRequest("原任务状态快照无效，请重新核对")
		}
		actual, err := parseRetryAdmission(input)
		if err != nil || !sameRetryAdmission(expected, actual) || actual.ID == "" {
			return kernel.BadAuthRequest("原任务状态快照无效，请重新核对")
		}
		repo := repository.New(tx)
		parent, err := repo.TaskForUser(task.UserID, actual.ID)
		if err != nil || parent.Type != task.Type || parent.ProjectID != task.ProjectID {
			return kernel.BadAuthRequest("原任务不存在或不属于当前画布，请重新核对")
		}
		if original != nil && (parent.InputJSON != original.InputJSON || parent.RouteRun != original.RouteRun) {
			return kernel.NewAppError(kernel.CodeConflict, "原任务生成快照已变化，请重新核对后再生成")
		}
		currentHash := RetryInputHash(*parent)
		if actual.InputHash != "" && (currentHash == "" || actual.InputHash != currentHash) {
			return kernel.NewAppError(kernel.CodeConflict, "原任务生成快照已变化，请重新核对后再生成")
		}
		if err := s.validateCharacterRecreation(parent, task); err != nil {
			return err
		}
		if parent.Status != model.TaskStatusFailed && parent.Status != model.TaskStatusCancelled {
			return kernel.NewAppError(kernel.CodeConflict, "原任务状态已变化，请重新核对后再生成")
		}
		outcome, err := RetryOutcomeTx(repo, parent)
		if err != nil {
			return err
		}
		if !RegenerableFailure(outcome) || (outcome.Regenerate == "confirm" && (actual.Outcome == nil || actual.InputHash == "")) || (actual.Outcome != nil && (actual.Outcome.Phase != outcome.Phase || actual.Outcome.Regenerate != outcome.Regenerate || actual.Outcome.Reason != outcome.Reason)) {
			return kernel.NewAppError(kernel.CodeConflict, "原任务状态已变化，请重新核对后再生成")
		}
		return s.validateImageRetryTx(tx, parent)
	}
}

// RetryOutcomeTx projects the original task from persisted evidence in the caller's transaction.
func RetryOutcomeTx(repo *repository.Repository, task *model.Task) (Outcome, error) {
	if task.ProviderRequestID == "" {
		id, err := repo.LatestProviderRequestIDForTask(task.ID)
		if err != nil && !errors.Is(err, gorm.ErrRecordNotFound) {
			return Outcome{}, err
		}
		task.ProviderRequestID = id
	}
	results, err := repo.GenerationOutputResults(task.ID)
	if err != nil {
		return Outcome{}, err
	}
	outputs, err := DecodeOutputResults(results)
	if err != nil {
		return Outcome{}, err
	}
	facts := OutcomeFactsForTasks(repo, []model.Task{*task}, taskruntime.StageRequestNotSent)[task.ID]
	inlineOutputs, unusable := InspectResultJSON(task.ResultJSON, task.Type)
	facts.HasOutput = len(outputs) > 0 || len(inlineOutputs) > 0
	facts.Unreadable = facts.Unreadable || unusable == "invalid_result_json"
	return ComputeOutcome(*task, "", facts), nil
}

func (s *Service) validateImageRetryTx(tx *gorm.DB, task *model.Task) error {
	if task.Type != "canvas_image" {
		return nil
	}
	images, ok := s.deps.Images.(TransactionalImages)
	if !ok {
		return unavailable()
	}
	return images.ValidateRetryTx(tx, task)
}

func (s *Service) sameTaskRetryGuard(original model.Task) repository.TaskAdmissionGuard {
	return func(tx *gorm.DB, current *model.Task) error {
		if !repository.IsAtomicTransaction(tx) || current == nil {
			return unavailable()
		}
		if !reflect.DeepEqual(original, *current) {
			return kernel.NewAppError(kernel.CodeConflict, "原任务状态已变化，请重新核对后重试")
		}
		if current.Status != model.TaskStatusFailed && current.Status != model.TaskStatusCancelled {
			return kernel.NewAppError(kernel.CodeConflict, "原任务状态已变化，请重新核对后重试")
		}
		outcome, err := RetryOutcomeTx(repository.New(tx), current)
		if err != nil {
			return err
		}
		if outcome.Phase != "failed" || outcome.Regenerate != "allowed" {
			return kernel.NewAppError(kernel.CodeConflict, "原任务需要先取回结果或确认状态，无法直接重试")
		}
		return s.validateImageRetryTx(tx, current)
	}
}

func sameTaskRetryRoute(original, prepared model.Task) bool {
	return original.ID == prepared.ID && original.UserID == prepared.UserID &&
		original.ProjectID == prepared.ProjectID && original.Type == prepared.Type &&
		original.Operation == prepared.Operation && original.LogicalModelID == prepared.LogicalModelID &&
		original.LogicalModelRevisionID == prepared.LogicalModelRevisionID && original.RouteID == prepared.RouteID &&
		original.ChannelModelID == prepared.ChannelModelID && original.Model == prepared.Model &&
		original.Provider == prepared.Provider && original.RouteRun == prepared.RouteRun
}
