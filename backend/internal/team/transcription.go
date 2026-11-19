package team

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"strings"

	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/resource"
	localtask "infinite-canvas/backend/internal/task"
	"infinite-canvas/backend/internal/transcription"

	"gorm.io/gorm"
)

type TeamTranscriptionRequest struct {
	OperationID    string `json:"operationId"`
	CanvasID       string `json:"canvasId"`
	CanvasRevision int64  `json:"canvasRevision"`
	NodeID         string `json:"nodeId"`
	ResourceID     string `json:"resourceId"`
	Language       string `json:"language,omitempty"`
	Model          string `json:"model,omitempty"`
}

type TeamTranscriptionView struct {
	TaskID         string                `json:"taskId"`
	OperationID    string                `json:"operationId"`
	CanvasID       string                `json:"canvasId"`
	CanvasRevision int64                 `json:"canvasRevision"`
	NodeID         string                `json:"nodeId"`
	ResourceID     string                `json:"resourceId"`
	Status         model.TaskStatus      `json:"status"`
	Stage          string                `json:"stage"`
	Progress       int                   `json:"progress"`
	Stale          bool                  `json:"stale"`
	Error          string                `json:"error,omitempty"`
	Result         *transcription.Result `json:"result,omitempty"`
}

type teamTranscriptionRuntime interface {
	RequireFeature(string) error
	IsDraining() bool
}

func teamTranscriptionKey(teamID, memberID, operationID string) string {
	sum := sha256.Sum256([]byte(teamID + "\x00" + memberID + "\x00" + operationID))
	return fmt.Sprintf("team-transcription:%x", sum)
}

func transcriptionRequestHash(member model.TeamMember, req TeamTranscriptionRequest) (string, error) {
	data, err := json.Marshal(struct {
		TeamID   string
		MemberID string
		Request  TeamTranscriptionRequest
	}{member.TeamID, member.ID, req})
	if err != nil {
		return "", err
	}
	sum := sha256.Sum256(data)
	return hex.EncodeToString(sum[:]), nil
}

func validTeamTranscriptionOperation(id string) bool {
	value, err := localtask.ClientOperationID(map[string]any{"metadata": map[string]any{"clientOperationId": id}})
	return err == nil && value == id && value != ""
}

func validTeamTranscriptionRequest(req TeamTranscriptionRequest) bool {
	return validTeamTranscriptionOperation(req.OperationID) && workflowIdentifier(req.CanvasID, 80) && workflowIdentifier(req.NodeID, 80) && workflowIdentifier(req.ResourceID, 36) && req.CanvasRevision > 0 && len(req.Language) <= 32 && req.Language == strings.TrimSpace(req.Language) && req.Model == ""
}

func (s *CanvasWorkspace) transcriptionContentHash(teamID string, media *model.Resource) (string, error) {
	if s.resources == nil || media == nil || media.Provider != "local" {
		return "", localtask.ErrTeamTranscriptionChanged
	}
	stream, err := s.resources.OpenOwnedRange(teamID, media, "")
	if err != nil {
		return "", localtask.ErrTeamTranscriptionChanged
	}
	defer stream.Body.Close()
	if stream.ContentLength != media.Size {
		return "", localtask.ErrTeamTranscriptionChanged
	}
	digest := sha256.New()
	written, err := io.Copy(digest, io.LimitReader(stream.Body, media.Size+1))
	if err != nil || written != media.Size {
		return "", localtask.ErrTeamTranscriptionChanged
	}
	return hex.EncodeToString(digest.Sum(nil)), nil
}

