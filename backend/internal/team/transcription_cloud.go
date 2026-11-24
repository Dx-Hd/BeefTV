package team

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"net/http"
	"strings"
	"time"
	"unicode"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/resource"
	localtask "infinite-canvas/backend/internal/task"
	"infinite-canvas/backend/internal/transcription"

	"gorm.io/gorm"
)

type TeamCloudTranscriptionQuote struct {
	QuoteID         string    `json:"quoteId"`
	OperationID     string    `json:"operationId"`
	ModelID         string    `json:"modelId"`
	DurationMs      int64     `json:"durationMs"`
	PointsPerMinute int64     `json:"pointsPerMinute"`
	Points          int64     `json:"points"`
	ExpiresAt       time.Time `json:"expiresAt"`
}

type TeamCloudTranscriptionConfirm struct {
	OperationID string `json:"operationId"`
	CanvasID    string `json:"canvasId"`
	QuoteID     string `json:"quoteId"`
}

type TeamCloudTranscriptionView struct {
	TeamTranscriptionView
	Uncertain bool `json:"uncertain"`
}

func validTeamCloudRequest(req TeamTranscriptionRequest) bool {
	return validTeamTranscriptionOperation(req.OperationID) && workflowIdentifier(req.CanvasID, 80) && workflowIdentifier(req.NodeID, 80) && workflowIdentifier(req.ResourceID, 36) && req.CanvasRevision > 0 && len(req.Language) <= 32 && req.Language == strings.TrimSpace(req.Language) && strings.IndexFunc(req.Language, unicode.IsControl) < 0 && validTranscriptionModelID(req.Model)
}

func (s *CanvasWorkspace) cloudTranscriptionCredential() (beeftv.Credential, error) {
	connection, ok := s.policy.(TeamTranscriptionConnection)
	if !ok || connection.BeefTV() == nil {
		return beeftv.Credential{}, kernel.BadAuthRequest("请由工作区所有者连接云端转写服务")
	}
	credential, err := connection.BeefTV().Resolve()
	if err != nil {
		return beeftv.Credential{}, kernel.BadAuthRequest("云端转写连接不可用，请联系工作区所有者")
	}
	return credential, nil
}

func cloudTranscriptionPrice(tx *gorm.DB, credential beeftv.Credential, modelID string) (teamTranscriptionCatalog, TeamTranscriptionRates, int64, error) {
	catalog, err := loadTranscriptionCatalog(tx)
	if err != nil {
		return catalog, TeamTranscriptionRates{}, 0, err
	}
	rates, err := loadTranscriptionRates(tx)
	if err != nil {
		return catalog, rates, 0, err
	}
	connection, target, err := transcription.TeamCloudConnectionFingerprint(credential)
	if err != nil || catalog.Revision < 1 || connection != catalog.ConnectionFingerprint || target != catalog.TargetFingerprint {
		return catalog, rates, 0, kernel.BadAuthRequest("云端转写模型目录不可用，请联系工作区所有者刷新")
	}
	available := false
	for _, item := range catalog.Models {
		if item.ID == modelID {
			available = true
			break
		}
	}
	if available {
		for _, item := range rates.Items {
			if item.ModelID == modelID {
				return catalog, rates, item.PointsPerMinute, nil
			}
		}
	}
	return catalog, rates, 0, ErrGenerationPricing
}

