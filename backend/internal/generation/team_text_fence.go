package generation

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"mime"
	"net/http"
	"strings"

	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/outbound"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/protocol"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

var ErrTeamTextFence = errors.New("团队文本请求与已确认的积分参数不一致，未发送上游")

func textDigest(value []byte) string {
	sum := sha256.Sum256(value)
	return hex.EncodeToString(sum[:])
}

func textCanonicalDigest(value any) (string, error) {
	encoded, err := json.Marshal(value)
	if err != nil {
		return "", err
	}
	return textDigest(encoded), nil
}

func NewTeamTextSubmission(input Input, modelKey string, maxOutputTokens int) (model.TeamTextSubmission, error) {
	channel, modelID := modelcatalog.SplitModelKey(modelKey)
	if channel == "" || modelID == "" || input.Mode != "text" || input.Config.Model != modelID || (input.Config.ChannelID != "" && input.Config.ChannelID != channel) || input.Config.InterfaceType != string(model.ChannelInterfaceChatCompletion) || strings.TrimSpace(input.Config.BaseURL) == "" || strings.TrimSpace(input.Config.APIKey) == "" || strings.TrimSpace(input.Prompt) == "" || len(input.Prompt) > 1<<20 || maxOutputTokens < 1 || maxOutputTokens > points.MaxTextOutputTokens || input.Upscale != nil || input.AgentRequests != nil || input.Mask != nil || len(input.ReferenceImages)+len(input.ReferenceVideos)+len(input.ReferenceAudios)+len(input.TextHistory) != 0 || input.TextOptions.Thinking || (input.TextOptions.Stream != nil && *input.TextOptions.Stream) || strings.TrimSpace(input.Config.SystemPrompt) != "" || (input.Config.Count != "" && input.Config.Count != "1") {
		return model.TeamTextSubmission{}, ErrTeamTextFence
	}
	for key := range input.Metadata {
		switch key {
		case "nodeId", "sourceNodeId", "outputNodeIds", "source", "clientOperationId":
		default:
			return model.TeamTextSubmission{}, ErrTeamTextFence
		}
	}
	input.StreamText = false
	input.MaxOutputTokens = maxOutputTokens
	input.OnTextDelta = nil
	input.OnReasoningDelta = nil
	inputHash, err := textCanonicalDigest(input)
	if err != nil {
		return model.TeamTextSubmission{}, err
	}
	messages := []map[string]any{}
	if system := strings.TrimSpace(input.Config.SystemPrompt); system != "" {
		messages = append(messages, map[string]any{"role": "system", "content": system})
	}
	messages = append(messages, map[string]any{"role": "user", "content": input.Prompt})
	body := map[string]any{"model": modelID, "messages": messages, "max_tokens": maxOutputTokens}
	requestHash, err := textCanonicalDigest(body)
	if err != nil {
		return model.TeamTextSubmission{}, err
	}
	req, err := newJSONRequest(context.Background(), http.MethodPost, APIURL(input.Config.BaseURL, ChatCompletionsPath), input.Config, body)
	if err != nil || req.URL == nil || req.URL.User != nil || req.URL.Fragment != "" || req.URL.Hostname() == "" || (req.URL.Scheme != "http" && req.URL.Scheme != "https") {
		return model.TeamTextSubmission{}, ErrTeamTextFence
	}
	headerHash, err := textCanonicalDigest(req.Header)
	if err != nil {
		return model.TeamTextSubmission{}, err
	}
	return model.TeamTextSubmission{
		InputFingerprint: inputHash, RequestFingerprint: requestHash,
		TargetFingerprint: textDigest([]byte(req.URL.String())), HeaderFingerprint: headerHash,
		MaxOutputTokens: maxOutputTokens, State: model.TeamTextReady,
	}, nil
}

