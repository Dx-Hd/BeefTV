package team

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"strings"

	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"

	"gorm.io/gorm"
)

type AssistantModelRequest struct {
	CallID          string          `json:"callId"`
	SessionID       string          `json:"sessionId,omitempty"`
	ModelKey        string          `json:"modelKey"`
	Prompt          string          `json:"prompt,omitempty"`
	Wire            json.RawMessage `json:"wire,omitempty"`
	CanvasRevision  int64           `json:"canvasRevision"`
	MaxOutputTokens int             `json:"maxOutputTokens"`
}

type AssistantModelQuote struct {
	CallID          string `json:"callId"`
	ModelKey        string `json:"modelKey"`
	CanvasRevision  int64  `json:"canvasRevision"`
	ConfigRevision  int64  `json:"configRevision"`
	RateRevision    int64  `json:"rateRevision"`
	Points          int64  `json:"points"`
	MaxOutputTokens int    `json:"maxOutputTokens"`
	State           string `json:"state"`
}

func assistantModelProposalView(row model.TeamAssistantModelProposal) AssistantModelQuote {
	return AssistantModelQuote{CallID: row.CallID, ModelKey: row.ModelKey, CanvasRevision: row.CanvasRevision, ConfigRevision: row.ConfigRevision, RateRevision: row.RateRevision, Points: row.Points, MaxOutputTokens: row.MaxOutputTokens, State: row.State}
}

func assistantModelProposalMatches(left, right model.TeamAssistantModelProposal) bool {
	return left.TurnID == right.TurnID && left.CallID == right.CallID && left.ModelKey == right.ModelKey && left.PromptHash == right.PromptHash && left.CanvasRevision == right.CanvasRevision && left.ConfigRevision == right.ConfigRevision && left.RateRevision == right.RateRevision && left.Points == right.Points && left.MaxOutputTokens == right.MaxOutputTokens && left.InputFingerprint == right.InputFingerprint && left.RequestFingerprint == right.RequestFingerprint && left.TargetFingerprint == right.TargetFingerprint && left.HeaderFingerprint == right.HeaderFingerprint
}

func (s *AssistantCanvas) inspectAssistantModelProposal(tx *gorm.DB, service *canvas.Service, member model.TeamMember, generator *Generation, request AssistantModelRequest) (model.TeamAssistantModelProposal, error) {
	if generator == nil || generator.db != s.workspace.db || generator.binder == nil || !validAssistantOperationID(request.CallID, 128) || request.ModelKey == "" || request.ModelKey != strings.TrimSpace(request.ModelKey) || request.CanvasRevision < 1 || request.MaxOutputTokens < 1 || (len(request.Wire) == 0 && (strings.TrimSpace(request.Prompt) == "" || len(request.Prompt) > 1<<20)) || (len(request.Wire) != 0 && request.Prompt != "") {
		return model.TeamAssistantModelProposal{}, ErrInvalid
	}
	if member.Role != RoleAdmin && member.Role != RoleEditor {
		return model.TeamAssistantModelProposal{}, ErrForbidden
	}
	if len(request.Wire) != 0 {
		if err := assistantSessionBinding(tx, s.turnID, request.SessionID); err != nil {
			return model.TeamAssistantModelProposal{}, operations.PermissionDenied("team_session_scope_denied", "回合不属于当前对话")
		}
		images, err := assistantWireImages(request.Wire)
		if err != nil {
			return model.TeamAssistantModelProposal{}, ErrGenerationMode
		}
		if err := s.authorizeAssistantImages(tx, request.SessionID, images); err != nil {
			return model.TeamAssistantModelProposal{}, err
		}
	}
	document, err := service.UserCanvasProject(member.TeamID, s.canvasID)
	if err != nil {
		return model.TeamAssistantModelProposal{}, err
	}
	var version struct {
		Revision int64 `json:"revision"`
	}
	if json.Unmarshal(document, &version) != nil || version.Revision != request.CanvasRevision {
		return model.TeamAssistantModelProposal{}, operations.Conflict("stale_revision", "画布已更新，请重新报价", nil)
	}
	price, err := points.New(tx).QuoteText(request.ModelKey, request.MaxOutputTokens)
	if errors.Is(err, points.ErrInvalid) {
		return model.TeamAssistantModelProposal{}, ErrGenerationPricing
	}
	if err != nil {
		return model.TeamAssistantModelProposal{}, err
	}
	domain, ok := generator.binder.BindDomain(tx).(textGenerationDomain)
	if !ok {
		return model.TeamAssistantModelProposal{}, ErrGenerationMode
	}
	config, configRevision, err := domain.TeamTextModel(request.ModelKey)
	if err != nil {
		return model.TeamAssistantModelProposal{}, err
	}
	var snapshot model.TeamTextSubmission
	var digest string
	if len(request.Wire) != 0 {
		_, snapshot, err = assistantModelWireRequest(context.Background(), config, request)
		digest = snapshot.RequestFingerprint
	} else {
		input := generation.Input{Mode: "text", Prompt: request.Prompt, Config: config}
		snapshot, err = generation.NewTeamTextSubmission(input, request.ModelKey, request.MaxOutputTokens)
		sum := sha256.Sum256([]byte(request.Prompt))
		digest = hex.EncodeToString(sum[:])
	}
	if err != nil {
		return model.TeamAssistantModelProposal{}, ErrGenerationMode
	}
	return model.TeamAssistantModelProposal{TurnID: s.turnID, CallID: request.CallID, ModelKey: price.ModelKey, PromptHash: digest, InputFingerprint: snapshot.InputFingerprint, RequestFingerprint: snapshot.RequestFingerprint, TargetFingerprint: snapshot.TargetFingerprint, HeaderFingerprint: snapshot.HeaderFingerprint, CanvasRevision: version.Revision, ConfigRevision: configRevision, RateRevision: price.RateRevision, Points: price.Points, MaxOutputTokens: price.MaxOutputTokens, State: "quoted"}, nil
}