func (s *CanvasWorkspace) QuoteTeamCloudTranscription(ctx context.Context, token string, req TeamTranscriptionRequest) (TeamCloudTranscriptionQuote, error) {
	var result TeamCloudTranscriptionQuote
	if s == nil || s.db == nil || s.resources == nil || s.policy == nil || !validTeamCloudRequest(req) {
		return result, ErrInvalid
	}
	err := s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		credential, err := s.cloudTranscriptionCredential()
		if err != nil {
			return err
		}
		catalog, rates, price, err := cloudTranscriptionPrice(tx, credential, req.Model)
		if err != nil {
			return err
		}
		revision, media, fingerprint, err := localtask.TeamTranscriptionTarget(tx, member.TeamID, req.CanvasID, req.NodeID, req.ResourceID)
		if err != nil || revision != req.CanvasRevision {
			return localtask.ErrTeamTranscriptionChanged
		}
		if media.Provider != "local" {
			return kernel.BadAuthRequest("团队云端转写需要本地保存的素材，请先重新导入")
		}
		stream, err := s.resources.OpenOwnedRange(member.TeamID, &media, "")
		if err != nil {
			return localtask.ErrTeamTranscriptionChanged
		}
		if stream.ContentLength != media.Size {
			_ = stream.Body.Close()
			return localtask.ErrTeamTranscriptionChanged
		}
		audio, err := transcription.DecodeTeamCloudAudio(ctx, stream.Body, media.MimeType, media.Size)
		_ = stream.Body.Close()
		if err != nil {
			return kernel.BadAuthRequest(err.Error())
		}
		points := (audio.Samples*price + transcription.TeamCloudSampleRate*60 - 1) / (transcription.TeamCloudSampleRate * 60)
		quote := model.TeamTranscriptionQuote{ID: kernel.NewID(), TeamID: member.TeamID, MemberID: member.ID, OperationID: req.OperationID, CanvasID: req.CanvasID, NodeID: req.NodeID, ResourceID: req.ResourceID, CanvasRevision: revision, ResourceFingerprint: fingerprint, SourceSHA256: audio.SourceSHA256, AudioSHA256: audio.AudioSHA256, AudioSamples: audio.Samples, Language: req.Language, ModelID: req.Model, ConnectionFingerprint: catalog.ConnectionFingerprint, TargetFingerprint: catalog.TargetFingerprint, CatalogRevision: catalog.Revision, RateRevision: rates.Revision, PointsPerMinute: price, Points: points, ExpiresAt: time.Now().UTC().Add(10 * time.Minute)}
		if err := tx.Create(&quote).Error; err != nil {
			return err
		}
		result = TeamCloudTranscriptionQuote{QuoteID: quote.ID, OperationID: quote.OperationID, ModelID: quote.ModelID, DurationMs: (quote.AudioSamples*1000 + transcription.TeamCloudSampleRate - 1) / transcription.TeamCloudSampleRate, PointsPerMinute: quote.PointsPerMinute, Points: quote.Points, ExpiresAt: quote.ExpiresAt}
		return nil
	})
	return result, err
}

func cloudConfirmHash(req TeamCloudTranscriptionConfirm) string {
	body, _ := json.Marshal(req)
	digest := sha256.Sum256(body)
	return hex.EncodeToString(digest[:])
}