func (s *CanvasWorkspace) transcriptionView(tx *gorm.DB, current *model.Task, member model.TeamMember, canvasID string) (TeamTranscriptionView, error) {
	var result TeamTranscriptionView
	var input localtask.TeamTranscriptionInput
	if current == nil || current.Type != model.TaskTypeTimelineTranscription || current.Operation != localtask.TeamTranscriptionOperation || json.Unmarshal([]byte(current.InputJSON), &input) != nil || input.TeamTranscription.TeamID != member.TeamID || input.TeamTranscription.MemberID != member.ID || input.TeamTranscription.CanvasID != canvasID {
		return result, localtask.ErrTeamTranscriptionChanged
	}
	scope := input.TeamTranscription
	result = TeamTranscriptionView{TaskID: current.ID, OperationID: scope.OperationID, CanvasID: scope.CanvasID, CanvasRevision: scope.CanvasRevision, NodeID: scope.NodeID, ResourceID: scope.ResourceID, Status: current.Status, Stage: current.Stage, Progress: current.Progress}
	if _, err := localtask.ValidateTeamTranscriptionSnapshot(tx, current); err != nil {
		result.Stale = true
		result.Error = localtask.ErrTeamTranscriptionChanged.Error()
		return result, nil
	}
	if current.Status == model.TaskStatusFailed || current.Status == model.TaskStatusCancelled {
		result.Error = "本地转写未完成，请检查素材和本机转写服务后重试"
		if strings.HasPrefix(current.Error, "未配置本地转写服务") || strings.HasPrefix(current.Error, "本地转写服务配置无效") || strings.HasPrefix(current.Error, "本地转写服务配置已变化") || strings.HasPrefix(current.Error, "团队本地转写只支持") || current.Error == "音频预处理依赖未安装（需要 ffmpeg）" || current.Error == "本地转写服务未识别出语音内容" {
			result.Error = current.Error
		} else if strings.Contains(current.Error, localtask.ErrTeamTranscriptionChanged.Error()) {
			result.Error = localtask.ErrTeamTranscriptionChanged.Error()
		}
	}
	if current.Status == model.TaskStatusSucceeded {
		_, media, _, err := localtask.TeamTranscriptionTarget(tx, member.TeamID, scope.CanvasID, scope.NodeID, scope.ResourceID)
		if err != nil {
			return TeamTranscriptionView{}, err
		}
		digest, err := s.transcriptionContentHash(member.TeamID, &media)
		if err != nil || digest != scope.ContentSHA256 {
			result.Stale = true
			result.Error = localtask.ErrTeamTranscriptionChanged.Error()
			return result, nil
		}
		var decoded transcription.Result
		if json.Unmarshal([]byte(current.ResultJSON), &decoded) != nil || decoded.Segments == nil {
			return TeamTranscriptionView{}, errors.New("invalid transcription result")
		}
		result.Result = &decoded
	}
	return result, nil
}

