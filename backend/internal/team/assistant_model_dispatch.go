package team

import (
	"bufio"
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"mime"
	"net/http"
	"strings"
	"time"

	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/outbound"

	"gorm.io/gorm"
	"gorm.io/gorm/clause"
)

const assistantResponseLimit = 4 << 20

var assistantWireFields = map[string]bool{
	"model": true, "messages": true, "stream": true, "stream_options": true, "store": true,
	"max_tokens": true, "max_completion_tokens": true, "n": true, "best_of": true,
	"tools": true, "tool_choice": true, "parallel_tool_calls": true, "functions": true,
	"function_call": true, "temperature": true, "top_p": true, "stop": true,
	"presence_penalty": true, "frequency_penalty": true, "seed": true,
	"response_format": true, "reasoning_effort": true, "verbosity": true,
	"service_tier": true, "prompt_cache_key": true, "metadata": true, "user": true,
	"logprobs": true, "top_logprobs": true, "logit_bias": true,
}

type AssistantModelReservation struct {
	CallID   string `json:"callId"`
	TaskID   string `json:"taskId"`
	Points   int64  `json:"points"`
	State    string `json:"state"`
	Replayed bool   `json:"replayed"`
}

type AssistantModelResponse struct {
	Body        []byte
	ContentType string
	Replayed    bool
}

type AssistantModelCallStatus struct {
	CallID       string `json:"callId"`
	ModelKey     string `json:"modelKey"`
	Points       int64  `json:"points"`
	State        string `json:"state"`
	ChargeStatus string `json:"chargeStatus"`
}

func (s *AssistantCanvas) ModelCallStatuses(ctx context.Context, token string) ([]AssistantModelCallStatus, error) {
	statuses := []AssistantModelCallStatus{}
	err := s.withTurn(ctx, token, false, false, func(tx *gorm.DB, _ *canvas.Service, member model.TeamMember, _ model.TeamAssistantTurn) error {
		var calls []model.TeamAssistantModelCall
		if err := tx.Where("turn_id = ? AND team_id = ? AND member_id = ? AND canvas_id = ?", s.turnID, member.TeamID, member.ID, s.canvasID).Order("created_at, call_id").Find(&calls).Error; err != nil {
			return err
		}
		for _, call := range calls {
			var proposal model.TeamAssistantModelProposal
			var charge model.TeamGenerationCharge
			var submission model.TeamTextSubmission
			if tx.Where("turn_id = ? AND call_id = ? AND state = ?", s.turnID, call.CallID, "reserved").First(&proposal).Error != nil ||
				tx.Where("id = ? AND team_id = ? AND member_id = ? AND canvas_id = ? AND task_id = ? AND kind = ?", call.ChargeID, member.TeamID, member.ID, s.canvasID, call.TaskID, "text").First(&charge).Error != nil ||
				charge.Points != proposal.Points || charge.ModelKey != proposal.ModelKey || charge.RateRevision != proposal.RateRevision || charge.ConfigRevision != proposal.ConfigRevision || charge.CanvasRevision != proposal.CanvasRevision || charge.RequestHash != proposal.RequestFingerprint ||
				tx.Where("task_id = ? AND team_id = ? AND charge_id = ?", call.TaskID, member.TeamID, charge.ID).First(&submission).Error != nil || submission.State != call.State || submission.RouteRun != charge.RouteRun ||
				submission.ChargeFingerprint != model.TeamGenerationChargeFingerprint(charge) || submission.InputFingerprint != proposal.InputFingerprint || submission.RequestFingerprint != proposal.RequestFingerprint || submission.TargetFingerprint != proposal.TargetFingerprint || submission.HeaderFingerprint != proposal.HeaderFingerprint || submission.MaxOutputTokens != proposal.MaxOutputTokens ||
				(call.State == model.TeamTextSending && (call.SendToken == "" || call.SendToken != submission.SendToken)) ||
				(call.State == model.TeamTextReceived && (call.ResponseHash != assistantDigest([]byte(call.ResponseBody)) || !assistantCompleteStream([]byte(call.ResponseBody), call.ResponseType))) ||
				!((call.State == model.TeamTextReceived && charge.Status == "settled") || (call.State == model.TeamTextNotSent && charge.Status == "refunded") ||
					((call.State == model.TeamTextReady || call.State == model.TeamTextSending || call.State == model.TeamTextUnknown) && charge.Status == "reserved")) {
				return operations.Conflict("model_receipt_unavailable", "模型调用记录不完整，请核对积分记录", nil)
			}
			statuses = append(statuses, AssistantModelCallStatus{CallID: call.CallID, ModelKey: charge.ModelKey, Points: charge.Points, State: call.State, ChargeStatus: charge.Status})
		}
		return nil
	})
	return statuses, err
}

