package team

import (
	"context"
	"encoding/json"

	"infinite-canvas/backend/internal/operations"
)

type AssistantToolCall struct {
	Operation string          `json:"operation"`
	Params    json.RawMessage `json:"params"`
}

type AssistantToolResult struct {
	OperationID string          `json:"operationId,omitempty"`
	PayloadHash string          `json:"payloadHash,omitempty"`
	Result      json.RawMessage `json:"result"`
	Replayed    bool            `json:"replayed"`
}

// operationID 由可信宿主分配并在重试时保持不变。
func (s *AssistantCanvas) DispatchTool(ctx context.Context, token, operationID string, call AssistantToolCall) (AssistantToolResult, error) {
	if assistantWriteOperation(call.Operation) {
		receipt, err := s.ExecuteWrite(ctx, token, call.Operation, operationID, call.Params)
		if err != nil {
			return AssistantToolResult{}, err
		}
		return AssistantToolResult{OperationID: receipt.OperationID, PayloadHash: receipt.PayloadHash, Result: receipt.Result, Replayed: receipt.Replayed}, nil
	}
	if call.Operation != "canvas.get" && call.Operation != "asset.get" {
		return AssistantToolResult{}, operations.PermissionDenied("team_operation_denied", "团队助手暂不支持此操作")
	}
	if operationID != "" {
		return AssistantToolResult{}, operations.InvalidArg("unexpected_operation_id", "只读操作不接受 operationId")
	}
	result, err := s.Execute(ctx, token, call.Operation, call.Params)
	if err != nil {
		return AssistantToolResult{}, err
	}
	return AssistantToolResult{Result: result}, nil
}
