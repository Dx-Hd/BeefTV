package team

import (
	"errors"

	"gorm.io/gorm"
	"infinite-canvas/backend/internal/model"
)

type PointAvailability struct {
	Required        int64  `json:"required"`
	TeamBalance     int64  `json:"teamBalance"`
	MemberRemaining *int64 `json:"memberRemaining"`
	Available       int64  `json:"available"`
	Shortage        string `json:"shortage,omitempty"`
}

func remainingMemberPoints(tx *gorm.DB, teamID, memberID string) (*int64, error) {
	var limit model.TeamMemberPointLimit
	err := tx.First(&limit, "team_id = ? AND member_id = ?", teamID, memberID).Error
	if errors.Is(err, gorm.ErrRecordNotFound) {
		return nil, nil
	}
	if err != nil || limit.Limit == nil {
		return nil, err
	}
	remaining := *limit.Limit
	if remaining < 0 || remaining > maxPoints {
		return nil, ErrPointLimit
	}
	rows, err := tx.Model(&model.TeamGenerationCharge{}).Select("points").Where("team_id = ? AND member_id = ? AND status IN ?", teamID, memberID, []string{"reserved", "settled"}).Rows()
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	for rows.Next() {
		var used int64
		if err := rows.Scan(&used); err != nil {
			return nil, err
		}
		if used < 0 || used > maxPoints {
			return nil, ErrPointLimit
		}
		remaining -= min(used, remaining)
	}
	return &remaining, rows.Err()
}

func (s *Service) AvailablePoints(teamID, memberID string, required int64) (PointAvailability, error) {
	var result PointAvailability
	if required < 0 || required > maxPoints {
		return result, ErrInvalid
	}
	err := s.db.Transaction(func(tx *gorm.DB) error {
		if _, err := authorize(tx, teamID, Principal{MemberID: memberID}, RoleAdmin, RoleEditor, RoleViewer); err != nil {
			return err
		}
		if err := reconcileTeamCharges(tx, teamID); err != nil {
			return err
		}
		var account model.TeamPointAccount
		if err := tx.First(&account, "team_id = ?", teamID).Error; err != nil {
			return err
		}
		left, err := remainingMemberPoints(tx, teamID, memberID)
		if err != nil {
			return err
		}
		result = PointAvailability{Required: required, TeamBalance: account.Balance, MemberRemaining: left, Available: account.Balance}
		if left != nil {
			result.Available = min(result.Available, *left)
		}
		switch {
		case required > account.Balance && left != nil && required > *left:
			result.Shortage = "both"
		case required > account.Balance:
			result.Shortage = "team"
		case left != nil && required > *left:
			result.Shortage = "member"
		}
		return nil
	})
	return result, err
}