func assistantDigest(value []byte) string {
	sum := sha256.Sum256(value)
	return hex.EncodeToString(sum[:])
}

func assistantCompactWire(raw json.RawMessage) ([]byte, error) {
	if len(raw) == 0 || len(raw) > 8<<20 || !assistantUniqueJSONKeys(raw) {
		return nil, ErrGenerationMode
	}
	var compact bytes.Buffer
	if err := json.Compact(&compact, raw); err != nil {
		return nil, ErrGenerationMode
	}
	return compact.Bytes(), nil
}

func assistantModelWireRequest(ctx context.Context, config generation.Config, request AssistantModelRequest) (*http.Request, model.TeamTextSubmission, error) {
	wire, err := assistantCompactWire(request.Wire)
	channel, modelID := modelcatalog.SplitModelKey(request.ModelKey)
	if err != nil || channel == "" || modelID == "" || config.Model != modelID || (config.ChannelID != "" && config.ChannelID != channel) || config.InterfaceType != string(model.ChannelInterfaceChatCompletion) || strings.TrimSpace(config.APIKey) == "" || request.MaxOutputTokens < 1 {
		return nil, model.TeamTextSubmission{}, ErrGenerationMode
	}
	var payload map[string]json.RawMessage
	if json.Unmarshal(wire, &payload) != nil || payload == nil {
		return nil, model.TeamTextSubmission{}, ErrGenerationMode
	}
	for key := range payload {
		if !assistantWireFields[key] {
			return nil, model.TeamTextSubmission{}, ErrGenerationMode
		}
	}
	var name string
	var stream bool
	var messages []json.RawMessage
	if json.Unmarshal(payload["model"], &name) != nil || name != modelID || json.Unmarshal(payload["stream"], &stream) != nil || !stream || json.Unmarshal(payload["messages"], &messages) != nil || !assistantTextMessages(messages) {
		return nil, model.TeamTextSubmission{}, ErrGenerationMode
	}
	outputFields := 0
	for _, key := range []string{"max_tokens", "max_completion_tokens"} {
		if value, ok := payload[key]; ok {
			outputFields++
			var output int
			if json.Unmarshal(value, &output) != nil || output != request.MaxOutputTokens {
				return nil, model.TeamTextSubmission{}, ErrGenerationMode
			}
		}
	}
	if outputFields != 1 {
		return nil, model.TeamTextSubmission{}, ErrGenerationMode
	}
	if value, ok := payload["store"]; ok && !bytes.Equal(bytes.TrimSpace(value), []byte("false")) {
		return nil, model.TeamTextSubmission{}, ErrGenerationMode
	}
	for _, key := range []string{"n", "best_of"} {
		if value, ok := payload[key]; ok {
			var count int
			if json.Unmarshal(value, &count) != nil || count != 1 {
				return nil, model.TeamTextSubmission{}, ErrGenerationMode
			}
		}
	}
	target := generation.TextRequestURL(config.BaseURL, model.ChannelInterfaceType(config.InterfaceType))
	wireRequest, err := http.NewRequestWithContext(ctx, http.MethodPost, target, bytes.NewReader(wire))
	if err != nil || wireRequest.URL == nil || wireRequest.URL.User != nil || wireRequest.URL.Fragment != "" || wireRequest.URL.Hostname() == "" || (wireRequest.URL.Scheme != "http" && wireRequest.URL.Scheme != "https") {
		return nil, model.TeamTextSubmission{}, ErrGenerationMode
	}
	headers, err := outbound.NormalizeOutboundHeaders(config.Headers)
	if err != nil {
		return nil, model.TeamTextSubmission{}, ErrGenerationMode
	}
	generation.ApplyAuth(wireRequest, config)
	wireRequest.Header.Set("Content-Type", "application/json")
	outbound.ApplyOutboundHeaders(wireRequest, headers)
	outbound.ApplyDefaultOutboundHeaders(wireRequest)
	wireRequest.GetBody = nil
	encodedHeaders, err := json.Marshal(wireRequest.Header)
	if err != nil {
		return nil, model.TeamTextSubmission{}, err
	}
	digest := assistantDigest(wire)
	return wireRequest, model.TeamTextSubmission{InputFingerprint: digest, RequestFingerprint: digest,
		TargetFingerprint: assistantDigest([]byte(wireRequest.URL.String())), HeaderFingerprint: assistantDigest(encodedHeaders),
		MaxOutputTokens: request.MaxOutputTokens, State: model.TeamTextReady}, nil
}

