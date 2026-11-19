package mediaattempt

import (
	"context"
	"encoding/json"
	"reflect"

	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

func (s *Service) teamMediaContexts(task model.Task) (*model.TeamMediaSkillContext, *model.TeamMediaCharacterContext, error) {
	plain, err := s.secrets.DecryptInputJSON(task.InputJSON)
	if err != nil {
		return nil, nil, errTeamMediaAdmission
	}
	var input generation.Input
	if json.Unmarshal([]byte(plain), &input) != nil {
		return nil, nil, errTeamMediaAdmission
	}
	if (input.TeamSkillContext != nil && input.Prompt != input.TeamSkillContext.EffectivePrompt) ||
		(input.TeamCharacterContext != nil && input.Prompt != input.TeamCharacterContext.EffectivePrompt) {
		return nil, nil, errTeamMediaAdmission
	}
	return input.TeamSkillContext, input.TeamCharacterContext, nil
}

func (s *Service) teamMediaSkillSendCheck(ctx context.Context, skill *model.TeamMediaSkillContext) repository.TeamMediaSendCheck {
	return func(tx *gorm.DB, charge model.TeamGenerationCharge) error {
		if charge.MediaSkillProofHash == "" && skill == nil {
			return nil
		}
		if skill == nil || charge.MediaSkillProofHash == "" || skill.ProofHash != charge.MediaSkillProofHash || s.runtime == nil {
			return errTeamMediaAdmission
		}
		validator := s.runtime.TeamMediaSkillSendPort()
		if validator == nil {
			return errTeamMediaAdmission
		}
		return validator.ValidateTeamMediaSkillSendTx(ctx, tx, charge, skill)
	}
}

func (s *Service) teamMediaCharacterSendCheck(ctx context.Context, task model.Task, character *model.TeamMediaCharacterContext) repository.TeamMediaSendCheck {
	return func(tx *gorm.DB, charge model.TeamGenerationCharge) error {
		_, taskCharacter, err := s.teamMediaContexts(task)
		if err != nil || !reflect.DeepEqual(taskCharacter, character) {
			return errTeamMediaAdmission
		}
		if charge.MediaCharacterProofHash == "" && character == nil {
			return nil
		}
		if character == nil || charge.MediaCharacterProofHash == "" || character.ProofHash != charge.MediaCharacterProofHash || s.runtime == nil {
			return errTeamMediaAdmission
		}
		validator, ok := s.runtime.TeamMediaSkillSendPort().(generation.TeamMediaCharacterSendPort)
		if !ok || validator == nil {
			return errTeamMediaAdmission
		}
		return validator.ValidateTeamMediaCharacterSendTx(ctx, tx, charge, task, character)
	}
}
