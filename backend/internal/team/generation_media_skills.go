package team

import (
	"context"
	"errors"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

// compileTeamMediaSkills freezes the selected content and its authorization
// evidence together; the source prompt is retained privately for send-time review.
func (g *Generation) compileTeamMediaSkills(tx *gorm.DB, member model.TeamMember, target *operations.GenerationTarget, lock bool) (string, error) {
	source := target.Prompt
	prompt, proofs, err := storyboardSkills(tx, g, member, lock)(source)
	if err != nil {
		return "", err
	}
	if len(proofs) == 0 {
		return "", nil
	}
	hash, err := storyboardDigest(struct {
		Version int                    `json:"version"`
		Prompt  string                 `json:"prompt"`
		Proofs  []storyboardSkillProof `json:"proofs"`
	}{1, prompt, proofs})
	if err != nil {
		return "", err
	}
	target.Prompt = prompt
	target.TeamSkillContext = &model.TeamMediaSkillContext{SourcePrompt: source, EffectivePrompt: prompt, ProofHash: hash}
	return hash, nil
}

// ValidateTeamMediaSkillSendTx runs inside the transaction that claims a send.
// An empty proof is valid only for an operation admitted without linked skills.
func (g *Generation) ValidateTeamMediaSkillSendTx(ctx context.Context, tx *gorm.DB, charge model.TeamGenerationCharge, skill *model.TeamMediaSkillContext) error {
	if ctx == nil || tx == nil || tx.Statement == nil || g == nil || g.binder == nil {
		return ErrGenerationChanged
	}
	if !repository.IsAtomicTransaction(tx) {
		return ErrGenerationChanged
	}
	if err := ctx.Err(); err != nil {
		return err
	}
	if charge.MediaSkillProofHash == "" && skill == nil {
		return nil
	}
	if skill == nil || len(charge.MediaSkillProofHash) != 64 || skill.ProofHash != charge.MediaSkillProofHash || skill.SourcePrompt == "" || charge.TeamID == "" || charge.MemberID == "" || (charge.Kind != "image" && charge.Kind != "video" && charge.Kind != "audio") {
		return ErrGenerationChanged
	}
	var member model.TeamMember
	if err := tx.WithContext(ctx).Where("id = ? AND team_id = ? AND active = ? AND role IN ?", charge.MemberID, charge.TeamID, true, []string{RoleAdmin, RoleEditor}).First(&member).Error; err != nil {
		if errors.Is(err, gorm.ErrRecordNotFound) {
			return ErrGenerationChanged
		}
		return err
	}
	target := operations.GenerationTarget{Prompt: skill.SourcePrompt}
	hash, err := g.compileTeamMediaSkills(tx.WithContext(ctx), member, &target, true)
	if err != nil || hash != charge.MediaSkillProofHash || target.Prompt != skill.EffectivePrompt {
		return ErrGenerationChanged
	}
	return ctx.Err()
}
