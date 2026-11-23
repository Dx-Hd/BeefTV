package team

import (
	"bytes"
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"regexp"
	"strings"
	"unicode"

	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

const (
	AssistantRead                      = "read"
	AssistantEdit                      = "edit"
	assistantSessionBindingOperationID = "__assistant_session_binding__"
)

type AssistantTurnInfo struct {
	TurnID     string `json:"turnId"`
	CanvasID   string `json:"canvasId"`
	Permission string `json:"permission"`
	State      string `json:"state"`
}

type AssistantWriteReceipt struct {
	OperationID      string          `json:"operationId"`
	Operation        string          `json:"operation"`
	PayloadHash      string          `json:"payloadHash"`
	ExpectedRevision int64           `json:"expectedRevision"`
	Result           json.RawMessage `json:"result"`
	Replayed         bool            `json:"replayed"`
}

// canvasID 和 permission 必须由可信宿主在服务端确定。
func (s *CanvasWorkspace) BindAssistantCanvas(ctx context.Context, token, canvasID, permission string) (*AssistantCanvas, error) {
	if s == nil || s.db == nil || s.canvas == nil || ctx == nil || canvasID == "" || canvasID != strings.TrimSpace(canvasID) || (permission != AssistantRead && permission != AssistantEdit) {
		return nil, ErrInvalid
	}
	var nonce [24]byte
	if _, err := rand.Read(nonce[:]); err != nil {
		return nil, err
	}
	workspace := *s
	workspace.db = s.db.WithContext(ctx)
	var binding *AssistantCanvas
	err := workspace.scopedDB(token, permission == AssistantEdit, func(tx *gorm.DB, member model.TeamMember) error {
		service := s.canvas.WithRepository(repository.New(tx))
		if _, err := service.UserCanvasProject(member.TeamID, canvasID); err != nil {
			return err
		}
		turn := model.TeamAssistantTurn{ID: hex.EncodeToString(nonce[:]), TeamID: member.TeamID, MemberID: member.ID, CanvasID: canvasID, Permission: permission, State: "open"}
		if err := tx.Create(&turn).Error; err != nil {
			return err
		}
		binding = assistantCanvasBinding(s, turn)
		return nil
	})
	return binding, err
}

func assistantCanvasBinding(workspace *CanvasWorkspace, turn model.TeamAssistantTurn) *AssistantCanvas {
	return &AssistantCanvas{workspace: workspace, turnID: turn.ID, teamID: turn.TeamID, memberID: turn.MemberID, canvasID: turn.CanvasID, permission: turn.Permission}
}

func (s *AssistantCanvas) TurnID() string {
	if s == nil {
		return ""
	}
	return s.turnID
}

func (s *CanvasWorkspace) RestoreAssistantCanvas(ctx context.Context, token, turnID string) (*AssistantCanvas, error) {
	if s == nil || s.db == nil || s.canvas == nil || ctx == nil || !validAssistantOperationID(turnID, 64) {
		return nil, ErrInvalid
	}
	workspace := *s
	workspace.db = s.db.WithContext(ctx)
	var binding *AssistantCanvas
	err := workspace.scopedDB(token, false, func(tx *gorm.DB, member model.TeamMember) error {
		var turn model.TeamAssistantTurn
		if err := tx.Where("id = ? AND team_id = ? AND member_id = ?", turnID, member.TeamID, member.ID).First(&turn).Error; err != nil {
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return ErrForbidden
			}
			return err
		}
		binding = assistantCanvasBinding(s, turn)
		return nil
	})
	return binding, err
}