func PrepareTeamTextInput(ctx context.Context, repo *repository.Repository, input *Input) (bool, error) {
	if repo == nil || input == nil {
		return false, ErrTeamTextFence
	}
	call := CanonicalCallMeta(ctx)
	if call.TaskType == "canvas_text" && (strings.TrimSpace(call.UserID) == "" || strings.TrimSpace(call.TaskID) == "") {
		return true, ErrTeamTextFence
	}
	guard := NewTeamPricingGuard(repo)
	if guard == nil {
		return false, ErrTeamTextFence
	}
	charge, err := guard.charge(ctx)
	if err != nil || charge == nil {
		return false, err
	}
	if charge.Kind != "text" || charge.Status != "reserved" {
		return true, ErrTeamTextFence
	}
	var submission model.TeamTextSubmission
	if err := repo.DB().WithContext(ctx).Where("task_id = ? AND team_id = ? AND charge_id = ?", charge.TaskID, charge.TeamID, charge.ID).First(&submission).Error; err != nil {
		return true, ErrTeamTextFence
	}
	actual, err := NewTeamTextSubmission(*input, charge.ModelKey, submission.MaxOutputTokens)
	if err != nil || !sameTeamTextSnapshot(submission, actual, *charge) || submission.State != model.TeamTextReady {
		return true, ErrTeamTextFence
	}
	input.StreamText = false
	input.MaxOutputTokens = submission.MaxOutputTokens
	return true, nil
}

func sameTeamTextSnapshot(saved, actual model.TeamTextSubmission, charge model.TeamGenerationCharge) bool {
	return saved.RouteRun == charge.RouteRun && saved.ChargeFingerprint == model.TeamGenerationChargeFingerprint(charge) && saved.InputFingerprint == actual.InputFingerprint && saved.RequestFingerprint == actual.RequestFingerprint && saved.TargetFingerprint == actual.TargetFingerprint && saved.HeaderFingerprint == actual.HeaderFingerprint && saved.MaxOutputTokens == actual.MaxOutputTokens
}

func (g *TeamPricingGuard) CheckTeamTextSpec(ctx context.Context, config Config, spec *protocol.RequestSpec) (bool, error) {
	charge, err := g.charge(ctx)
	if err != nil {
		return true, err
	}
	if charge == nil || charge.Kind != "text" {
		return false, nil
	}
	if charge.Status != "reserved" || CanonicalCallMeta(ctx).RequestKind != "create" || spec == nil || strings.ToUpper(strings.TrimSpace(spec.Method)) != http.MethodPost || len(spec.Files) != 0 {
		return true, ErrTeamTextFence
	}
	if err := spec.Validate(); err != nil {
		return true, ErrTeamTextFence
	}
	body, contentType, err := ProtocolRequestBody(ctx, config, *spec)
	if err != nil {
		return true, ErrTeamTextFence
	}
	target, err := ProtocolRequestURL(config.BaseURL, *spec)
	if err != nil {
		return true, ErrTeamTextFence
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, target, body)
	if err != nil {
		return true, ErrTeamTextFence
	}
	req.Header.Set("Content-Type", contentType)
	for name, value := range spec.Headers {
		req.Header.Set(name, value)
	}
	outbound.ApplyOutboundHeaders(req, config.Headers)
	if err := ApplyProtocolAuth(req, config, spec.Auth); err != nil {
		return true, ErrTeamTextFence
	}
	requestHash, targetHash, headerHash, err := teamTextWireHashes(req)
	if err != nil {
		return true, err
	}
	var submission model.TeamTextSubmission
	if err := g.repo.DB().WithContext(ctx).Where("task_id = ? AND team_id = ? AND charge_id = ? AND route_run = ? AND state = ?", charge.TaskID, charge.TeamID, charge.ID, charge.RouteRun, model.TeamTextReady).First(&submission).Error; err != nil || submission.ChargeFingerprint != model.TeamGenerationChargeFingerprint(*charge) || submission.RequestFingerprint != requestHash || submission.TargetFingerprint != targetHash || submission.HeaderFingerprint != headerHash {
		return true, ErrTeamTextFence
	}
	return true, nil
}

func teamTextWireHashes(req *http.Request) (string, string, string, error) {
	if req == nil || req.Method != http.MethodPost || req.URL == nil || req.Body == nil {
		return "", "", "", ErrTeamTextFence
	}
	mediaType, _, err := mime.ParseMediaType(req.Header.Get("Content-Type"))
	if err != nil || mediaType != "application/json" {
		return "", "", "", ErrTeamTextFence
	}
	body, err := io.ReadAll(io.LimitReader(req.Body, (1<<20)+1))
	_ = req.Body.Close()
	if err != nil || len(body) == 0 || len(body) > 1<<20 {
		return "", "", "", ErrTeamTextFence
	}
	var payload map[string]any
	if json.Unmarshal(body, &payload) != nil || payload == nil {
		return "", "", "", ErrTeamTextFence
	}
	requestHash, err := textCanonicalDigest(payload)
	if err != nil {
		return "", "", "", err
	}
	headerHash, err := textCanonicalDigest(req.Header)
	if err != nil {
		return "", "", "", err
	}
	req.Body = io.NopCloser(bytes.NewReader(body))
	req.ContentLength = int64(len(body))
	req.GetBody = nil
	return requestHash, textDigest([]byte(req.URL.String())), headerHash, nil
}

