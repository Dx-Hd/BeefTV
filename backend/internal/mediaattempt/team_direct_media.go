package mediaattempt

import (
	"bytes"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"strings"
	"time"

	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
)

// SendTeamDirectMedia registers a one-shot POST without retaining its body for replay.
func (s *Service) SendTeamDirectMedia(req *http.Request) (bool, []byte, string, error) {
	if req == nil || req.URL == nil || req.Method != http.MethodPost {
		return false, nil, "", nil
	}
	call := generation.CanonicalCallMeta(req.Context())
	task, ok := req.Context().Value(TaskContext{}).(model.Task)
	if !ok {
		if call.UserID == "" || call.TaskID == "" {
			return false, nil, "", nil
		}
		task = model.Task{ID: call.TaskID, UserID: call.UserID, Type: call.TaskType}
	}
	kind := ""
	switch {
	case task.Type == "canvas_image" && (strings.HasSuffix(req.URL.Path, "/images/generations") || strings.HasSuffix(req.URL.Path, "/images/edits")):
		kind = "image"
	case task.Type == "canvas_audio" && strings.HasSuffix(req.URL.Path, "/audio/speech"):
		kind = "audio"
	case task.Type == "canvas_video" && generation.IsTeamDirectVideoPath(req.URL.Path):
		kind = "video"
	default:
		return false, nil, "", nil
	}
	charge, _, err := s.teamMediaCharge(req.Context(), task)
	if err != nil {
		return true, nil, "", err
	}
	if charge == nil {
		return false, nil, "", nil
	}
	if !ok || charge.Kind != kind || charge.Status != "reserved" {
		return true, nil, "", errTeamMediaAdmission
	}
	attemptID, _ := req.Context().Value(AttemptContext{}).(string)
	attempt, err := s.repo.LatestRouteAttempt(task.ID)
	if err != nil || attempt == nil || attempt.ID != attemptID || attempt.RouteRun != task.RouteRun || req.Body == nil {
		return true, nil, "", generation.ErrImageOwnerMissing
	}
	body, err := io.ReadAll(req.Body)
	_ = req.Body.Close()
	if err != nil {
		return true, nil, "", err
	}
	if len(body) == 0 {
		return true, nil, "", errTeamMediaAdmission
	}
	prepareTeamSingleSendBody(req, body)
	current, err := s.repo.TaskForUser(task.UserID, task.ID)
	if err != nil || current.RouteRun != task.RouteRun {
		return true, nil, "", errTeamMediaAdmission
	}
	plain, err := s.secrets.DecryptInputJSON(current.InputJSON)
	var input generation.Input
	if err != nil || json.Unmarshal([]byte(plain), &input) != nil || (input.TeamSkillContext != nil && input.Prompt != input.TeamSkillContext.EffectivePrompt) || (input.TeamCharacterContext != nil && input.Prompt != input.TeamCharacterContext.EffectivePrompt) {
		return true, nil, "", errTeamMediaAdmission
	}
	if kind != "image" && (charge.MediaCharacterProofHash != "" || input.TeamCharacterContext != nil) {
		return true, nil, "", errTeamMediaAdmission
	}
	channelID := s.resolveFrozenChannelID(task, attempt, call, req.URL.String(), req.Header)
	checkCtx := s.runtime.ForTask(req.Context(), *current)
	guard := generation.NewTeamPricingGuard(s.repo)
	verified, err := guard.VerifyDirectMedia(checkCtx, input, kind, channelID, req.URL.String(), req.Header.Get("Content-Type"), body)
	if err != nil || verified == nil || model.TeamGenerationChargeFingerprint(*verified) != model.TeamGenerationChargeFingerprint(*charge) {
		return true, nil, "", errTeamMediaAdmission
	}
	workflow := false
	if kind == "image" {
		workflow, err = guard.TeamWorkflowImageStep(checkCtx, charge)
		if err != nil {
			return true, nil, "", err
		}
	}
	row := &model.ImageSubmission{AttemptID: attemptID, TaskID: task.ID, UserID: task.UserID, CreatedAt: time.Now()}
	deadline, hasDeadline := req.Context().Deadline()
	if !hasDeadline {
		deadline = time.Now().Add(generation.HTTPTimeout)
	}
	var token string
	var previouslyUncertain bool
	release := func(notSent bool) {
		if token != "" {
			if err := s.repo.ReleaseTeamMediaSubmissionSend(row, token, notSent, previouslyUncertain); err != nil && s.log != nil {
				_ = s.log(task.UserID, task.ID, "warn", "团队媒体发送标记释放失败，将等待超时", "")
			}
			token = ""
		}
	}
	defer func() { release(false) }()
	data, mime, sendErr := generation.DoBinaryWithDispatchAdmission(req, func() error {
		if workflow {
			if err := guard.CheckTeamWorkflowUnsent(checkCtx, charge); err != nil {
				return err
			}
			latest, err := s.repo.TaskForUser(task.UserID, task.ID)
			if err != nil || latest.RouteRun != task.RouteRun {
				return generation.SubmissionUnknownError{Cause: errTeamMediaAdmission}
			}
			checked, err := s.verifyTeamImageWire(s.runtime.ForTask(req.Context(), *latest), *latest, WireRequest{ChannelID: channelID, URL: req.URL.String(), Header: req.Header, Body: body})
			if err != nil || checked == nil || model.TeamGenerationChargeFingerprint(*checked) != model.TeamGenerationChargeFingerprint(*charge) {
				return generation.SubmissionUnknownError{Cause: errTeamMediaAdmission}
			}
		}
		token = kernel.NewID()
		previouslyUncertain, err = s.repo.ClaimTeamMediaSubmissionSend(row, task, kind, 1, model.TeamGenerationChargeFingerprint(*charge), &current.InputJSON, "", token, deadline.Add(time.Minute), true, s.teamMediaSkillSendCheck(req.Context(), input.TeamSkillContext), s.teamMediaCharacterSendCheck(req.Context(), *current, input.TeamCharacterContext))
		if err != nil {
			token = ""
			return err
		}
		if previouslyUncertain {
			return generation.SubmissionUnknownError{Cause: errTeamMediaAdmission}
		}
		return nil
	})
	if sendErr == nil {
		if err := s.repo.MarkImageSubmissionAccepted(row); err != nil {
			return true, nil, "", err
		}
		release(false)
		return true, data, mime, nil
	}
	var notSent generation.RequestNotSentError
	isNotSent := errors.As(sendErr, &notSent)
	release(isNotSent)
	if !isNotSent && !previouslyUncertain && current.ProviderRequestID == "" && current.ImageJobID == "" && task.ProviderRequestID == "" && task.ImageJobID == "" && isTeamDirectUnbilledRejection(sendErr) {
		refunded := "refunded"
		_ = s.repo.UpdateTaskBeefImageSettlement(task.ID, &refunded, nil)
	}
	return true, nil, "", sendErr
}