func (s *AssistantCanvas) withTurn(ctx context.Context, token string, write, requireOpen bool, fn func(*gorm.DB, *canvas.Service, model.TeamMember, model.TeamAssistantTurn) error) error {
	if s == nil || s.workspace == nil || s.workspace.db == nil || s.workspace.canvas == nil || ctx == nil || s.turnID == "" {
		return ErrForbidden
	}
	workspace := *s.workspace
	workspace.db = s.workspace.db.WithContext(ctx)
	return workspace.scopedDB(token, write, func(tx *gorm.DB, member model.TeamMember) error {
		if member.TeamID != s.teamID || member.ID != s.memberID {
			return ErrForbidden
		}
		var turn model.TeamAssistantTurn
		if err := tx.Where("id = ? AND team_id = ? AND member_id = ? AND canvas_id = ? AND permission = ?", s.turnID, member.TeamID, member.ID, s.canvasID, s.permission).First(&turn).Error; err != nil {
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return ErrForbidden
			}
			return err
		}
		if turn.Permission != AssistantRead && turn.Permission != AssistantEdit {
			return ErrForbidden
		}
		if requireOpen && turn.State != "open" {
			return operations.PermissionDenied("team_turn_closed", "团队助手回合已结束")
		}
		if write && turn.Permission != AssistantEdit {
			return ErrForbidden
		}
		return fn(tx, s.workspace.canvas.WithRepository(repository.New(tx)), member, turn)
	})
}

func (s *AssistantCanvas) scoped(ctx context.Context, token string, write bool, fn func(*gorm.DB, *canvas.Service, model.TeamMember) error) error {
	return s.withTurn(ctx, token, write, true, func(tx *gorm.DB, service *canvas.Service, member model.TeamMember, _ model.TeamAssistantTurn) error {
		return fn(tx, service, member)
	})
}

func (s *AssistantCanvas) Info(ctx context.Context, token string) (AssistantTurnInfo, error) {
	var info AssistantTurnInfo
	err := s.withTurn(ctx, token, false, false, func(_ *gorm.DB, _ *canvas.Service, _ model.TeamMember, turn model.TeamAssistantTurn) error {
		if turn.State != "open" && turn.State != "closed" {
			return ErrForbidden
		}
		info = AssistantTurnInfo{TurnID: turn.ID, CanvasID: turn.CanvasID, Permission: turn.Permission, State: turn.State}
		return nil
	})
	return info, err
}

func (s *AssistantCanvas) End(ctx context.Context, token string) error {
	return s.withTurn(ctx, token, false, false, func(tx *gorm.DB, _ *canvas.Service, _ model.TeamMember, turn model.TeamAssistantTurn) error {
		if turn.State == "closed" {
			return nil
		}
		if turn.State != "open" {
			return ErrForbidden
		}
		return tx.Model(&model.TeamAssistantTurn{}).Where("id = ? AND state = ?", turn.ID, "open").Update("state", "closed").Error
	})
}

func validAssistantOperationID(value string, limit int) bool {
	return value != "" && len(value) <= limit && value == strings.TrimSpace(value) && strings.IndexFunc(value, unicode.IsControl) < 0
}

func DecodeTeamAssistantRequest(raw []byte, target any) error {
	if len(raw) == 0 || !assistantUniqueJSONKeys(raw) {
		return operations.InvalidArg("invalid_params", "操作参数无效")
	}
	return decodeTeamAssistantParams(raw, target)
}

func assistantUniqueJSONKeys(raw []byte) bool {
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.UseNumber()
	if err := assistantJSONValue(decoder); err != nil {
		return false
	}
	_, err := decoder.Token()
	return errors.Is(err, io.EOF)
}

func assistantJSONValue(decoder *json.Decoder) error {
	token, err := decoder.Token()
	if err != nil {
		return err
	}
	delimiter, isDelimiter := token.(json.Delim)
	if !isDelimiter {
		return nil
	}
	switch delimiter {
	case '{':
		keys := map[string]bool{}
		for decoder.More() {
			token, err := decoder.Token()
			if err != nil {
				return err
			}
			key, ok := token.(string)
			if !ok {
				return ErrInvalid
			}
			folded := strings.Map(func(r rune) rune {
				minimum := r
				for next := unicode.SimpleFold(r); next != r; next = unicode.SimpleFold(next) {
					if next < minimum {
						minimum = next
					}
				}
				return minimum
			}, key)
			if keys[folded] {
				return ErrInvalid
			}
			keys[folded] = true
			if err := assistantJSONValue(decoder); err != nil {
				return err
			}
		}
	case '[':
		for decoder.More() {
			if err := assistantJSONValue(decoder); err != nil {
				return err
			}
		}
	default:
		return ErrInvalid
	}
	closing, err := decoder.Token()
	if err != nil || (delimiter == '{' && closing != json.Delim('}')) || (delimiter == '[' && closing != json.Delim(']')) {
		return ErrInvalid
	}
	return nil
}

