package mediaattempt

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"strings"
	"time"

	"gorm.io/gorm"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"
	localtask "infinite-canvas/backend/internal/task"
)

// managedRecoveryCollectWait 是一次恢复里等待托管任务结果的上限。
const managedRecoveryCollectWait = 20 * time.Second

// ErrManagedResubmitted 表示刚用原编号补交了原请求，结果要等下一轮查询。
var ErrManagedResubmitted = errors.New("已用原编号补交原请求，正在等待结果")

// ResolveMissingManagedSubmission 处理「BeefTV 用原 Key 查不到原编号」（beeftv.IsMediaTaskNotFound）。
// 返回非空 outcome 时，调用方把它写成恢复结论；resubmitted 表示已补交、应尽快再查。
//
//   - 本地已有 BeefTV 结算记录：BeefTV 记过这次提交，只是暂时不可见，继续等它的结论。
//   - 原请求已超过保存期：既不能补交，也无法确认，结论为「无法取回」，重新生成前要确认。
//   - 用户手动继续取回、原请求还在：用原 Key、原编号、原内容补交一次。BeefTV 按编号去重，
//     收到过就返回原任务，没收到才第一次执行，所以不会产生第二次付费生成。
//   - 后台恢复：只查询，不补交。
func (s *Service) ResolveMissingManagedSubmission(ctx context.Context, task model.Task) (string, bool, error) {
	if task.IsUpscale() {
		charge, _, err := s.teamMediaCharge(ctx, task)
		if err != nil {
			return "", false, err
		}
		if charge != nil {
			return "", false, nil
		}
	}
	// 已下过的「无法取回」保持不变：复查仍查不到时不能把它清掉，否则节点会在锁住和解锁之间来回跳。
	if task.RecoveryOutcome != nil && *task.RecoveryOutcome == localtask.RecoveryUnrecoverable {
		return localtask.RecoveryUnrecoverable, false, nil
	}
	if task.BeefUsageState != nil || task.BeefBillingState != nil || task.BeefReconcileDeadline != nil {
		return "", false, nil
	}
	attempt, err := s.repo.LatestRouteAttempt(task.ID)
	if err != nil || attempt == nil || attempt.RouteRun != task.RouteRun {
		return "", false, err
	}
	row, err := s.repo.ImageSubmission(attempt.ID, task.ID, task.UserID)
	if err != nil {
		return "", false, err
	}
	if FrozenRequestExpired(row) {
		return localtask.RecoveryUnrecoverable, false, nil
	}
	if !localtask.ManualRecovery(ctx) {
		return "", false, nil
	}
	wire, err := s.ImageSubmissionWire(row)
	if err != nil {
		return "", false, err
	}
	if wire.ReplayProtocol != beeftv.MediaProtocolVersion {
		return "", false, errors.New("原请求不是托管媒体提交，不能补交")
	}
	query, managed, err := s.ManagedTaskQuery(ctx, task, row)
	if err != nil || !managed {
		return "", false, err
	}
	charge, checkCtx, err := s.teamMediaCharge(ctx, task)
	if err != nil {
		return "", false, err
	}
	if err := localtask.CheckTeamRecoveryCharge(ctx, task, charge); err != nil {
		return "", false, err
	}
	if wire.TeamChargeFingerprint != "" && (charge == nil || wire.TeamChargeFingerprint != model.TeamGenerationChargeFingerprint(*charge)) {
		return "", false, errTeamMediaAdmission
	}
	if charge != nil && charge.Kind == "image" {
		workflow, err := generation.NewTeamPricingGuard(s.repo).TeamWorkflowImageStep(checkCtx, charge)
		if err != nil {
			return "", false, err
		}
		if workflow {
			return "", false, generation.SubmissionUnknownError{Cause: errTeamMediaAdmission}
		}
	}
	var notSent bool
	if charge != nil {
		if (charge.Status != "reserved" && charge.Status != "settled") || charge.Kind != query.Kind || wire.MediaType != query.Kind {
			return "", false, errTeamMediaAdmission
		}
		deadline := time.Now().Add(5 * time.Minute)
		if existing, ok := ctx.Deadline(); ok && existing.Before(deadline) {
			deadline = existing
		}
		bounded, cancel := context.WithDeadline(ctx, deadline)
		defer cancel()
		ctx = bounded
		token := kernel.NewID()
		memberID, sessionHash, ok := localtask.TeamRecoveryActor(ctx)
		if !ok {
			return "", false, generation.SubmissionUnknownError{Cause: errTeamMediaAdmission}
		}
		stored, err := s.repo.TaskForUser(task.UserID, task.ID)
		if err != nil || stored == nil || !s.sameManagedTaskInput(*stored, task) {
			return "", false, errTeamMediaAdmission
		}
		requiresInputHash := wire.TeamCharacterContext != nil && (charge.Kind == "audio" || (charge.Kind == "video" && strings.HasPrefix(charge.MediaReferenceSnapshot, "video-frames-v2:")))
		if (requiresInputHash && wire.TeamTaskInputHash == "") || (wire.TeamTaskInputHash != "" && wire.TeamTaskInputHash != managedTaskInputHash(stored.InputJSON)) {
			return "", false, errTeamMediaAdmission
		}
		if wire.TeamCharacterContext != nil && charge.Kind == "video" && strings.HasPrefix(charge.MediaReferenceSnapshot, "video-frames-v2:") {
			plain, err := s.secrets.DecryptInputJSON(stored.InputJSON)
			var input generation.Input
			if err != nil || json.Unmarshal([]byte(plain), &input) != nil {
				return "", false, errTeamMediaAdmission
			}
			plan, err := generation.TeamVideoFrameInputPlan(input)
			if err != nil {
				return "", false, errTeamMediaAdmission
			}
			if plan.FrameRoles != "" {
				discovery, err := query.Client.Discover(ctx)
				if err != nil {
					return "", false, err
				}
				if err := generation.ValidateTeamCharacterVideoFrameCapability(input, discovery.Models[input.Config.Model]); err != nil {
					return "", false, err
				}
			}
		}
		checks := []repository.TeamMediaSendCheck{
			s.teamMediaSkillSendCheck(ctx, wire.TeamSkillContext),
			s.teamMediaCharacterSendCheck(ctx, *stored, wire.TeamCharacterContext),
			func(tx *gorm.DB, current model.TeamGenerationCharge) error {
				return generation.ValidateTeamManualRecoverySendTx(tx, current, memberID, sessionHash)
			},
		}
		previouslyUncertain, err := s.repo.ClaimTeamMediaSubmissionSend(row, task, query.Kind, 0, model.TeamGenerationChargeFingerprint(*charge), &stored.InputJSON, "", token, deadline.Add(time.Minute), false, checks...)
		if err != nil {
			return "", false, err
		}
		defer func() {
			if err := s.repo.ReleaseTeamMediaSubmissionSend(row, token, notSent, previouslyUncertain); err != nil && s.log != nil {
				_ = s.log(task.UserID, task.ID, "warn", "团队媒体发送标记释放失败，将等待超时", "")
			}
		}()
	}
	resubmitted, err := query.Client.Resubmit(ctx, wire.URL, wire.Header, wire.Body, query.Key, query.Kind)
	var transportNotSent beeftv.MediaRequestNotSentError
	notSent = errors.As(err, &transportNotSent)
	switch {
	case err == nil && resubmitted.Status == "failed":
		return localtask.RecoveryNoResult, false, nil
	case err == nil:
		return "", true, nil
	case beeftv.IsIdempotencyConflict(err):
		return localtask.RecoveryUnrecoverable, false, nil
	case beeftv.IsTerminalMediaTaskError(err):
		return localtask.RecoveryNoResult, false, nil
	case beeftv.IsDefiniteMediaRejection(err):
		return resubmitRejectionOutcome(err), false, nil
	default:
		return "", false, err
	}
}

// resubmitRejectionOutcome 区分补交被拒的原因。BeefTV 拒绝了请求内容（400/413/422）：这次补交没有执行，
// 相同请求体的原请求也不会被受理，结论是「没有结果」。余额不足（402）、Key 失效、无权限、地址不存在、
// 编号被别的内容占用：只反映补交当时的状态，不能证明原请求没执行，结论是「无法取回」，重新生成前要确认。
func resubmitRejectionOutcome(err error) string {
	var httpErr *beeftv.MediaHTTPError
	if errors.As(err, &httpErr) {
		switch httpErr.StatusCode {
		case http.StatusBadRequest, http.StatusRequestEntityTooLarge, http.StatusUnprocessableEntity:
			return localtask.RecoveryNoResult
		}
	}
	return localtask.RecoveryUnrecoverable
}
