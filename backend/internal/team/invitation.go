package team

import (
	"errors"
	"time"

	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

func (s *Service) Invitations(teamID string, principal Principal) ([]model.TeamInvitation, error) {
	if _, err := authorize(s.db, teamID, principal, RoleAdmin); err != nil {
		return nil, err
	}
	result := make([]model.TeamInvitation, 0)
	err := s.db.Where("team_id = ?", teamID).Order("created_at DESC, id DESC").Limit(100).Find(&result).Error
	return result, err
}

func (s *Service) RevokeInvitation(teamID, invitationID string, principal Principal) error {
	return s.db.Transaction(func(tx *gorm.DB) error {
		if _, err := authorize(tx, teamID, principal, RoleAdmin); err != nil {
			return err
		}
		var invitation model.TeamInvitation
		if err := tx.Where("team_id = ? AND id = ?", teamID, invitationID).First(&invitation).Error; err != nil {
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return ErrInvitation
			}
			return err
		}
		if invitation.UsedAt != nil {
			return ErrInvitation
		}
		if invitation.RevokedAt != nil {
			return nil
		}
		updated := tx.Model(&model.TeamInvitation{}).Where("id = ? AND used_at IS NULL AND revoked_at IS NULL", invitation.ID).Update("revoked_at", time.Now().UTC())
		if updated.Error != nil {
			return updated.Error
		}
		if updated.RowsAffected != 1 {
			return ErrInvitation
		}
		return nil
	})
}