func assistantTextMessages(messages []json.RawMessage) bool {
	if len(messages) == 0 {
		return false
	}
	allowed := map[string]bool{"role": true, "content": true, "name": true, "tool_calls": true, "tool_call_id": true,
		"function_call": true, "refusal": true, "reasoning": true, "reasoning_content": true, "reasoning_details": true}
	for _, raw := range messages {
		var message map[string]json.RawMessage
		var role string
		if json.Unmarshal(raw, &message) != nil || message == nil || json.Unmarshal(message["role"], &role) != nil ||
			(role != "system" && role != "developer" && role != "user" && role != "assistant" && role != "tool" && role != "function") {
			return false
		}
		for key := range message {
			if !allowed[key] {
				return false
			}
		}
		content := message["content"]
		if len(content) == 0 || string(content) == "null" {
			if role != "assistant" || (len(message["tool_calls"]) == 0 && len(message["function_call"]) == 0) {
				return false
			}
			continue
		}
		var text string
		if json.Unmarshal(content, &text) == nil {
			continue
		}
		var parts []map[string]json.RawMessage
		if json.Unmarshal(content, &parts) != nil || len(parts) == 0 {
			return false
		}
		for _, part := range parts {
			var kind string
			if len(part) != 2 || json.Unmarshal(part["type"], &kind) != nil {
				return false
			}
			switch kind {
			case "text":
				if json.Unmarshal(part["text"], &text) != nil {
					return false
				}
			case "image_url":
				if role != "user" {
					return false
				}
				if _, err := assistantWireImage(part["image_url"]); err != nil {
					return false
				}
			case "input_audio":
				if role != "user" {
					return false
				}
				if _, err := assistantWireAudio(part["input_audio"]); err != nil {
					return false
				}
			default:
				return false
			}
		}
	}
	return true
}

func assistantRequestMatches(saved model.TeamAssistantModelProposal, request AssistantModelRequest, confirmed AssistantModelQuote) bool {
	wire, err := assistantCompactWire(request.Wire)
	return err == nil && request.Prompt == "" && saved.TurnID != "" && saved.CallID == request.CallID && saved.ModelKey == request.ModelKey &&
		saved.CanvasRevision == request.CanvasRevision && saved.MaxOutputTokens == request.MaxOutputTokens &&
		saved.PromptHash == assistantDigest(wire) && saved.InputFingerprint == assistantDigest(wire) &&
		confirmed.CallID == saved.CallID && confirmed.ModelKey == saved.ModelKey && confirmed.CanvasRevision == saved.CanvasRevision &&
		confirmed.ConfigRevision == saved.ConfigRevision && confirmed.RateRevision == saved.RateRevision &&
		confirmed.Points == saved.Points && confirmed.MaxOutputTokens == saved.MaxOutputTokens
}

func assistantModelCallView(call model.TeamAssistantModelCall, points int64, replayed bool) AssistantModelReservation {
	return AssistantModelReservation{CallID: call.CallID, TaskID: call.TaskID, Points: points, State: call.State, Replayed: replayed}
}

func (s *AssistantCanvas) lockAssistantModelAuthority(tx *gorm.DB, token string, member model.TeamMember, write, open bool) (model.TeamMember, error) {
	var current model.TeamMember
	lock := clause.Locking{Strength: "UPDATE"}
	if err := tx.Clauses(lock).Where("id = ? AND team_id = ? AND active = ?", member.ID, s.teamID, true).First(&current).Error; err != nil {
		return current, ErrCredentials
	}
	if write && current.Role != RoleAdmin && current.Role != RoleEditor {
		return current, ErrForbidden
	}
	if !write && current.Role != RoleAdmin && current.Role != RoleEditor && current.Role != RoleViewer {
		return current, ErrForbidden
	}
	var session model.TeamSession
	if err := tx.Clauses(lock).Where("secret_hash = ? AND member_id = ? AND expires_at > ?", secretHash(token), member.ID, time.Now().UTC()).First(&session).Error; err != nil {
		return current, ErrCredentials
	}
	var turn model.TeamAssistantTurn
	if err := tx.Clauses(lock).Where("id = ? AND team_id = ? AND member_id = ? AND canvas_id = ? AND permission = ?", s.turnID, s.teamID, member.ID, s.canvasID, s.permission).First(&turn).Error; err != nil {
		return current, ErrForbidden
	}
	if open && turn.State != "open" {
		return current, operations.PermissionDenied("team_turn_closed", "团队助手回合已结束")
	}
	return current, nil
}