func (s *CanvasWorkspace) ConfirmTeamCloudTranscription(token string, req TeamCloudTranscriptionConfirm) (TeamCloudTranscriptionView, error) {
	var result TeamCloudTranscriptionView
	if s == nil || s.db == nil || s.resources == nil || s.policy == nil || !validTeamTranscriptionOperation(req.OperationID) || !workflowIdentifier(req.CanvasID, 80) || !workflowIdentifier(req.QuoteID, 36) {
		return result, ErrInvalid
	}
	runtime, ok := s.policy.(teamTranscriptionRuntime)
	if !ok {
		return result, kernel.NewAppError(http.StatusServiceUnavailable, "云端转写暂不可用")
	}
	policy, err := s.policy.RuntimePolicy()
	if err != nil {
		return result, err
	}
	err = s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		locked := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", member.TeamID).UpdateColumn("team_id", gorm.Expr("team_id"))
		if locked.Error != nil || locked.RowsAffected != 1 {
			return ErrForbidden
		}
		key, hash := teamTranscriptionKey(member.TeamID, member.ID, req.OperationID), cloudConfirmHash(req)
		var existing model.TeamGenerationCharge
		err := tx.Where("team_id = ? AND operation_id = ?", member.TeamID, key).First(&existing).Error
		if err == nil {
			if existing.MemberID != member.ID || existing.Kind != "transcription" || existing.RequestHash != hash || existing.CanvasID != req.CanvasID {
				return ErrPointOperationConflict
			}
			result, err = s.cloudTranscriptionView(tx, member, existing.TaskID)
			return err
		}
		if !errors.Is(err, gorm.ErrRecordNotFound) {
			return err
		}
		if runtime.IsDraining() {
			return kernel.NewAppError(http.StatusServiceUnavailable, "任务服务正在停止，请稍后重试")
		}
		if err := runtime.RequireFeature(localtask.TimelineTranscriptionFeature); err != nil {
			return err
		}
		var quote model.TeamTranscriptionQuote
		if err := tx.Where("id = ? AND team_id = ? AND member_id = ? AND canvas_id = ? AND operation_id = ?", req.QuoteID, member.TeamID, member.ID, req.CanvasID, req.OperationID).First(&quote).Error; err != nil || !quote.ExpiresAt.After(time.Now().UTC()) {
			return ErrGenerationChanged
		}
		credential, err := s.cloudTranscriptionCredential()
		if err != nil {
			return err
		}
		catalog, rates, price, err := cloudTranscriptionPrice(tx, credential, quote.ModelID)
		if err != nil || catalog.Revision != quote.CatalogRevision || rates.Revision != quote.RateRevision || price != quote.PointsPerMinute || catalog.ConnectionFingerprint != quote.ConnectionFingerprint || catalog.TargetFingerprint != quote.TargetFingerprint {
			return ErrGenerationChanged
		}
		revision, media, fingerprint, err := localtask.TeamTranscriptionTarget(tx, member.TeamID, quote.CanvasID, quote.NodeID, quote.ResourceID)
		if err != nil || revision != quote.CanvasRevision || fingerprint != quote.ResourceFingerprint {
			return localtask.ErrTeamTranscriptionChanged
		}
		digest, err := s.transcriptionContentHash(member.TeamID, &media)
		if err != nil || digest != quote.SourceSHA256 {
			return localtask.ErrTeamTranscriptionChanged
		}
		var unresolved int64
		if err := tx.Model(&model.TeamTranscriptionSubmission{}).Where("team_id = ? AND member_id = ? AND canvas_id = ? AND node_id = ? AND state IN ?", member.TeamID, member.ID, quote.CanvasID, quote.NodeID, []string{model.TeamTranscriptionSending, model.TeamTranscriptionUnknown}).Count(&unresolved).Error; err != nil {
			return err
		}
		if unresolved != 0 {
			return &kernel.AppError{Status: http.StatusConflict, Code: http.StatusConflict, Reason: "team_transcription_uncertain", Message: "该节点的云端转写结果尚未确认，请联系工作区所有者核对"}
		}
		var active []model.Task
		if err := tx.Where("user_id = ? AND project_id = ? AND operation IN ? AND status IN ?", member.TeamID, quote.CanvasID, []string{localtask.TeamTranscriptionOperation, localtask.TeamCloudTranscriptionOperation}, []model.TaskStatus{model.TaskStatusQueued, model.TaskStatusRunning}).Find(&active).Error; err != nil {
			return err
		}
		for _, previous := range active {
			var prior struct {
				TeamTranscription localtask.TeamTranscriptionScope `json:"teamTranscription"`
			}
			if json.Unmarshal([]byte(previous.InputJSON), &prior) != nil {
				return localtask.ErrTeamTranscriptionChanged
			}
			if prior.TeamTranscription.MemberID == member.ID && prior.TeamTranscription.NodeID == quote.NodeID {
				return &kernel.AppError{Status: http.StatusConflict, Code: http.StatusConflict, Reason: "team_transcription_pending", Message: "该节点已有未完成的转写，请先恢复原任务"}
			}
		}
		if err := checkMemberPointLimit(tx, member.TeamID, member.ID, quote.Points); err != nil {
			return err
		}
		updated := tx.Model(&model.TeamPointAccount{}).Where("team_id = ? AND balance >= ?", member.TeamID, quote.Points).Update("balance", gorm.Expr("balance - ?", quote.Points))
		if updated.Error != nil {
			return updated.Error
		}
		if updated.RowsAffected != 1 {
			return ErrGenerationFunds
		}
		scope := localtask.TeamTranscriptionScope{TeamID: member.TeamID, MemberID: member.ID, CanvasID: quote.CanvasID, CanvasRevision: quote.CanvasRevision, NodeID: quote.NodeID, ResourceID: quote.ResourceID, ResourceFingerprint: quote.ResourceFingerprint, ContentSHA256: quote.SourceSHA256, ServiceFingerprint: quote.ConnectionFingerprint, OperationID: quote.OperationID}
		input := localtask.TeamCloudTranscriptionInput{TimelineTranscriptionInput: localtask.TimelineTranscriptionInput{Model: quote.ModelID, ManagedTokenID: credential.TokenID, ResourceID: quote.ResourceID, Language: quote.Language}, TeamTranscription: scope, QuoteID: quote.ID, Metadata: map[string]string{"clientOperationId": key}}
		encoded, err := json.Marshal(input)
		if err != nil {
			return err
		}
		current := model.Task{ID: kernel.NewID(), UserID: member.TeamID, ProjectID: quote.CanvasID, ClientOperationID: &key, ClientOperationHash: hash, Type: model.TaskTypeTimelineTranscription, Operation: localtask.TeamCloudTranscriptionOperation, Status: model.TaskStatusQueued, Stage: localtask.LocalExecutorQueuedStage, Progress: 5, Prompt: localtask.LocalExecutorTranscriptionPrompt, Provider: "beeftv", Model: quote.ModelID, InputJSON: string(encoded)}
		if err := resource.CreateTaskWithStorageQuota(repository.New(tx), &current, policy); err != nil {
			return err
		}
		charge := model.TeamGenerationCharge{ID: kernel.NewID(), TeamID: member.TeamID, MemberID: member.ID, OperationID: key, RequestHash: hash, CanvasID: quote.CanvasID, NodeID: quote.NodeID, TaskID: current.ID, RouteRun: current.RouteRun, Status: "reserved", Kind: "transcription", ModelKey: quote.ModelID, DurationMs: (quote.AudioSamples*1000 + transcription.TeamCloudSampleRate - 1) / transcription.TeamCloudSampleRate, Points: quote.Points, RateRevision: quote.RateRevision, ConfigRevision: quote.CatalogRevision, CanvasRevision: quote.CanvasRevision}
		if err := tx.Create(&charge).Error; err != nil {
			return err
		}
		submission := model.TeamTranscriptionSubmission{TaskID: current.ID, ChargeID: charge.ID, QuoteID: quote.ID, TeamID: member.TeamID, MemberID: member.ID, OperationID: req.OperationID, CanvasID: quote.CanvasID, NodeID: quote.NodeID, RouteRun: current.RouteRun, RequestHash: hash, QuoteFingerprint: model.TeamTranscriptionQuoteFingerprint(quote), ChargeFingerprint: model.TeamGenerationChargeFingerprint(charge), State: model.TeamTranscriptionReady}
		if err := tx.Create(&submission).Error; err != nil {
			return err
		}
		if err := tx.Create(&model.TeamPointEvent{ID: kernel.NewID(), TeamID: member.TeamID, OperationID: "generation-reserve:" + charge.ID, ChargeID: charge.ID, MemberID: member.ID, ActorID: member.ID, Kind: "reserve", Amount: -charge.Points}).Error; err != nil {
			return err
		}
		result, err = s.cloudTranscriptionView(tx, member, current.ID)
		return err
	})
	return result, err
}