func assistantWriteOperation(operation string) bool {
	switch operation {
	case "canvas.node.update", "canvas.nodes.create", "canvas.node.delete", "canvas.edge.create":
		return true
	default:
		return false
	}
}

func assistantReceipt(record model.TeamAssistantReceipt, replayed bool) (AssistantWriteReceipt, error) {
	if !json.Valid([]byte(record.ResultJSON)) {
		return AssistantWriteReceipt{}, operations.PreconditionFailed("receipt_corrupt", "操作回执不可用，禁止重新执行", nil)
	}
	return AssistantWriteReceipt{OperationID: record.OperationID, Operation: record.Operation, PayloadHash: record.PayloadHash, ExpectedRevision: record.ExpectedRevision, Result: json.RawMessage(record.ResultJSON), Replayed: replayed}, nil
}

func assistantOperationRecord(tx *gorm.DB, turnID, operationID string) (model.TeamAssistantOperation, error) {
	var operation model.TeamAssistantOperation
	err := tx.Where("turn_id = ? AND operation_id = ?", turnID, operationID).First(&operation).Error
	if !errors.Is(err, gorm.ErrRecordNotFound) {
		return operation, err
	}
	var count int64
	if countErr := tx.Model(&model.TeamAssistantReceipt{}).Where("turn_id = ? AND operation_id = ?", turnID, operationID).Count(&count).Error; countErr != nil {
		return operation, countErr
	}
	if count != 0 {
		return operation, operations.PreconditionFailed("operation_record_missing", "操作身份记录缺失，禁止重新执行", nil)
	}
	return operation, err
}

func assistantReceiptForOperation(tx *gorm.DB, operation model.TeamAssistantOperation) (model.TeamAssistantReceipt, error) {
	var record model.TeamAssistantReceipt
	err := tx.Where("turn_id = ? AND operation_id = ?", operation.TurnID, operation.OperationID).First(&record).Error
	if errors.Is(err, gorm.ErrRecordNotFound) {
		return record, operations.PreconditionFailed("receipt_missing", "操作已受理但结果回执缺失，禁止重新执行", nil)
	}
	if err != nil {
		return record, err
	}
	if record.Operation != operation.Operation || record.PayloadHash != operation.PayloadHash || record.ExpectedRevision != operation.ExpectedRevision {
		return record, operations.PreconditionFailed("receipt_corrupt", "操作回执与身份记录不一致，禁止重新执行", nil)
	}
	return record, nil
}

var assistantSessionIDPattern = regexp.MustCompile(`^durable:[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}$`)

func assistantSessionBinding(tx *gorm.DB, turnID, sessionID string) error {
	if !assistantSessionIDPattern.MatchString(sessionID) {
		return ErrInvalid
	}
	operation, err := assistantOperationRecord(tx, turnID, assistantSessionBindingOperationID)
	if err != nil {
		return err
	}
	record, err := assistantReceiptForOperation(tx, operation)
	if err != nil {
		return err
	}
	var result struct {
		SessionID string `json:"sessionId"`
	}
	if operation.Operation != "assistant.session.bind" || operation.PayloadHash != assistantDigest([]byte(sessionID)) || operation.ExpectedRevision != 0 || json.Unmarshal([]byte(record.ResultJSON), &result) != nil || result.SessionID != sessionID {
		return operations.Conflict("team_session_scope_denied", "回合不属于当前对话", nil)
	}
	return nil
}

func (s *AssistantCanvas) BindSession(ctx context.Context, token, sessionID string) error {
	if !assistantSessionIDPattern.MatchString(sessionID) {
		return ErrInvalid
	}
	return s.withTurn(ctx, token, false, true, func(tx *gorm.DB, _ *canvas.Service, _ model.TeamMember, _ model.TeamAssistantTurn) error {
		err := assistantSessionBinding(tx, s.turnID, sessionID)
		if err == nil {
			return nil
		}
		if !errors.Is(err, gorm.ErrRecordNotFound) {
			return err
		}
		hash := assistantDigest([]byte(sessionID))
		guard := model.TeamAssistantOperation{TurnID: s.turnID, OperationID: assistantSessionBindingOperationID, Operation: "assistant.session.bind", PayloadHash: hash}
		if err := tx.Create(&guard).Error; err != nil {
			return err
		}
		result, err := json.Marshal(map[string]string{"sessionId": sessionID})
		if err != nil {
			return err
		}
		return tx.Create(&model.TeamAssistantReceipt{TurnID: s.turnID, OperationID: assistantSessionBindingOperationID, Operation: guard.Operation, PayloadHash: hash, ResultJSON: string(result)}).Error
	})
}