func (s *CanvasWorkspace) StartTeamTranscription(token string, req TeamTranscriptionRequest) (TeamTranscriptionView, error) {
	var result TeamTranscriptionView
	if s == nil || s.db == nil || s.resources == nil || s.policy == nil || !validTeamTranscriptionRequest(req) {
		return result, ErrInvalid
	}
	runtime, ok := s.policy.(teamTranscriptionRuntime)
	if !ok {
		return result, kernel.NewAppError(http.StatusServiceUnavailable, "团队本地转写暂不可用")
	}
	policy, err := s.policy.RuntimePolicy()
	if err != nil {
		return result, err
	}
	err = s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		locked := tx.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ?", req.CanvasID, member.TeamID).UpdateColumn("id", gorm.Expr("id"))
		if locked.Error != nil {
			return locked.Error
		}
		if locked.RowsAffected != 1 {
			return localtask.ErrTeamTranscriptionChanged
		}
		key := teamTranscriptionKey(member.TeamID, member.ID, req.OperationID)
		hash, err := transcriptionRequestHash(member, req)
		if err != nil {
			return err
		}
		var current model.Task
		err = tx.Where("user_id = ? AND client_operation_id = ?", member.TeamID, key).First(&current).Error
		if err == nil {
			if current.ClientOperationHash != hash {
				return ErrPointOperationConflict
			}
			result, err = s.transcriptionView(tx, &current, member, req.CanvasID)
			return err
		}
		if !errors.Is(err, gorm.ErrRecordNotFound) {
			return err
		}
		var active []model.Task
		if err := tx.Where("user_id = ? AND project_id = ? AND operation = ? AND status IN ?", member.TeamID, req.CanvasID, localtask.TeamTranscriptionOperation, []model.TaskStatus{model.TaskStatusQueued, model.TaskStatusRunning}).Find(&active).Error; err != nil {
			return err
		}
		for _, previous := range active {
			var input localtask.TeamTranscriptionInput
			if json.Unmarshal([]byte(previous.InputJSON), &input) != nil {
				return localtask.ErrTeamTranscriptionChanged
			}
			scope := input.TeamTranscription
			if scope.TeamID == member.TeamID && scope.MemberID == member.ID && scope.CanvasID == req.CanvasID && scope.NodeID == req.NodeID {
				return &kernel.AppError{Status: http.StatusConflict, Code: http.StatusConflict, Reason: "team_transcription_pending", Message: "该节点已有未完成的转写，请先恢复原任务", Details: map[string]any{"operationId": scope.OperationID, "canvasId": scope.CanvasID, "canvasRevision": scope.CanvasRevision, "nodeId": scope.NodeID, "resourceId": scope.ResourceID, "language": input.Language}}
			}
		}
		baseURL := os.Getenv(transcription.BaseURLEnv)
		if err := localtask.TeamWhisperConfigError(baseURL); err != nil {
			return kernel.BadAuthRequest(err.Error())
		}
		if runtime.IsDraining() {
			return kernel.NewAppError(http.StatusServiceUnavailable, "任务服务正在停止，请稍后重试")
		}
		if err := runtime.RequireFeature(localtask.TimelineTranscriptionFeature); err != nil {
			return err
		}
		locked = tx.Model(&model.Resource{}).Where("id = ? AND user_id = ? AND status = ?", req.ResourceID, member.TeamID, model.ResourceStatusReady).UpdateColumn("id", gorm.Expr("id"))
		if locked.Error != nil {
			return locked.Error
		}
		if locked.RowsAffected != 1 {
			return localtask.ErrTeamTranscriptionChanged
		}
		revision, media, fingerprint, err := localtask.TeamTranscriptionTarget(tx, member.TeamID, req.CanvasID, req.NodeID, req.ResourceID)
		if err != nil || revision != req.CanvasRevision {
			return localtask.ErrTeamTranscriptionChanged
		}
		contentHash, err := s.transcriptionContentHash(member.TeamID, &media)
		if err != nil {
			return err
		}
		input := localtask.TeamTranscriptionInput{ResourceID: req.ResourceID, Language: req.Language, Metadata: map[string]string{"clientOperationId": key}, TeamTranscription: localtask.TeamTranscriptionScope{TeamID: member.TeamID, MemberID: member.ID, CanvasID: req.CanvasID, CanvasRevision: revision, NodeID: req.NodeID, ResourceID: req.ResourceID, ResourceFingerprint: fingerprint, ContentSHA256: contentHash, ServiceFingerprint: localtask.TeamWhisperFingerprint(baseURL), OperationID: req.OperationID}}
		encoded, err := json.Marshal(input)
		if err != nil {
			return err
		}
		current = model.Task{ID: kernel.NewID(), UserID: member.TeamID, ProjectID: req.CanvasID, ClientOperationID: &key, ClientOperationHash: hash, Type: model.TaskTypeTimelineTranscription, Operation: localtask.TeamTranscriptionOperation, Status: model.TaskStatusQueued, Stage: localtask.LocalExecutorQueuedStage, Progress: 5, Prompt: localtask.LocalExecutorTranscriptionPrompt, Provider: localtask.LocalExecutorTranscriptionProvider, Model: localtask.LocalExecutorTranscriptionModel, InputJSON: string(encoded)}
		if err := resource.CreateTaskWithStorageQuota(repository.New(tx), &current, policy); err != nil {
			return err
		}
		result, err = s.transcriptionView(tx, &current, member, req.CanvasID)
		return err
	})
	return result, err
}

func (s *CanvasWorkspace) TeamTranscription(token, canvasID, operationID string) (TeamTranscriptionView, error) {
	var result TeamTranscriptionView
	if s == nil || s.db == nil || !workflowIdentifier(canvasID, 80) || !validTeamTranscriptionOperation(operationID) {
		return result, ErrInvalid
	}
	err := s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		var current model.Task
		key := teamTranscriptionKey(member.TeamID, member.ID, operationID)
		if err := tx.Where("user_id = ? AND client_operation_id = ? AND project_id = ?", member.TeamID, key, canvasID).First(&current).Error; err != nil {
			return err
		}
		var err error
		result, err = s.transcriptionView(tx, &current, member, canvasID)
		return err
	})
	return result, err
}
