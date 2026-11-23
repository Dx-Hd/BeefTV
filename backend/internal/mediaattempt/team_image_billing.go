package mediaattempt

import (
	"context"
	"encoding/json"
	"errors"
	"reflect"
	"strings"

	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/localcrypto"
	"infinite-canvas/backend/internal/model"
)

var errTeamMediaAdmission = errors.New("团队媒体请求与积分记录不一致，未发送上游")

type teamImageAdmission struct {
	fingerprint    string
	expectedInput  *string
	promotedCipher string
	workflow       bool
}

func (s *Service) teamMediaCharge(ctx context.Context, task model.Task) (*model.TeamGenerationCharge, context.Context, error) {
	db := s.repo.DB()
	hasTeams, hasCharges := db.Migrator().HasTable(&model.Team{}), db.Migrator().HasTable(&model.TeamGenerationCharge{})
	var teams, charges int64
	if hasTeams {
		if err := db.Model(&model.Team{}).Where("id = ?", task.UserID).Count(&teams).Error; err != nil {
			return nil, ctx, err
		}
	}
	if hasCharges && teams == 0 {
		if err := db.Model(&model.TeamGenerationCharge{}).Where("team_id = ? AND task_id = ?", task.UserID, task.ID).Count(&charges).Error; err != nil {
			return nil, ctx, err
		}
	}
	if teams == 0 && charges == 0 {
		return nil, ctx, nil
	}
	if teams == 0 || !hasCharges {
		return nil, ctx, errTeamMediaAdmission
	}
	ctx = s.runtime.ForTask(ctx, task)
	guard := generation.NewTeamPricingGuard(s.repo)
	if guard == nil {
		return nil, ctx, errTeamMediaAdmission
	}
	charge, err := guard.TeamTaskCharge(ctx)
	return charge, ctx, err
}

func (s *Service) verifyTeamImageWire(ctx context.Context, task model.Task, wire WireRequest) (*model.TeamGenerationCharge, error) {
	plain, err := s.secrets.DecryptInputJSON(task.InputJSON)
	if err != nil {
		return nil, errTeamMediaAdmission
	}
	var input generation.Input
	if json.Unmarshal([]byte(plain), &input) != nil {
		return nil, errTeamMediaAdmission
	}
	guard := generation.NewTeamPricingGuard(s.repo)
	return guard.VerifyFrozenImage(ctx, input, wire.ChannelID, wire.URL, wire.Header.Get("Content-Type"), wire.Body)
}

func (s *Service) admitTeamImage(ctx context.Context, task model.Task, row *model.ImageSubmission, wire *WireRequest) (*teamImageAdmission, error) {
	charge, checkCtx, err := s.teamMediaCharge(ctx, task)
	if err != nil || charge == nil {
		return nil, err
	}
	if charge.Status != "reserved" && charge.Status != "settled" {
		return nil, errTeamMediaAdmission
	}
	fingerprint := model.TeamGenerationChargeFingerprint(*charge)
	guard := generation.NewTeamPricingGuard(s.repo)
	workflow, err := guard.TeamWorkflowImageStep(checkCtx, charge)
	if err != nil {
		return nil, err
	}
	if workflow && row != nil && (row.SendCount > 0 || row.ResponseAccepted || row.TeamSendState == model.TeamSendUncertain) {
		return nil, generation.SubmissionUnknownError{Cause: errTeamMediaAdmission}
	}
	if wire.TeamChargeFingerprint != "" {
		if row == nil || !strings.HasPrefix(row.RequestCipher, localcrypto.Prefix) || wire.TeamChargeFingerprint != fingerprint {
			return nil, errTeamMediaAdmission
		}
		var expectedInput *string
		if workflow || charge.MediaCharacterProofHash != "" || wire.TeamCharacterContext != nil {
			current, err := s.repo.TaskForUser(task.UserID, task.ID)
			if err != nil || current.RouteRun != task.RouteRun {
				return nil, errTeamMediaAdmission
			}
			_, character, err := s.teamMediaContexts(*current)
			if err != nil || !reflect.DeepEqual(character, wire.TeamCharacterContext) {
				return nil, errTeamMediaAdmission
			}
			verified, err := s.verifyTeamImageWire(s.runtime.ForTask(checkCtx, *current), *current, *wire)
			if err != nil || verified == nil || model.TeamGenerationChargeFingerprint(*verified) != fingerprint {
				return nil, errTeamMediaAdmission
			}
			expectedInput = &current.InputJSON
		}
		return &teamImageAdmission{fingerprint: fingerprint, expectedInput: expectedInput, workflow: workflow}, nil
	}
	// Revalidate old frozen records that lack an admission witness.
	current, err := s.repo.TaskForUser(task.UserID, task.ID)
	if err != nil || current.RouteRun != task.RouteRun {
		return nil, errTeamMediaAdmission
	}
	wire.TeamSkillContext, wire.TeamCharacterContext, err = s.teamMediaContexts(*current)
	if err != nil {
		return nil, errTeamMediaAdmission
	}
	checkCtx = s.runtime.ForTask(checkCtx, *current)
	verified, err := s.verifyTeamImageWire(checkCtx, *current, *wire)
	if err != nil || verified == nil || model.TeamGenerationChargeFingerprint(*verified) != fingerprint {
		return nil, errTeamMediaAdmission
	}
	wire.TeamChargeFingerprint = fingerprint
	admission := &teamImageAdmission{fingerprint: fingerprint, expectedInput: &current.InputJSON, workflow: workflow}
	if row != nil {
		raw, err := json.Marshal(wire)
		if err != nil {
			return nil, errTeamMediaAdmission
		}
		admission.promotedCipher, err = s.secrets.Encrypt(string(raw))
		if err != nil {
			return nil, errTeamMediaAdmission
		}
	}
	return admission, nil
}
