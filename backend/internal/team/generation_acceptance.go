package team

import (
	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

// generationAcceptance joins a local consumer's state transition to the same
// transaction as the task and its point reservation.
type generationAcceptance func(*gorm.DB, model.TeamGenerationCharge) error

func applyGenerationAcceptance(tx *gorm.DB, charge model.TeamGenerationCharge, accept generationAcceptance) error {
	if accept == nil {
		return nil
	}
	return accept(tx, charge)
}

func (g *Generation) acceptGenerationReplay(token string, existing model.TeamGenerationCharge, found bool, priorErr error, accept generationAcceptance) (model.TeamGenerationCharge, bool, error) {
	if priorErr != nil || !found || accept == nil {
		return existing, found, priorErr
	}
	err := g.db.Transaction(func(tx *gorm.DB) error {
		member, err := generationMember(tx, token)
		if err != nil {
			return err
		}
		var charge model.TeamGenerationCharge
		if err := tx.Where("id = ? AND team_id = ? AND member_id = ? AND operation_id = ? AND request_hash = ?", existing.ID, member.TeamID, member.ID, existing.OperationID, existing.RequestHash).First(&charge).Error; err != nil {
			return err
		}
		existing = charge
		return accept(tx, charge)
	})
	return existing, true, err
}