func (s *AssistantCanvas) ReserveAssistantModel(ctx context.Context, token string, generator *Generation, request AssistantModelRequest, confirmed AssistantModelQuote) (AssistantModelReservation, error) {
	var view AssistantModelReservation
	err := s.withTurn(ctx, token, false, true, func(tx *gorm.DB, service *canvas.Service, member model.TeamMember, _ model.TeamAssistantTurn) error {
		locked := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", member.TeamID).UpdateColumn("team_id", gorm.Expr("team_id"))
		if locked.Error != nil || locked.RowsAffected != 1 {
			return ErrForbidden
		}
		member, err := s.lockAssistantModelAuthority(tx, token, member, true, true)
		if err != nil {
			return err
		}
		if err := assistantSessionBinding(tx, s.turnID, request.SessionID); err != nil {
			return operations.PermissionDenied("team_session_scope_denied", "回合不属于当前对话")
		}
		var proposal model.TeamAssistantModelProposal
		if err := tx.Where("turn_id = ? AND call_id = ?", s.turnID, request.CallID).First(&proposal).Error; err != nil {
			return err
		}
		if !assistantRequestMatches(proposal, request, confirmed) {
			return operations.Conflict("model_quote_changed", "请求或报价已变化，请重新报价", nil)
		}
		var previous model.TeamAssistantModelCall
		err = tx.Where("turn_id = ? AND call_id = ?", s.turnID, request.CallID).First(&previous).Error
		if err == nil {
			var charge model.TeamGenerationCharge
			if previous.TeamID != member.TeamID || previous.MemberID != member.ID || previous.CanvasID != s.canvasID || previous.SessionHash != secretHash(token) ||
				tx.Where("id = ? AND team_id = ? AND member_id = ? AND task_id = ?", previous.ChargeID, member.TeamID, member.ID, previous.TaskID).First(&charge).Error != nil || charge.Points != proposal.Points {
				return ErrForbidden
			}
			view = assistantModelCallView(previous, charge.Points, true)
			return nil
		}
		if !errors.Is(err, gorm.ErrRecordNotFound) {
			return err
		}
		if proposal.State != "confirmed_unreserved" {
			return operations.PermissionDenied("model_confirmation_required", "请先确认本次模型积分")
		}
		current, err := s.inspectAssistantModelProposal(tx, service, member, generator, request)
		if err != nil {
			return err
		}
		if !assistantModelProposalMatches(proposal, current) {
			return operations.Conflict("model_quote_changed", "请求或报价已变化，请重新报价", nil)
		}
		if err := checkMemberPointLimit(tx, member.TeamID, member.ID, proposal.Points); err != nil {
			return err
		}
		updated := tx.Model(&model.TeamPointAccount{}).Where("team_id = ? AND balance >= ?", member.TeamID, proposal.Points).Update("balance", gorm.Expr("balance - ?", proposal.Points))
		if updated.Error != nil {
			return updated.Error
		}
		if updated.RowsAffected != 1 {
			return ErrGenerationFunds
		}
		taskID, chargeID := kernel.NewID(), kernel.NewID()
		operationID := "assistant:" + assistantDigest([]byte(s.turnID+"\x00"+request.CallID))
		task := model.Task{ID: taskID, UserID: member.TeamID, ProjectID: s.canvasID, Type: "assistant_model", Status: model.TaskStatusTextReplay, Stage: "助手模型调用", Model: proposal.ModelKey, RouteRun: 1}
		charge := model.TeamGenerationCharge{ID: chargeID, TeamID: member.TeamID, MemberID: member.ID, OperationID: operationID,
			RequestHash: proposal.RequestFingerprint, CanvasID: s.canvasID, TaskID: taskID, RouteRun: 1, Status: "reserved", Kind: "text",
			ModelKey: proposal.ModelKey, Points: proposal.Points, RateRevision: proposal.RateRevision, ConfigRevision: proposal.ConfigRevision, CanvasRevision: proposal.CanvasRevision}
		submission := model.TeamTextSubmission{TaskID: taskID, TeamID: member.TeamID, ChargeID: chargeID, RouteRun: 1,
			ChargeFingerprint: model.TeamGenerationChargeFingerprint(charge), InputFingerprint: proposal.InputFingerprint,
			RequestFingerprint: proposal.RequestFingerprint, TargetFingerprint: proposal.TargetFingerprint,
			HeaderFingerprint: proposal.HeaderFingerprint, MaxOutputTokens: proposal.MaxOutputTokens, State: model.TeamTextReady}
		call := model.TeamAssistantModelCall{TurnID: s.turnID, CallID: request.CallID, TeamID: member.TeamID, MemberID: member.ID,
			CanvasID: s.canvasID, SessionHash: secretHash(token), TaskID: taskID, ChargeID: chargeID, State: model.TeamTextReady}
		for _, value := range []any{&task, &charge, &submission, &call, &model.TeamPointEvent{ID: kernel.NewID(), TeamID: member.TeamID, OperationID: "generation-reserve:" + chargeID, ChargeID: chargeID, MemberID: member.ID, ActorID: member.ID, Kind: "reserve", Amount: -proposal.Points}} {
			if err := tx.Create(value).Error; err != nil {
				return err
			}
		}
		updated = tx.Model(&model.TeamAssistantModelProposal{}).Where("turn_id = ? AND call_id = ? AND state = ?", s.turnID, request.CallID, "confirmed_unreserved").Update("state", "reserved")
		if updated.Error != nil || updated.RowsAffected != 1 {
			return ErrGenerationChanged
		}
		view = assistantModelCallView(call, proposal.Points, false)
		return nil
	})
	return view, err
}