func InterceptTeamText(req *http.Request, repo *repository.Repository, consume func(string, []byte)) (bool, []byte, string, error) {
	if req == nil || repo == nil {
		return false, nil, "", ErrTeamTextFence
	}
	guard := NewTeamPricingGuard(repo)
	if guard == nil {
		return true, nil, "", ErrTeamTextFence
	}
	charge, err := guard.charge(req.Context())
	if err != nil {
		return true, nil, "", err
	}
	if charge == nil {
		return false, nil, "", nil
	}
	if charge.Kind != "text" {
		return false, nil, "", nil
	}
	if charge.Status != "reserved" || consume != nil {
		return true, nil, "", ErrTeamTextFence
	}
	requestHash, targetHash, headerHash, err := teamTextWireHashes(req)
	if err != nil {
		return true, nil, "", err
	}
	req = req.WithContext(context.WithValue(req.Context(), binaryNoRedirectContext{}, true))
	token := kernel.NewID()
	claimed := false
	data, responseType, sendErr := doBinaryWithAdmission(req, nil, func() error {
		runtime, _ := RuntimeFromContext(req.Context())
		err := claimTeamTextSend(req.Context(), repo.DB(), *charge, token, requestHash, targetHash, headerHash, runtime.StoryboardSkills)
		claimed = err == nil
		return err
	})
	if !claimed {
		return true, nil, "", sendErr
	}
	state := model.TeamTextUnknown
	result := ""
	var notSent RequestNotSentError
	if errors.As(sendErr, &notSent) {
		state = model.TeamTextNotSent
	} else if sendErr == nil {
		var response map[string]any
		if json.Unmarshal(data, &response) == nil {
			parsed, parseErr := ParseAgentToolPayload(response, "chat-completion")
			text := stringField(parsed, "text")
			if parseErr == nil && strings.TrimSpace(text) != "" {
				encoded, encodeErr := json.Marshal(map[string]any{"mode": "text", "text": text})
				if encodeErr == nil {
					state, result = model.TeamTextReceived, string(encoded)
				}
			}
		}
	}
	persistErr := finishTeamTextSend(repo.DB(), *charge, token, state, result)
	if persistErr != nil {
		return true, nil, "", SubmissionUnknownError{Cause: persistErr}
	}
	if sendErr != nil {
		return true, nil, "", sendErr
	}
	if state != model.TeamTextReceived {
		return true, nil, "", SubmissionUnknownError{Cause: errors.New("文本响应缺少可确认的结果")}
	}
	return true, data, responseType, nil
}