func (s *AssistantCanvas) QuoteAssistantModel(ctx context.Context, token string, generator *Generation, request AssistantModelRequest) (AssistantModelQuote, error) {
	var quote AssistantModelQuote
	err := s.withTurn(ctx, token, false, true, func(tx *gorm.DB, service *canvas.Service, member model.TeamMember, _ model.TeamAssistantTurn) error {
		proposal, err := s.inspectAssistantModelProposal(tx, service, member, generator, request)
		if err != nil {
			return err
		}
		var existing model.TeamAssistantModelProposal
		err = tx.Where("turn_id = ? AND call_id = ?", s.turnID, request.CallID).First(&existing).Error
		if err == nil {
			if !assistantModelProposalMatches(existing, proposal) {
				return operations.Conflict("model_quote_changed", "请求或报价已变化，请使用新的调用编号", nil)
			}
			quote = assistantModelProposalView(existing)
			return nil
		}
		if !errors.Is(err, gorm.ErrRecordNotFound) {
			return err
		}
		if err := tx.Create(&proposal).Error; err != nil {
			return err
		}
		quote = assistantModelProposalView(proposal)
		return nil
	})
	return quote, err
}

// 确认仅记录意向；实际发送必须另行原子预留积分并接入持久发送栅栏。
func (s *AssistantCanvas) ConfirmAssistantModelQuote(ctx context.Context, token string, generator *Generation, request AssistantModelRequest, confirmed AssistantModelQuote) (AssistantModelQuote, error) {
	var quote AssistantModelQuote
	err := s.withTurn(ctx, token, false, true, func(tx *gorm.DB, service *canvas.Service, member model.TeamMember, _ model.TeamAssistantTurn) error {
		var saved model.TeamAssistantModelProposal
		if err := tx.Where("turn_id = ? AND call_id = ?", s.turnID, request.CallID).First(&saved).Error; err != nil {
			return err
		}
		current, err := s.inspectAssistantModelProposal(tx, service, member, generator, request)
		if err != nil {
			return err
		}
		if !assistantModelProposalMatches(saved, current) {
			return operations.Conflict("model_quote_changed", "请求或报价已变化，请重新报价", nil)
		}
		view := assistantModelProposalView(saved)
		if confirmed.CallID != view.CallID || confirmed.ModelKey != view.ModelKey || confirmed.CanvasRevision != view.CanvasRevision || confirmed.ConfigRevision != view.ConfigRevision || confirmed.RateRevision != view.RateRevision || confirmed.Points != view.Points || confirmed.MaxOutputTokens != view.MaxOutputTokens {
			return operations.InvalidArg("confirmation_mismatch", "确认内容与模型报价不一致")
		}
		if saved.State == "quoted" {
			updated := tx.Model(&model.TeamAssistantModelProposal{}).Where("turn_id = ? AND call_id = ? AND state = ?", s.turnID, request.CallID, "quoted").Update("state", "confirmed_unreserved")
			if updated.Error != nil {
				return updated.Error
			}
			if updated.RowsAffected != 1 {
				return operations.Conflict("confirmation_changed", "模型报价确认状态已变化", nil)
			}
			view.State = "confirmed_unreserved"
		} else if saved.State != "confirmed_unreserved" {
			return ErrForbidden
		}
		quote = view
		return nil
	})
	return quote, err
}