func (s *AssistantCanvas) DispatchAssistantModel(ctx context.Context, token string, generator *Generation, request AssistantModelRequest, confirmed AssistantModelQuote) (AssistantModelResponse, error) {
	var call model.TeamAssistantModelCall
	var proposal model.TeamAssistantModelProposal
	var wireRequest *http.Request
	var replay AssistantModelResponse
	err := s.withTurn(ctx, token, false, true, func(tx *gorm.DB, service *canvas.Service, member model.TeamMember, _ model.TeamAssistantTurn) error {
		if err := assistantSessionBinding(tx, s.turnID, request.SessionID); err != nil {
			return operations.PermissionDenied("team_session_scope_denied", "回合不属于当前对话")
		}
		if err := tx.Where("turn_id = ? AND call_id = ?", s.turnID, request.CallID).First(&proposal).Error; err != nil || !assistantRequestMatches(proposal, request, confirmed) {
			return operations.PermissionDenied("model_confirmation_required", "本次模型请求尚未确认并预留积分")
		}
		if err := tx.Where("turn_id = ? AND call_id = ? AND team_id = ? AND member_id = ? AND canvas_id = ? AND session_hash = ?", s.turnID, request.CallID, member.TeamID, member.ID, s.canvasID, secretHash(token)).First(&call).Error; err != nil {
			return operations.PermissionDenied("model_confirmation_required", "本次模型请求尚未确认并预留积分")
		}
		if call.State == model.TeamTextReceived {
			var charge model.TeamGenerationCharge
			var submission model.TeamTextSubmission
			var task model.Task
			if proposal.State != "reserved" || tx.Where("id = ? AND team_id = ? AND member_id = ? AND task_id = ? AND canvas_id = ? AND kind = ? AND status = ?", call.ChargeID, member.TeamID, member.ID, call.TaskID, s.canvasID, "text", "settled").First(&charge).Error != nil ||
				charge.Points != proposal.Points || charge.ModelKey != proposal.ModelKey || charge.RateRevision != proposal.RateRevision || charge.ConfigRevision != proposal.ConfigRevision || charge.CanvasRevision != proposal.CanvasRevision || charge.RequestHash != proposal.RequestFingerprint ||
				tx.Where("task_id = ? AND team_id = ? AND charge_id = ? AND route_run = ? AND state = ? AND charge_fingerprint = ? AND request_fingerprint = ?", call.TaskID, member.TeamID, charge.ID, charge.RouteRun, model.TeamTextReceived, model.TeamGenerationChargeFingerprint(charge), proposal.RequestFingerprint).First(&submission).Error != nil ||
				tx.Where("id = ? AND user_id = ? AND project_id = ? AND type = ? AND status = ? AND route_run = ?", call.TaskID, member.TeamID, s.canvasID, "assistant_model", model.TaskStatusSucceeded, charge.RouteRun).First(&task).Error != nil || call.ResponseHash != assistantDigest([]byte(call.ResponseBody)) || !assistantCompleteStream([]byte(call.ResponseBody), call.ResponseType) {
				return operations.Conflict("model_receipt_unavailable", "模型结果回执不完整，禁止重复发送", nil)
			}
			replay = AssistantModelResponse{Body: []byte(call.ResponseBody), ContentType: call.ResponseType, Replayed: true}
			return nil
		}
		if call.State != model.TeamTextReady || proposal.State != "reserved" {
			return operations.Conflict("model_dispatch_pending", "模型请求已发送或无法确认结果，禁止重复发送", nil)
		}
		current, err := s.inspectAssistantModelProposal(tx, service, member, generator, request)
		if errors.Is(err, ErrForbidden) {
			return err
		}
		if err != nil || !assistantModelProposalMatches(proposal, current) {
			return operations.Conflict("model_quote_changed", "请求或报价已变化，请重新确认", nil)
		}
		domain, ok := generator.binder.BindDomain(tx).(textGenerationDomain)
		if !ok {
			return ErrGenerationMode
		}
		config, revision, err := domain.TeamTextModel(request.ModelKey)
		if err != nil || revision != proposal.ConfigRevision {
			return ErrGenerationChanged
		}
		wireRequest, _, err = assistantModelWireRequest(ctx, config, request)
		return err
	})
	if err != nil || replay.Replayed {
		return replay, err
	}
	sendToken := kernel.NewID()
	claimed := false
	data, contentType, sendErr := generation.DoBinaryWithDispatchAdmission(wireRequest, func() error {
		err := s.claimAssistantModelSend(ctx, token, generator, request, confirmed, call, proposal, sendToken, wireRequest)
		claimed = err == nil
		return err
	})
	if !claimed {
		return AssistantModelResponse{}, sendErr
	}
	state := model.TeamTextUnknown
	var notSent generation.RequestNotSentError
	if errors.As(sendErr, &notSent) {
		state = model.TeamTextNotSent
	} else if sendErr == nil && assistantCompleteStream(data, contentType) {
		state = model.TeamTextReceived
	}
	if err := s.finishAssistantModelSend(call, sendToken, state, data, contentType); err != nil {
		return AssistantModelResponse{}, generation.SubmissionUnknownError{Cause: err}
	}
	if state == model.TeamTextNotSent {
		return AssistantModelResponse{}, generation.RequestNotSentError{Cause: errors.New("助手模型请求未发送")}
	}
	if state != model.TeamTextReceived {
		return AssistantModelResponse{}, generation.SubmissionUnknownError{Cause: errors.New("助手模型响应未完整结束")}
	}
	return AssistantModelResponse{Body: data, ContentType: contentType}, nil
}