func claimTeamTextSend(ctx context.Context, db *gorm.DB, expected model.TeamGenerationCharge, token, requestHash, targetHash, headerHash string, skills StoryboardSkillSendPort) error {
	return db.WithContext(ctx).Transaction(func(tx *gorm.DB) error {
		locked := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", expected.TeamID).UpdateColumn("team_id", gorm.Expr("team_id"))
		if locked.Error != nil || locked.RowsAffected != 1 {
			return ErrTeamTextFence
		}
		var charge model.TeamGenerationCharge
		if err := tx.Where("id = ? AND team_id = ? AND task_id = ? AND kind = ? AND status = ?", expected.ID, expected.TeamID, expected.TaskID, "text", "reserved").First(&charge).Error; err != nil || model.TeamGenerationChargeFingerprint(charge) != model.TeamGenerationChargeFingerprint(expected) {
			return ErrTeamTextFence
		}
		var task model.Task
		if err := tx.Where("id = ? AND user_id = ? AND route_run = ? AND status = ?", charge.TaskID, charge.TeamID, charge.RouteRun, model.TaskStatusRunning).First(&task).Error; err != nil {
			return ErrTeamTextFence
		}
		operationKey := ""
		if task.ClientOperationID != nil {
			operationKey = *task.ClientOperationID
		}
		var storyboardRuns int64
		if err := tx.Model(&model.TeamCanvasStoryboardRun{}).Where("team_id = ? AND (task_id = ? OR charge_id = ?)", charge.TeamID, charge.TaskID, charge.ID).Count(&storyboardRuns).Error; err != nil {
			return ErrTeamTextFence
		}
		if storyboardRuns != 0 || strings.HasPrefix(operationKey, "team-storyboard:") {
			if storyboardRuns != 1 || skills == nil || skills.ValidateStoryboardSkillSendTx(ctx, tx, charge, task, operationKey) != nil {
				return ErrTeamTextFence
			}
		} else {
			validator, ok := skills.(TeamTextReferenceSendPort)
			if !ok || validator.ValidateTeamTextReferenceSendTx(ctx, tx, charge, task, operationKey) != nil {
				return ErrTeamTextFence
			}
		}
		updated := tx.Model(&model.TeamTextSubmission{}).Where("task_id = ? AND team_id = ? AND charge_id = ? AND route_run = ? AND state = ? AND charge_fingerprint = ? AND request_fingerprint = ? AND target_fingerprint = ? AND header_fingerprint = ?", charge.TaskID, charge.TeamID, charge.ID, charge.RouteRun, model.TeamTextReady, model.TeamGenerationChargeFingerprint(charge), requestHash, targetHash, headerHash).Updates(map[string]any{"state": model.TeamTextSending, "send_token": token})
		if updated.Error != nil || updated.RowsAffected != 1 {
			return ErrTeamTextFence
		}
		return nil
	})
}

func finishTeamTextSend(db *gorm.DB, charge model.TeamGenerationCharge, token, state, result string) error {
	return db.Transaction(func(tx *gorm.DB) error {
		locked := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", charge.TeamID).UpdateColumn("team_id", gorm.Expr("team_id"))
		if locked.Error != nil || locked.RowsAffected != 1 {
			return ErrTeamTextFence
		}
		updated := tx.Model(&model.TeamTextSubmission{}).Where("task_id = ? AND team_id = ? AND charge_id = ? AND route_run = ? AND state = ? AND send_token = ?", charge.TaskID, charge.TeamID, charge.ID, charge.RouteRun, model.TeamTextSending, token).Updates(map[string]any{"state": state, "result_json": result, "send_token": ""})
		if updated.Error != nil || updated.RowsAffected != 1 {
			return ErrTeamTextFence
		}
		return nil
	})
}

func TeamTextDefinitelyNotSent(tx *gorm.DB, charge model.TeamGenerationCharge) (bool, error) {
	if charge.Kind != "text" {
		return false, nil
	}
	blocked, err := TeamTextRefundBlocked(tx, charge)
	if err != nil || blocked {
		return false, err
	}
	return true, nil
}

func TeamTextRefundBlocked(tx *gorm.DB, charge model.TeamGenerationCharge) (bool, error) {
	if charge.Kind != "text" {
		return false, nil
	}
	var submission model.TeamTextSubmission
	if err := tx.Where("task_id = ? AND team_id = ? AND charge_id = ? AND route_run = ?", charge.TaskID, charge.TeamID, charge.ID, charge.RouteRun).First(&submission).Error; err != nil {
		if errors.Is(err, gorm.ErrRecordNotFound) {
			return true, nil
		}
		return true, err
	}
	if submission.ChargeFingerprint != model.TeamGenerationChargeFingerprint(charge) {
		return true, nil
	}
	if submission.State != model.TeamTextReady && submission.State != model.TeamTextNotSent {
		return true, nil
	}
	var attempts int64
	if err := tx.Model(&model.RouteAttempt{}).Where("task_id = ? AND route_run = ? AND (dispatch_state IN ? OR provider_request_id <> '')", charge.TaskID, charge.RouteRun, []string{"accepted", "submission_unknown"}).Count(&attempts).Error; err != nil || attempts != 0 {
		return true, err
	}
	var receipts int64
	if err := tx.Model(&model.ApiCallLog{}).Where("task_id = ? AND user_id = ? AND method = ? AND (status_code > 0 OR provider_request_id <> '')", charge.TaskID, charge.TeamID, "POST").Count(&receipts).Error; err != nil {
		return true, err
	}
	return receipts != 0, nil
}
