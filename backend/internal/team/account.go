package team

import (
	"errors"
	"strings"
	"time"

	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"

	"golang.org/x/crypto/bcrypt"
	"gorm.io/gorm"
)

var (
	ErrAccountTaken  = errors.New("账号已存在")
	ErrAlreadyMember = errors.New("已是该团队成员")
)

// AccountTeam 是账号视角的团队身份：进入团队仍需换取成员会话，成员权限模型不变。
type AccountTeam struct {
	TeamID   string `json:"teamId"`
	TeamName string `json:"teamName"`
	MemberID string `json:"memberId"`
	Role     string `json:"role"`
	Active   bool   `json:"active"`
}

func validAccount(login, displayName, password string) bool {
	return validName(login) && validName(displayName) && len(password) >= 12 && len(password) <= 72
}

func (s *Service) Register(login, displayName, password string) (model.TeamUser, string, error) {
	login = strings.ToLower(strings.TrimSpace(login))
	displayName = strings.TrimSpace(displayName)
	if !validAccount(login, displayName, password) {
		return model.TeamUser{}, "", ErrInvalid
	}
	passwordHash, err := bcrypt.GenerateFromPassword([]byte(password), bcrypt.DefaultCost)
	if err != nil {
		return model.TeamUser{}, "", err
	}
	sessionValue, sessionHash, err := secret()
	if err != nil {
		return model.TeamUser{}, "", err
	}
	now := time.Now().UTC()
	user := model.TeamUser{ID: kernel.NewID(), Login: login, DisplayName: displayName, PasswordHash: string(passwordHash), Active: true}
	err = s.db.Transaction(func(tx *gorm.DB) error {
		closed, err := isRegistrationClosed(tx)
		if err != nil {
			return err
		}
		if closed {
			return ErrRegistrationClosed
		}
		var count int64
		if err := tx.Model(&model.TeamUser{}).Where("login = ?", login).Count(&count).Error; err != nil {
			return err
		}
		if count != 0 {
			return ErrAccountTaken
		}
		if err := tx.Create(&user).Error; err != nil {
			return err
		}
		if err := enrichTeamUserPermissions(tx, &user); err != nil {
			return err
		}
		return tx.Create(&model.TeamUserSession{SecretHash: sessionHash, UserID: user.ID, ExpiresAt: now.Add(30 * 24 * time.Hour)}).Error
	})
	if err != nil {
		return model.TeamUser{}, "", err
	}
	return user, sessionValue, nil
}

func (s *Service) AccountLogin(login, password string) (model.TeamUser, string, error) {
	login = strings.ToLower(strings.TrimSpace(login))
	if !validName(login) || len(password) > 72 {
		return model.TeamUser{}, "", ErrCredentials
	}
	value, hash, err := secret()
	if err != nil {
		return model.TeamUser{}, "", err
	}
	now := time.Now().UTC()
	var user model.TeamUser
	denied := false
	err = s.db.Transaction(func(tx *gorm.DB) error {
		err := tx.Where("login = ?", login).First(&user).Error
		if errors.Is(err, gorm.ErrRecordNotFound) {
			_ = bcrypt.CompareHashAndPassword([]byte(dummyPasswordHash), []byte(password))
			denied = true
			return nil
		}
		if err != nil {
			return err
		}
		match := bcrypt.CompareHashAndPassword([]byte(user.PasswordHash), []byte(password)) == nil
		if !user.Active || (user.LockedUntil != nil && user.LockedUntil.After(now)) {
			denied = true
			return nil
		}
		if !match {
			failures := user.LoginFailures + 1
			updates := map[string]any{"login_failures": failures}
			if failures >= 5 {
				updates["login_failures"] = 0
				updates["locked_until"] = now.Add(15 * time.Minute)
			}
			denied = true
			return tx.Model(&model.TeamUser{}).Where("id = ?", user.ID).Updates(updates).Error
		}
		if err := tx.Model(&model.TeamUser{}).Where("id = ?", user.ID).Updates(map[string]any{"login_failures": 0, "locked_until": nil}).Error; err != nil {
			return err
		}
		if err := enrichTeamUserPermissions(tx, &user); err != nil {
			return err
		}
		return tx.Create(&model.TeamUserSession{SecretHash: hash, UserID: user.ID, ExpiresAt: now.Add(30 * 24 * time.Hour)}).Error
	})
	if err != nil {
		return model.TeamUser{}, "", err
	}
	if denied {
		return model.TeamUser{}, "", ErrCredentials
	}
	user.LoginFailures = 0
	user.LockedUntil = nil
	return user, value, nil
}

