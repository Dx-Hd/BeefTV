package team

import (
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"errors"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"

	"golang.org/x/crypto/bcrypt"
	"gorm.io/gorm"
)

var (
	ErrInvalid     = errors.New("团队信息无效")
	ErrForbidden   = errors.New("没有团队操作权限")
	ErrInvitation  = errors.New("邀请无效或已过期")
	ErrCredentials = errors.New("登录信息无效或账号已停用")
	ErrLoginTaken  = errors.New("团队内登录名已存在")
)

const (
	RoleAdmin  = "admin"
	RoleEditor = "editor"
	RoleViewer = "viewer"
)

type Principal struct {
	WorkspaceID    string
	MemberID       string
	pointAccountID string
}

type Service struct {
	db *gorm.DB
}

func New(db *gorm.DB) *Service { return &Service{db: db} }

func validName(value string) bool {
	value = strings.TrimSpace(value)
	return value != "" && utf8.RuneCountInString(value) <= 80 && strings.IndexFunc(value, unicode.IsControl) < 0
}

func validRole(role string) bool {
	return role == RoleAdmin || role == RoleEditor || role == RoleViewer
}

func secret() (string, string, error) {
	bytes := make([]byte, 32)
	if _, err := rand.Read(bytes); err != nil {
		return "", "", err
	}
	value := base64.RawURLEncoding.EncodeToString(bytes)
	return value, secretHash(value), nil
}

func secretHash(value string) string {
	sum := sha256.Sum256([]byte(value))
	return hex.EncodeToString(sum[:])
}

func (s *Service) Create(workspaceID, name string) (model.Team, error) {
	name = strings.TrimSpace(name)
	if strings.TrimSpace(workspaceID) == "" || !validName(name) {
		return model.Team{}, ErrInvalid
	}
	team := model.Team{ID: kernel.NewID(), WorkspaceID: workspaceID, Name: name}
	err := s.db.Transaction(func(tx *gorm.DB) error {
		var workspace model.Workspace
		if err := tx.First(&workspace, "id = ?", workspaceID).Error; err != nil {
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return ErrForbidden
			}
			return err
		}
		if err := tx.Create(&team).Error; err != nil {
			return err
		}
		return tx.Create(&model.TeamPointAccount{TeamID: team.ID, Balance: 0}).Error
	})
	return team, err
}

func authorize(tx *gorm.DB, teamID string, principal Principal, roles ...string) (model.Team, error) {
	var team model.Team
	if err := tx.First(&team, "id = ?", teamID).Error; err != nil {
		if errors.Is(err, gorm.ErrRecordNotFound) {
			return team, ErrForbidden
		}
		return team, err
	}
	if principal.WorkspaceID != "" && principal.WorkspaceID == team.WorkspaceID && principal.MemberID == "" {
		return team, nil
	}
	if principal.MemberID == "" {
		return team, ErrForbidden
	}
	var member model.TeamMember
	if err := tx.Where("team_id = ? AND id = ? AND active = ?", teamID, principal.MemberID, true).First(&member).Error; err != nil {
		if errors.Is(err, gorm.ErrRecordNotFound) {
			return team, ErrForbidden
		}
		return team, err
	}
	for _, role := range roles {
		if role == member.Role {
			return team, nil
		}
	}
	return team, ErrForbidden
}

func (s *Service) List(workspaceID string) ([]model.Team, error) {
	if strings.TrimSpace(workspaceID) == "" {
		return nil, ErrForbidden
	}
	teams := make([]model.Team, 0)
	err := s.db.Where("workspace_id = ?", workspaceID).Order("created_at, id").Find(&teams).Error
	return teams, err
}

func (s *Service) Invite(teamID string, principal Principal, role string, expiresAt time.Time) (model.TeamInvitation, string, error) {
	now := time.Now().UTC()
	if !validRole(role) || !expiresAt.After(now) || expiresAt.After(now.Add(30*24*time.Hour)) {
		return model.TeamInvitation{}, "", ErrInvalid
	}
	value, hash, err := secret()
	if err != nil {
		return model.TeamInvitation{}, "", err
	}
	invitation := model.TeamInvitation{ID: kernel.NewID(), TeamID: teamID, SecretHash: hash, Role: role, ExpiresAt: expiresAt.UTC()}
	err = s.db.Transaction(func(tx *gorm.DB) error {
		if _, err := authorize(tx, teamID, principal, RoleAdmin); err != nil {
			return err
		}
		return tx.Create(&invitation).Error
	})
	if err != nil {
		return model.TeamInvitation{}, "", err
	}
	return invitation, value, nil
}