// isTeamDirectUnbilledRejection 仅识别同步 4xx 且未生成上游任务编号的明确拒单，
// 让对账器无需改写单发围栏即可安全退还团队预留积分。
func isTeamDirectUnbilledRejection(err error) bool {
	if err == nil {
		return false
	}
	var httpErr generation.HTTPError
	if !errors.As(err, &httpErr) {
		return false
	}
	switch httpErr.StatusCode {
	case http.StatusBadRequest, http.StatusUnauthorized, http.StatusPaymentRequired, http.StatusForbidden,
		http.StatusNotFound, http.StatusMethodNotAllowed, http.StatusRequestEntityTooLarge, http.StatusUnprocessableEntity:
	default:
		return false
	}
	failure := generation.ClassifyError(err)
	if failure.Uncertain || failure.TaskID != "" {
		return false
	}
	switch failure.Category {
	case generation.CategoryInvalidParams,
		generation.CategoryAuth,
		generation.CategoryPermission,
		generation.CategoryQuotaUser,
		generation.CategoryQuotaUpstream,
		generation.CategoryQuotaUnknown,
		generation.CategoryQuotaLimit,
		generation.CategoryModelMissing,
		generation.CategoryContextTooLong,
		generation.CategoryInputTooLarge,
		generation.CategoryInputInaccessible,
		generation.CategoryModerationInput,
		generation.CategoryModerationReference:
		return true
	default:
		return false
	}
}

func prepareTeamSingleSendBody(req *http.Request, body []byte) {
	req.Body = io.NopCloser(bytes.NewReader(body))
	req.ContentLength = int64(len(body))
	// A channel-supplied idempotency header does not establish a replay contract.
	req.GetBody = nil
}