func (s *Service) AccountLogout(token string) error {
	if len(token) != 43 {
		return ErrCredentials
	}
	return s.db.Where("secret_hash = ?", secretHash(token)).Delete(&model.TeamUserSession{}).Error
}

func (s *Service) AuthenticateAccount(token string) (model.TeamUser, error) {
	if len(token) != 43 {
		return model.TeamUser{}, ErrCredentials
	}
	var session model.TeamUserSession
	if err := s.db.Where("secret_hash = ? AND expires_at > ?", secretHash(token), time.Now().UTC()).First(&session).Error; err != nil {
		if errors.Is(err, gorm.ErrRecordNotFound) {
			return model.TeamUser{}, ErrCredentials
		}
		return model.TeamUser{}, err
	}
	var user model.TeamUser
	if err := s.db.Where("id = ? AND active = ?", session.UserID, true).First(&user).Error; err != nil {
		if errors.Is(err, gorm.ErrRecordNotFound) {
			return model.TeamUser{}, ErrCredentials
		}
		return model.TeamUser{}, err
	}
	if err := enrichTeamUserPermissions(s.db, &user); err != nil {
		return model.TeamUser{}, err
	}
	return user, nil
}

func (s *Service) AccountTeams(userID string) ([]AccountTeam, error) {
	if strings.TrimSpace(userID) == "" {
		return nil, ErrCredentials
	}
	items := make([]AccountTeam, 0)
	err := s.db.Model(&model.TeamMember{}).
		Select("dxtv_team_members.team_id AS team_id, dxtv_teams.name AS team_name, dxtv_team_members.id AS member_id, dxtv_team_members.role AS role, dxtv_team_members.active AS active").
		Joins("JOIN dxtv_teams ON dxtv_teams.id = dxtv_team_members.team_id").
		Where("dxtv_team_members.user_id = ?", userID).
		Order("dxtv_team_members.created_at, dxtv_team_members.id").
		Scan(&items).Error
	return items, err
}

func accountMember(tx *gorm.DB, userID, teamID string) (model.TeamMember, error) {
	var member model.TeamMember
	if err := tx.Where("team_id = ? AND user_id = ? AND active = ?", teamID, userID, true).First(&member).Error; err != nil {
		if errors.Is(err, gorm.ErrRecordNotFound) {
			return model.TeamMember{}, ErrForbidden
		}
		return model.TeamMember{}, err
	}
	return member, nil
}

func (s *Service) EnterTeam(userID, teamID string) (model.TeamMember, string, error) {
	value, hash, err := secret()
	if err != nil {
		return model.TeamMember{}, "", err
	}
	now := time.Now().UTC()
	var member model.TeamMember
	err = s.db.Transaction(func(tx *gorm.DB) error {
		var err error
		member, err = accountMember(tx, userID, teamID)
		if err != nil {
			return err
		}
		return tx.Create(&model.TeamSession{SecretHash: hash, MemberID: member.ID, ExpiresAt: now.Add(30 * 24 * time.Hour)}).Error
	})
	if err != nil {
		return model.TeamMember{}, "", err
	}
	return member, value, nil
}