func (s *Service) Join(invitation, login, displayName, password string) (model.TeamMember, string, error) {
	login = strings.ToLower(strings.TrimSpace(login))
	displayName = strings.TrimSpace(displayName)
	if !validName(login) || !validName(displayName) || len(password) < 12 || len(password) > 72 || len(invitation) != 43 {
		return model.TeamMember{}, "", ErrInvalid
	}
	passwordHash, err := bcrypt.GenerateFromPassword([]byte(password), bcrypt.DefaultCost)
	if err != nil {
		return model.TeamMember{}, "", err
	}
	sessionValue, sessionHash, err := secret()
	if err != nil {
		return model.TeamMember{}, "", err
	}
	now := time.Now().UTC()
	var member model.TeamMember
	err = s.db.Transaction(func(tx *gorm.DB) error {
		var invite model.TeamInvitation
		if err := tx.Where("secret_hash = ? AND used_at IS NULL AND revoked_at IS NULL AND expires_at > ?", secretHash(invitation), now).First(&invite).Error; err != nil {
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return ErrInvitation
			}
			return err
		}
		var count int64
		if err := tx.Model(&model.TeamMember{}).Where("team_id = ? AND login = ?", invite.TeamID, login).Count(&count).Error; err != nil {
			return err
		}
		if count != 0 {
			return ErrLoginTaken
		}
		member = model.TeamMember{ID: kernel.NewID(), TeamID: invite.TeamID, Login: login, DisplayName: displayName, PasswordHash: string(passwordHash), Role: invite.Role, Active: true}
		if err := tx.Create(&member).Error; err != nil {
			return err
		}
		updated := tx.Model(&model.TeamInvitation{}).Where("id = ? AND used_at IS NULL AND revoked_at IS NULL AND expires_at > ?", invite.ID, now).Update("used_at", now)
		if updated.Error != nil {
			return updated.Error
		}
		if updated.RowsAffected != 1 {
			return ErrInvitation
		}
		return tx.Create(&model.TeamSession{SecretHash: sessionHash, MemberID: member.ID, ExpiresAt: now.Add(30 * 24 * time.Hour)}).Error
	})
	if err != nil {
		return model.TeamMember{}, "", err
	}
	return member, sessionValue, nil
}

func (s *Service) Authenticate(token string) (model.TeamMember, error) {
	return authenticate(s.db, token)
}

func authenticate(db *gorm.DB, token string) (model.TeamMember, error) {
	if len(token) != 43 {
		return model.TeamMember{}, ErrCredentials
	}
	var session model.TeamSession
	if err := db.Where("secret_hash = ? AND expires_at > ?", secretHash(token), time.Now().UTC()).First(&session).Error; err != nil {
		if errors.Is(err, gorm.ErrRecordNotFound) {
			return model.TeamMember{}, ErrCredentials
		}
		return model.TeamMember{}, err
	}
	var member model.TeamMember
	if err := db.Where("id = ? AND active = ?", session.MemberID, true).First(&member).Error; err != nil {
		if errors.Is(err, gorm.ErrRecordNotFound) {
			return model.TeamMember{}, ErrCredentials
		}
		return model.TeamMember{}, err
	}
	return member, nil
}

func (s *Service) Members(teamID string, principal Principal) ([]model.TeamMember, error) {
	if _, err := authorize(s.db, teamID, principal, RoleAdmin, RoleEditor, RoleViewer); err != nil {
		return nil, err
	}
	members := make([]model.TeamMember, 0)
	err := s.db.Where("team_id = ?", teamID).Order("created_at, id").Find(&members).Error
	return members, err
}

func (s *Service) UpdateMember(teamID, memberID string, principal Principal, role string, active *bool) error {
	if (role == "" && active == nil) || (role != "" && !validRole(role)) {
		return ErrInvalid
	}
	updates := map[string]any{}
	if role != "" {
		updates["role"] = role
	}
	if active != nil {
		updates["active"] = *active
	}
	return s.db.Transaction(func(tx *gorm.DB) error {
		if _, err := authorize(tx, teamID, principal, RoleAdmin); err != nil {
			return err
		}
		if principal.MemberID == memberID {
			return ErrForbidden
		}
		updated := tx.Model(&model.TeamMember{}).Where("team_id = ? AND id = ?", teamID, memberID).Updates(updates)
		if updated.Error != nil {
			return updated.Error
		}
		if updated.RowsAffected != 1 {
			return ErrForbidden
		}
		if active != nil && !*active {
			return tx.Where("member_id = ?", memberID).Delete(&model.TeamSession{}).Error
		}
		return nil
	})
}