func (s *AssistantCanvas) claimAssistantModelSend(ctx context.Context, token string, generator *Generation, request AssistantModelRequest, confirmed AssistantModelQuote, expected model.TeamAssistantModelCall, proposal model.TeamAssistantModelProposal, sendToken string, wireRequest *http.Request) error {
	return s.withTurn(ctx, token, false, true, func(tx *gorm.DB, service *canvas.Service, member model.TeamMember, _ model.TeamAssistantTurn) error {
		locked := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", member.TeamID).UpdateColumn("team_id", gorm.Expr("team_id"))
		if locked.Error != nil || locked.RowsAffected != 1 {
			return ErrForbidden
		}
		member, err := s.lockAssistantModelAuthority(tx, token, member, true, true)
		if err != nil {
			return err
		}
		var saved model.TeamAssistantModelProposal
		if err := tx.Where("turn_id = ? AND call_id = ? AND state = ?", s.turnID, request.CallID, "reserved").First(&saved).Error; err != nil || !assistantRequestMatches(saved, request, confirmed) || !assistantModelProposalMatches(saved, proposal) {
			return ErrGenerationChanged
		}
		current, err := s.inspectAssistantModelProposal(tx, service, member, generator, request)
		if err != nil || !assistantModelProposalMatches(saved, current) {
			return ErrGenerationChanged
		}
		encodedHeaders, err := json.Marshal(wireRequest.Header)
		if err != nil || saved.TargetFingerprint != assistantDigest([]byte(wireRequest.URL.String())) || saved.HeaderFingerprint != assistantDigest(encodedHeaders) {
			return ErrGenerationChanged
		}
		var charge model.TeamGenerationCharge
		if err := tx.Where("id = ? AND team_id = ? AND member_id = ? AND canvas_id = ? AND task_id = ? AND status = ? AND kind = ?", expected.ChargeID, member.TeamID, member.ID, s.canvasID, expected.TaskID, "reserved", "text").First(&charge).Error; err != nil || charge.Points != saved.Points || charge.ModelKey != saved.ModelKey || charge.RateRevision != saved.RateRevision || charge.ConfigRevision != saved.ConfigRevision || charge.CanvasRevision != saved.CanvasRevision || charge.RequestHash != saved.RequestFingerprint {
			return ErrGenerationChanged
		}
		var task model.Task
		if err := tx.Where("id = ? AND user_id = ? AND project_id = ? AND type = ? AND status = ? AND route_run = ?", expected.TaskID, member.TeamID, s.canvasID, "assistant_model", model.TaskStatusTextReplay, charge.RouteRun).First(&task).Error; err != nil {
			return ErrGenerationChanged
		}
		updated := tx.Model(&model.TeamTextSubmission{}).Where("task_id = ? AND team_id = ? AND charge_id = ? AND route_run = ? AND state = ? AND charge_fingerprint = ? AND input_fingerprint = ? AND request_fingerprint = ? AND target_fingerprint = ? AND header_fingerprint = ? AND max_output_tokens = ?", expected.TaskID, member.TeamID, charge.ID, charge.RouteRun, model.TeamTextReady, model.TeamGenerationChargeFingerprint(charge), saved.InputFingerprint, saved.RequestFingerprint, saved.TargetFingerprint, saved.HeaderFingerprint, saved.MaxOutputTokens).Updates(map[string]any{"state": model.TeamTextSending, "send_token": sendToken})
		if updated.Error != nil || updated.RowsAffected != 1 {
			return ErrGenerationChanged
		}
		updated = tx.Model(&model.TeamAssistantModelCall{}).Where("turn_id = ? AND call_id = ? AND team_id = ? AND member_id = ? AND canvas_id = ? AND session_hash = ? AND task_id = ? AND charge_id = ? AND state = ?", s.turnID, request.CallID, member.TeamID, member.ID, s.canvasID, secretHash(token), expected.TaskID, charge.ID, model.TeamTextReady).Updates(map[string]any{"state": model.TeamTextSending, "send_token": sendToken})
		if updated.Error != nil || updated.RowsAffected != 1 {
			return ErrGenerationChanged
		}
		return nil
	})
}