// CreateTeamForAccount 让注册账号自建团队并成为管理员；团队仍挂在本机工作区下，
// 模型配置与积分发放沿用所有者通道，新团队积分为零，未获发放前不能生成。
func (s *Service) CreateTeamForAccount(userID, workspaceID, name string) (model.Team, model.TeamMember, string, error) {
	name = strings.TrimSpace(name)
	if strings.TrimSpace(userID) == "" || strings.TrimSpace(workspaceID) == "" || !validName(name) {
		return model.Team{}, model.TeamMember{}, "", ErrInvalid
	}
	value, hash, err := secret()
	if err != nil {
		return model.Team{}, model.TeamMember{}, "", err
	}
	now := time.Now().UTC()
	team := model.Team{ID: kernel.NewID(), WorkspaceID: workspaceID, Name: name}
	var member model.TeamMember
	err = s.db.Transaction(func(tx *gorm.DB) error {
		var user model.TeamUser
		if err := tx.Where("id = ? AND active = ?", userID, true).First(&user).Error; err != nil {
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return ErrCredentials
			}
			return err
		}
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
		if err := tx.Create(&model.TeamPointAccount{TeamID: team.ID, Balance: 0}).Error; err != nil {
			return err
		}
		member = model.TeamMember{ID: kernel.NewID(), TeamID: team.ID, UserID: user.ID, Login: user.Login, DisplayName: user.DisplayName, PasswordHash: user.PasswordHash, Role: RoleAdmin, Active: true}
		if err := tx.Create(&member).Error; err != nil {
			return err
		}
		return tx.Create(&model.TeamSession{SecretHash: hash, MemberID: member.ID, ExpiresAt: now.Add(30 * 24 * time.Hour)}).Error
	})
	if err != nil {
		return model.Team{}, model.TeamMember{}, "", err
	}
	return team, member, value, nil
}

// JoinAccount 用邀请码把已有账号加入团队；成员登录名沿用账号登录名，
// 团队内重名时拒绝，避免覆盖既有成员身份。
func (s *Service) JoinAccount(userID, invitation string) (model.TeamMember, string, error) {
	if strings.TrimSpace(userID) == "" || len(invitation) != 43 {
		return model.TeamMember{}, "", ErrInvalid
	}
	value, hash, err := secret()
	if err != nil {
		return model.TeamMember{}, "", err
	}
	now := time.Now().UTC()
	var member model.TeamMember
	err = s.db.Transaction(func(tx *gorm.DB) error {
		var user model.TeamUser
		if err := tx.Where("id = ? AND active = ?", userID, true).First(&user).Error; err != nil {
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return ErrCredentials
			}
			return err
		}
		var invite model.TeamInvitation
		if err := tx.Where("secret_hash = ? AND used_at IS NULL AND revoked_at IS NULL AND expires_at > ?", secretHash(invitation), now).First(&invite).Error; err != nil {
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return ErrInvitation
			}
			return err
		}
		var count int64
		if err := tx.Model(&model.TeamMember{}).Where("team_id = ? AND user_id = ?", invite.TeamID, user.ID).Count(&count).Error; err != nil {
			return err
		}
		if count != 0 {
			return ErrAlreadyMember
		}
		if err := tx.Model(&model.TeamMember{}).Where("team_id = ? AND login = ?", invite.TeamID, user.Login).Count(&count).Error; err != nil {
			return err
		}
		if count != 0 {
			return ErrLoginTaken
		}
		member = model.TeamMember{ID: kernel.NewID(), TeamID: invite.TeamID, UserID: user.ID, Login: user.Login, DisplayName: user.DisplayName, PasswordHash: user.PasswordHash, Role: invite.Role, Active: true}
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
		return tx.Create(&model.TeamSession{SecretHash: hash, MemberID: member.ID, ExpiresAt: now.Add(30 * 24 * time.Hour)}).Error
	})
	if err != nil {
		return model.TeamMember{}, "", err
	}
	return member, value, nil
}