func (s *CanvasWorkspace) cloudTranscriptionView(tx *gorm.DB, member model.TeamMember, taskID string) (TeamCloudTranscriptionView, error) {
	var result TeamCloudTranscriptionView
	var current model.Task
	if err := tx.Where("id = ? AND user_id = ?", taskID, member.TeamID).First(&current).Error; err != nil {
		return result, err
	}
	input, quote, _, submission, err := localtask.ValidateTeamCloudTranscription(tx, &current)
	if input.TeamTranscription.MemberID != member.ID {
		return result, localtask.ErrTeamTranscriptionChanged
	}
	scope := input.TeamTranscription
	result.TeamTranscriptionView = TeamTranscriptionView{TaskID: current.ID, OperationID: scope.OperationID, CanvasID: scope.CanvasID, CanvasRevision: scope.CanvasRevision, NodeID: scope.NodeID, ResourceID: scope.ResourceID, Status: current.Status, Stage: current.Stage, Progress: current.Progress}
	result.Uncertain = submission.State == model.TeamTranscriptionSending || submission.State == model.TeamTranscriptionUnknown
	if err != nil {
		if errors.Is(err, localtask.ErrTeamTranscriptionChanged) {
			result.Stale, result.Error = true, localtask.ErrTeamTranscriptionChanged.Error()
			return result, nil
		}
		return result, err
	}
	if result.Uncertain {
		result.Error = "云端转写结果尚未确认，请联系工作区所有者核对；请勿重复提交"
	} else if current.Status == model.TaskStatusFailed || current.Status == model.TaskStatusCancelled {
		result.Error = "云端转写未完成，请联系工作区所有者核对"
	}
	if current.Status == model.TaskStatusSucceeded {
		_, media, _, err := localtask.TeamTranscriptionTarget(tx, member.TeamID, quote.CanvasID, quote.NodeID, quote.ResourceID)
		if err != nil {
			return result, err
		}
		digest, err := s.transcriptionContentHash(member.TeamID, &media)
		if err != nil || digest != quote.SourceSHA256 {
			result.Stale, result.Error = true, localtask.ErrTeamTranscriptionChanged.Error()
			return result, nil
		}
		var decoded transcription.Result
		if submission.State != model.TeamTranscriptionReceived || current.ResultJSON != submission.ResultJSON || json.Unmarshal([]byte(current.ResultJSON), &decoded) != nil || len(decoded.Segments) == 0 {
			return result, localtask.ErrTeamCloudTranscriptionFence
		}
		result.Result = &decoded
	}
	return result, nil
}

func (s *CanvasWorkspace) TeamCloudTranscription(token, canvasID, operationID string) (TeamCloudTranscriptionView, error) {
	var result TeamCloudTranscriptionView
	if s == nil || s.db == nil || !workflowIdentifier(canvasID, 80) || !validTeamTranscriptionOperation(operationID) {
		return result, ErrInvalid
	}
	err := s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		var charge model.TeamGenerationCharge
		key := teamTranscriptionKey(member.TeamID, member.ID, operationID)
		if err := tx.Where("team_id = ? AND member_id = ? AND canvas_id = ? AND operation_id = ? AND kind = ?", member.TeamID, member.ID, canvasID, key, "transcription").First(&charge).Error; err != nil {
			return err
		}
		var err error
		result, err = s.cloudTranscriptionView(tx, member, charge.TaskID)
		return err
	})
	return result, err
}
