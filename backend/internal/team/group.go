package team

import (
	"errors"
	"strings"

	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
	"gorm.io/gorm/clause"
)

func (s *Service) CreateGroup(teamID string, principal Principal, name string) (model.TeamGroup, error) {
	name = strings.TrimSpace(name)
	if !validName(name) {
		return model.TeamGroup{}, ErrInvalid
	}
	group := model.TeamGroup{ID: kernel.NewID(), TeamID: teamID, Name: name}
	err := s.db.Transaction(func(tx *gorm.DB) error {
		if _, err := authorize(tx, teamID, principal, RoleAdmin); err != nil {
			return err
		}
		return tx.Create(&group).Error
	})
	return group, err
}

func (s *Service) RenameGroup(teamID, groupID string, principal Principal, name string) error {
	name = strings.TrimSpace(name)
	if !validName(name) {
		return ErrInvalid
	}
	return s.db.Transaction(func(tx *gorm.DB) error {
		if _, err := authorize(tx, teamID, principal, RoleAdmin); err != nil {
			return err
		}
		result := tx.Model(&model.TeamGroup{}).Where("team_id = ? AND id = ?", teamID, groupID).Update("name", name)
		if result.Error != nil {
			return result.Error
		}
		if result.RowsAffected != 1 {
			return gorm.ErrRecordNotFound
		}
		return nil
	})
}

func (s *Service) DeleteGroup(teamID, groupID string, principal Principal) error {
	return s.db.Transaction(func(tx *gorm.DB) error {
		if _, err := authorize(tx, teamID, principal, RoleAdmin); err != nil {
			return err
		}
		var group model.TeamGroup
		if err := tx.Where("team_id = ? AND id = ?", teamID, groupID).First(&group).Error; err != nil {
			return err
		}
		if err := tx.Where("group_id = ?", group.ID).Delete(&model.TeamGroupMember{}).Error; err != nil {
			return err
		}
		return tx.Delete(&group).Error
	})
}

func (s *Service) Groups(teamID string, principal Principal) ([]model.TeamGroup, []model.TeamGroupMember, error) {
	if _, err := authorize(s.db, teamID, principal, RoleAdmin, RoleEditor, RoleViewer); err != nil {
		return nil, nil, err
	}
	groups := make([]model.TeamGroup, 0)
	if err := s.db.Where("team_id = ?", teamID).Order("created_at, id").Find(&groups).Error; err != nil {
		return nil, nil, err
	}
	members := make([]model.TeamGroupMember, 0)
	err := s.db.Model(&model.TeamGroupMember{}).Joins("JOIN dxtv_team_groups ON dxtv_team_groups.id = dxtv_team_group_members.group_id").Where("dxtv_team_groups.team_id = ?", teamID).Find(&members).Error
	return groups, members, err
}

func (s *Service) SetGroupMember(teamID, groupID, memberID string, principal Principal, present bool) error {
	return s.db.Transaction(func(tx *gorm.DB) error {
		if _, err := authorize(tx, teamID, principal, RoleAdmin); err != nil {
			return err
		}
		var group model.TeamGroup
		if err := tx.Where("team_id = ? AND id = ?", teamID, groupID).First(&group).Error; err != nil {
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return ErrForbidden
			}
			return err
		}
		var member model.TeamMember
		if err := tx.Where("team_id = ? AND id = ?", teamID, memberID).First(&member).Error; err != nil {
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return ErrForbidden
			}
			return err
		}
		link := model.TeamGroupMember{GroupID: groupID, MemberID: memberID}
		if present {
			return tx.Clauses(clause.OnConflict{DoNothing: true}).Create(&link).Error
		}
		return tx.Where("group_id = ? AND member_id = ?", groupID, memberID).Delete(&model.TeamGroupMember{}).Error
	})
}
