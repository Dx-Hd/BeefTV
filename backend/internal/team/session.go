package team

import (
	"errors"
	"strings"
	"time"

	"infinite-canvas/backend/internal/model"

	"golang.org/x/crypto/bcrypt"
	"gorm.io/gorm"
)

const dummyPasswordHash = "$2a$10$N9qo8uLOickgx2ZMRZoMyeIjZAgcfl7p92ldGxad68LJZdL17lhWy"

func (s *Service) Login(teamID, login, password string) (model.TeamMember, string, error) {
	login = strings.ToLower(strings.TrimSpace(login))
	if strings.TrimSpace(teamID) == "" || !validName(login) || len(password) > 72 {
		return model.TeamMember{}, "", ErrCredentials
	}
	value, hash, err := secret()
	if err != nil {
		return model.TeamMember{}, "", err
	}
	now := time.Now().UTC()
	var member model.TeamMember
	denied := false
	err = s.db.Transaction(func(tx *gorm.DB) error {
		err := tx.Where("team_id = ? AND login = ?", teamID, login).First(&member).Error
		if errors.Is(err, gorm.ErrRecordNotFound) {
			_ = bcrypt.CompareHashAndPassword([]byte(dummyPasswordHash), []byte(password))
			denied = true
			return nil
		}
		if err != nil {
			return err
		}
		match := bcrypt.CompareHashAndPassword([]byte(member.PasswordHash), []byte(password)) == nil
		if !member.Active || (member.LockedUntil != nil && member.LockedUntil.After(now)) {
			denied = true
			return nil
		}
		if !match {
			failures := member.LoginFailures + 1
			updates := map[string]any{"login_failures": failures}
			if failures >= 5 {
				updates["login_failures"] = 0
				updates["locked_until"] = now.Add(15 * time.Minute)
			}
			denied = true
			return tx.Model(&model.TeamMember{}).Where("id = ?", member.ID).Updates(updates).Error
		}
		if err := tx.Model(&model.TeamMember{}).Where("id = ?", member.ID).Updates(map[string]any{"login_failures": 0, "locked_until": nil}).Error; err != nil {
			return err
		}
		return tx.Create(&model.TeamSession{SecretHash: hash, MemberID: member.ID, ExpiresAt: now.Add(30 * 24 * time.Hour)}).Error
	})
	if err != nil {
		return model.TeamMember{}, "", err
	}
	if denied {
		return model.TeamMember{}, "", ErrCredentials
	}
	member.LoginFailures = 0
	member.LockedUntil = nil
	return member, value, nil
}

func (s *Service) Logout(token string) error {
	if len(token) != 43 {
		return ErrCredentials
	}
	return s.db.Where("secret_hash = ?", secretHash(token)).Delete(&model.TeamSession{}).Error
}