func (s *AssistantCanvas) finishAssistantModelSend(call model.TeamAssistantModelCall, sendToken, state string, data []byte, contentType string) error {
	return s.workspace.db.Transaction(func(tx *gorm.DB) error {
		locked := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", call.TeamID).UpdateColumn("team_id", gorm.Expr("team_id"))
		if locked.Error != nil || locked.RowsAffected != 1 {
			return ErrForbidden
		}
		var charge model.TeamGenerationCharge
		if err := tx.Where("id = ? AND team_id = ? AND member_id = ? AND task_id = ? AND status = ?", call.ChargeID, call.TeamID, call.MemberID, call.TaskID, "reserved").First(&charge).Error; err != nil {
			return ErrGenerationChanged
		}
		values := map[string]any{"state": state, "send_token": ""}
		if state == model.TeamTextReceived {
			values["response_body"], values["response_type"], values["response_hash"] = string(data), contentType, assistantDigest(data)
		}
		updated := tx.Model(&model.TeamAssistantModelCall{}).Where("turn_id = ? AND call_id = ? AND task_id = ? AND charge_id = ? AND state = ? AND send_token = ?", call.TurnID, call.CallID, call.TaskID, call.ChargeID, model.TeamTextSending, sendToken).Updates(values)
		if updated.Error != nil || updated.RowsAffected != 1 {
			return ErrGenerationChanged
		}
		updated = tx.Model(&model.TeamTextSubmission{}).Where("task_id = ? AND team_id = ? AND charge_id = ? AND state = ? AND send_token = ? AND charge_fingerprint = ?", call.TaskID, call.TeamID, call.ChargeID, model.TeamTextSending, sendToken, model.TeamGenerationChargeFingerprint(charge)).Updates(map[string]any{"state": state, "send_token": ""})
		if updated.Error != nil || updated.RowsAffected != 1 {
			return ErrGenerationChanged
		}
		if state == model.TeamTextUnknown {
			return nil
		}
		status, chargeStatus := model.TaskStatusSucceeded, "settled"
		if state == model.TeamTextNotSent {
			status, chargeStatus = model.TaskStatusFailed, "refunded"
		}
		updated = tx.Model(&model.Task{}).Where("id = ? AND user_id = ? AND project_id = ? AND type = ? AND status = ? AND route_run = ?", call.TaskID, call.TeamID, call.CanvasID, "assistant_model", model.TaskStatusTextReplay, charge.RouteRun).Updates(map[string]any{"status": status, "completed_at": time.Now().UTC()})
		if updated.Error != nil || updated.RowsAffected != 1 {
			return ErrGenerationChanged
		}
		return finalizeCharge(tx, charge, chargeStatus, "generation-"+chargeStatus+":"+charge.ID, call.MemberID, "")
	})
}