func (s *AssistantCanvas) ReadReceipt(ctx context.Context, token, operationID string) (AssistantWriteReceipt, error) {
	if !validAssistantOperationID(operationID, 128) {
		return AssistantWriteReceipt{}, ErrInvalid
	}
	var result AssistantWriteReceipt
	err := s.withTurn(ctx, token, false, false, func(tx *gorm.DB, _ *canvas.Service, _ model.TeamMember, turn model.TeamAssistantTurn) error {
		operation, err := assistantOperationRecord(tx, turn.ID, operationID)
		if err != nil {
			return err
		}
		record, err := assistantReceiptForOperation(tx, operation)
		if err != nil {
			return err
		}
		result, err = assistantReceipt(record, true)
		return err
	})
	return result, err
}

func (s *AssistantCanvas) ExecuteWrite(ctx context.Context, token, operation, operationID string, params json.RawMessage) (AssistantWriteReceipt, error) {
	if !assistantWriteOperation(operation) {
		return AssistantWriteReceipt{}, operations.PermissionDenied("team_operation_denied", "团队助手暂不支持此操作")
	}
	if !validAssistantOperationID(operationID, 128) || operationID == assistantSessionBindingOperationID || operationID == assistantInputBindingID || len(params) == 0 || len(params) > 1<<20 || !assistantUniqueJSONKeys(params) {
		return AssistantWriteReceipt{}, operations.InvalidArg("invalid_params", "写操作需要有效的 operationId 和参数")
	}
	var header struct {
		CanvasID         string `json:"canvasId"`
		ExpectedRevision *int64 `json:"expectedRevision"`
	}
	if err := json.Unmarshal(params, &header); err != nil || header.ExpectedRevision == nil || *header.ExpectedRevision <= 0 {
		return AssistantWriteReceipt{}, operations.InvalidArg("invalid_params", "写操作需要有效的 expectedRevision")
	}
	var result AssistantWriteReceipt
	err := s.scoped(ctx, token, true, func(tx *gorm.DB, service *canvas.Service, member model.TeamMember) error {
		if header.CanvasID != s.canvasID {
			return operations.PermissionDenied("team_canvas_scope_denied", "只能修改当前团队画布")
		}
		hash := operations.PayloadHash(operation, operations.CanonicalJSON(params))
		existing, err := assistantOperationRecord(tx, s.turnID, operationID)
		if err == nil {
			if existing.Operation != operation || existing.PayloadHash != hash || existing.ExpectedRevision != *header.ExpectedRevision {
				return operations.Conflict("operation_id_reused_with_different_payload", "操作 ID 已用于不同的请求", nil)
			}
			record, err := assistantReceiptForOperation(tx, existing)
			if err != nil {
				return err
			}
			result, err = assistantReceipt(record, true)
			return err
		}
		if !errors.Is(err, gorm.ErrRecordNotFound) {
			return err
		}
		guard := model.TeamAssistantOperation{TurnID: s.turnID, OperationID: operationID, Operation: operation, PayloadHash: hash, ExpectedRevision: *header.ExpectedRevision}
		if err := tx.Create(&guard).Error; err != nil {
			return err
		}
		output, err := s.executeInTx(tx, service, member, operation, params)
		if err != nil {
			return err
		}
		if !json.Valid(output) {
			return ErrInvalid
		}
		record := model.TeamAssistantReceipt{TurnID: s.turnID, OperationID: operationID, Operation: operation, PayloadHash: hash, ExpectedRevision: *header.ExpectedRevision, ResultJSON: string(output)}
		if err := tx.Create(&record).Error; err != nil {
			return err
		}
		result, err = assistantReceipt(record, false)
		return err
	})
	if err != nil {
		return AssistantWriteReceipt{}, err
	}
	return result, nil
}
