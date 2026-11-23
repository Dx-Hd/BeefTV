package team

import (
	"bytes"
	"context"
	"encoding/json"
	"net/http"
	"strings"

	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/outbound"
)

type artCritiqueWireSnapshot struct {
	RequestSHA256 string
	TargetSHA256  string
	HeadersSHA256 string
	ResourceID    string
	ContentSHA256 string
	Stage         string
}

type artCritiqueToolCall struct {
	ID       string `json:"id"`
	Type     string `json:"type"`
	Function struct {
		Name      string `json:"name"`
		Arguments string `json:"arguments"`
	} `json:"function"`
}

type artCritiqueToolResponse struct {
	Content   string                `json:"content"`
	ToolCalls []artCritiqueToolCall `json:"toolCalls"`
}

func artCritiqueWireRequest(ctx context.Context, prepared artCritiquePrepared) (*http.Request, artCritiqueWireSnapshot, error) {
	config := prepared.config
	if len(prepared.wire) == 0 || prepared.resourceID == "" || len(prepared.contentSHA) != 64 || prepared.stage == "" || strings.TrimSpace(config.APIKey) == "" || config.InterfaceType != string(model.ChannelInterfaceChatCompletion) {
		return nil, artCritiqueWireSnapshot{}, ErrGenerationMode
	}
	target := generation.TextRequestURL(config.BaseURL, model.ChannelInterfaceType(config.InterfaceType))
	wire := bytes.Clone(prepared.wire)
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, target, bytes.NewReader(wire))
	if err != nil || req.URL == nil || req.URL.User != nil || req.URL.Fragment != "" || req.URL.Hostname() == "" || (req.URL.Scheme != "http" && req.URL.Scheme != "https") {
		return nil, artCritiqueWireSnapshot{}, ErrGenerationMode
	}
	headers, err := outbound.NormalizeOutboundHeaders(config.Headers)
	if err != nil {
		return nil, artCritiqueWireSnapshot{}, ErrGenerationMode
	}
	generation.ApplyAuth(req, config)
	req.Header.Set("Content-Type", "application/json")
	outbound.ApplyOutboundHeaders(req, headers)
	outbound.ApplyDefaultOutboundHeaders(req)
	req.GetBody = nil
	encodedHeaders, err := json.Marshal(req.Header)
	if err != nil {
		return nil, artCritiqueWireSnapshot{}, err
	}
	return req, artCritiqueWireSnapshot{RequestSHA256: artCritiqueDigest(wire), TargetSHA256: artCritiqueDigest([]byte(req.URL.String())), HeadersSHA256: artCritiqueDigest(encodedHeaders), ResourceID: prepared.resourceID, ContentSHA256: prepared.contentSHA, Stage: prepared.stage}, nil
}

func artCritiqueDecodeResponse(raw []byte, stage string) (artCritiqueToolResponse, error) {
	var response artCritiqueToolResponse
	if len(raw) == 0 || len(raw) > 4<<20 {
		return response, ErrGenerationReview
	}
	var envelope struct {
		Choices []struct {
			FinishReason string `json:"finish_reason"`
			Message      struct {
				Content   string          `json:"content"`
				ToolCalls json.RawMessage `json:"tool_calls"`
			} `json:"message"`
		} `json:"choices"`
	}
	if json.Unmarshal(raw, &envelope) != nil || len(envelope.Choices) != 1 {
		return artCritiqueToolResponse{}, ErrGenerationReview
	}
	choice := envelope.Choices[0]
	response.Content = choice.Message.Content
	response.ToolCalls = []artCritiqueToolCall{}
	if len(choice.Message.ToolCalls) != 0 && string(choice.Message.ToolCalls) != "null" && json.Unmarshal(choice.Message.ToolCalls, &response.ToolCalls) != nil {
		return artCritiqueToolResponse{}, ErrGenerationReview
	}
	if !((choice.FinishReason == "tool_calls" && len(response.ToolCalls) == 1) || (choice.FinishReason == "stop" && len(response.ToolCalls) == 0)) || !validArtCritiqueToolResponse(response, stage) {
		return artCritiqueToolResponse{}, ErrGenerationReview
	}
	return response, nil
}

func validArtCritiqueToolResponse(response artCritiqueToolResponse, stage string) bool {
	var raw string
	if len(response.ToolCalls) == 0 {
		raw = response.Content
	} else if len(response.ToolCalls) == 1 {
		call := response.ToolCalls[0]
		if call.ID == "" || call.Type != "function" || call.Function.Name != stage {
			return false
		}
		raw = call.Function.Arguments
	} else {
		return false
	}
	var result map[string]any
	return len(raw) > 0 && len(raw) <= 1<<20 && json.Unmarshal([]byte(raw), &result) == nil && result != nil
}

// Admission must atomically revalidate and claim a persisted, reserved stage before returning nil.
func dispatchArtCritiqueWire(ctx context.Context, prepared artCritiquePrepared, expected artCritiqueWireSnapshot, admit func() error) (string, artCritiqueToolResponse, error) {
	if admit == nil {
		return "unclaimed", artCritiqueToolResponse{}, ErrGenerationReview
	}
	req, actual, err := artCritiqueWireRequest(ctx, prepared)
	if err != nil || actual != expected {
		return "unclaimed", artCritiqueToolResponse{}, ErrGenerationChanged
	}
	claimed := false
	data, _, err := generation.DoBinaryWithDispatchAdmission(req, func() error {
		if err := admit(); err != nil {
			return err
		}
		claimed = true
		return nil
	})
	if !claimed {
		return "unclaimed", artCritiqueToolResponse{}, ErrGenerationReview
	}
	if err != nil {
		return "unknown", artCritiqueToolResponse{}, ErrGenerationReview
	}
	response, err := artCritiqueDecodeResponse(data, prepared.stage)
	if err != nil {
		return "unknown", artCritiqueToolResponse{}, ErrGenerationReview
	}
	return "received", response, nil
}