func (s *AssistantCanvas) CancelAssistantModelReservation(ctx context.Context, token, callID string) (AssistantModelReservation, error) {
	var view AssistantModelReservation
	err := s.withTurn(ctx, token, false, false, func(tx *gorm.DB, _ *canvas.Service, member model.TeamMember, _ model.TeamAssistantTurn) error {
		locked := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", member.TeamID).UpdateColumn("team_id", gorm.Expr("team_id"))
		if locked.Error != nil || locked.RowsAffected != 1 {
			return ErrForbidden
		}
		member, err := s.lockAssistantModelAuthority(tx, token, member, false, false)
		if err != nil {
			return err
		}
		var call model.TeamAssistantModelCall
		if err := tx.Where("turn_id = ? AND call_id = ? AND team_id = ? AND member_id = ? AND canvas_id = ? AND session_hash = ?", s.turnID, callID, member.TeamID, member.ID, s.canvasID, secretHash(token)).First(&call).Error; err != nil {
			return ErrForbidden
		}
		var charge model.TeamGenerationCharge
		if err := tx.Where("id = ? AND team_id = ? AND member_id = ? AND task_id = ?", call.ChargeID, member.TeamID, member.ID, call.TaskID).First(&charge).Error; err != nil {
			return ErrGenerationChanged
		}
		if call.State == model.TeamTextNotSent && charge.Status == "refunded" {
			view = assistantModelCallView(call, charge.Points, true)
			return nil
		}
		if call.State != model.TeamTextReady || charge.Status != "reserved" {
			return operations.Conflict("model_dispatch_pending", "模型请求已发送或无法确认结果，不能退款", nil)
		}
		updated := tx.Model(&model.TeamAssistantModelCall{}).Where("turn_id = ? AND call_id = ? AND state = ?", call.TurnID, call.CallID, model.TeamTextReady).Update("state", model.TeamTextNotSent)
		if updated.Error != nil || updated.RowsAffected != 1 {
			return ErrGenerationChanged
		}
		updated = tx.Model(&model.TeamTextSubmission{}).Where("task_id = ? AND team_id = ? AND charge_id = ? AND state = ? AND charge_fingerprint = ?", call.TaskID, call.TeamID, charge.ID, model.TeamTextReady, model.TeamGenerationChargeFingerprint(charge)).Update("state", model.TeamTextNotSent)
		if updated.Error != nil || updated.RowsAffected != 1 {
			return ErrGenerationChanged
		}
		updated = tx.Model(&model.Task{}).Where("id = ? AND user_id = ? AND type = ? AND status = ?", call.TaskID, call.TeamID, "assistant_model", model.TaskStatusTextReplay).Updates(map[string]any{"status": model.TaskStatusCancelled, "completed_at": time.Now().UTC()})
		if updated.Error != nil || updated.RowsAffected != 1 {
			return ErrGenerationChanged
		}
		if err := finalizeCharge(tx, charge, "refunded", "generation-refunded:"+charge.ID, member.ID, ""); err != nil {
			return err
		}
		call.State = model.TeamTextNotSent
		view = assistantModelCallView(call, charge.Points, false)
		return nil
	})
	return view, err
}

func assistantCompleteStream(data []byte, contentType string) bool {
	mediaType, _, err := mime.ParseMediaType(contentType)
	if len(data) == 0 || len(data) > assistantResponseLimit || err != nil || mediaType != "text/event-stream" {
		return false
	}
	scanner := bufio.NewScanner(bytes.NewReader(data))
	scanner.Buffer(make([]byte, 4096), 1<<20)
	var event []string
	finished, done := false, false
	consume := func() bool {
		if len(event) == 0 {
			return true
		}
		text := strings.Join(event, "\n")
		event = nil
		if done {
			return false
		}
		if text == "[DONE]" {
			done = true
			return true
		}
		var item struct {
			Choices []struct {
				FinishReason *string `json:"finish_reason"`
			} `json:"choices"`
		}
		if json.Unmarshal([]byte(text), &item) != nil {
			return false
		}
		for _, choice := range item.Choices {
			if choice.FinishReason != nil && *choice.FinishReason != "" {
				finished = true
			}
		}
		return true
	}
	for scanner.Scan() {
		line := strings.TrimSuffix(scanner.Text(), "\r")
		if line == "" {
			if !consume() {
				return false
			}
		} else if strings.HasPrefix(line, "data:") {
			event = append(event, strings.TrimPrefix(strings.TrimPrefix(line, "data:"), " "))
		}
	}
	return scanner.Err() == nil && len(event) == 0 && finished && done
}
