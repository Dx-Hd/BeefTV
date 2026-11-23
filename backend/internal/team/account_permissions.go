package team

import (
	"encoding/json"
	"errors"
	"os"
	"strings"
	"time"

	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"

	"golang.org/x/crypto/bcrypt"
	"gorm.io/gorm"
	"gorm.io/gorm/clause"
)

const systemPermissionsSettingKey = "team_system_permissions"

var (
	allSystemPermissionKeys = []string{"channels", "storage", "points", "agents"}
	ErrRegistrationClosed   = errors.New("当前已关闭自由注册，请联系管理员使用邀请码加入或开通账号")
)

type systemPermissionConfig struct {
	SuperAdminUserID   string              `json:"superAdminUserId"`
	RegistrationClosed bool                `json:"registrationClosed,omitempty"`
	Grants             map[string][]string `json:"grants"`
}

func normalizeSystemPermissions(values []string) ([]string, error) {
	allowed := make(map[string]bool, len(allSystemPermissionKeys))
	for _, key := range allSystemPermissionKeys {
		allowed[key] = true
	}
	seen := make(map[string]bool, len(values))
	for _, raw := range values {
		key := strings.ToLower(strings.TrimSpace(raw))
		if key == "" {
			continue
		}
		if !allowed[key] {
			return nil, ErrInvalid
		}
		seen[key] = true
	}
	result := make([]string, 0, len(seen))
	for _, key := range allSystemPermissionKeys {
		if seen[key] {
			result = append(result, key)
		}
	}
	return result, nil
}

func saveSystemPermissionConfig(tx *gorm.DB, cfg systemPermissionConfig, updatedBy string) error {
	if !tx.Migrator().HasTable(&model.SystemSetting{}) {
		return nil
	}
	raw, err := json.Marshal(cfg)
	if err != nil {
		return err
	}
	now := time.Now().UTC()
	setting := model.SystemSetting{
		Key:       systemPermissionsSettingKey,
		ValueJSON: string(raw),
		UpdatedBy: updatedBy,
		CreatedAt: now,
		UpdatedAt: now,
	}
	return tx.Clauses(clause.OnConflict{
		Columns:   []clause.Column{{Name: "key"}},
		DoUpdates: clause.AssignmentColumns([]string{"value_json", "updated_by", "updated_at"}),
	}).Create(&setting).Error
}

func loadOrInitSystemPermissionConfig(tx *gorm.DB) (systemPermissionConfig, error) {
	cfg := systemPermissionConfig{Grants: make(map[string][]string)}
	if tx.Migrator().HasTable(&model.SystemSetting{}) {
		var setting model.SystemSetting
		err := tx.Where("key = ?", systemPermissionsSettingKey).First(&setting).Error
		if err != nil && !errors.Is(err, gorm.ErrRecordNotFound) {
			return cfg, err
		}
		if err == nil && strings.TrimSpace(setting.ValueJSON) != "" {
			_ = json.Unmarshal([]byte(setting.ValueJSON), &cfg)
			if cfg.Grants == nil {
				cfg.Grants = make(map[string][]string)
			}
		}
	}
	needPersist := false
	if envLogin := strings.ToLower(strings.TrimSpace(os.Getenv("CANVAS_SUPER_ADMIN_LOGIN"))); envLogin != "" {
		var designated model.TeamUser
		err := tx.Where("login = ? AND active = ?", envLogin, true).First(&designated).Error
		if err != nil && !errors.Is(err, gorm.ErrRecordNotFound) {
			return cfg, err
		}
		if err == nil && designated.ID != "" && cfg.SuperAdminUserID != designated.ID {
			cfg.SuperAdminUserID = designated.ID
			needPersist = true
		}
	}
	if cfg.SuperAdminUserID != "" {
		var count int64
		if err := tx.Model(&model.TeamUser{}).Where("id = ? AND active = ?", cfg.SuperAdminUserID, true).Count(&count).Error; err != nil {
			return cfg, err
		}
		if count == 0 {
			cfg.SuperAdminUserID = ""
		}
	}
	if cfg.SuperAdminUserID == "" {
		var first model.TeamUser
		err := tx.Where("active = ?", true).Order("created_at ASC, id ASC").First(&first).Error
		if err != nil && !errors.Is(err, gorm.ErrRecordNotFound) {
			return cfg, err
		}
		if err == nil && first.ID != "" {
			cfg.SuperAdminUserID = first.ID
			needPersist = true
		}
	}
	if needPersist {
		if err := saveSystemPermissionConfig(tx, cfg, cfg.SuperAdminUserID); err != nil {
			return cfg, err
		}
	}
	return cfg, nil
}

func registrationDisabledByEnv() bool {
	if value := strings.TrimSpace(os.Getenv("CANVAS_REGISTRATION_ENABLED")); value != "" {
		if strings.EqualFold(value, "false") || value == "0" {
			return true
		}
	}
	legacy := strings.TrimSpace(os.Getenv("CANVAS_DISABLE_OPEN_REGISTER"))
	return strings.EqualFold(legacy, "true") || legacy == "1"
}

func isRegistrationClosed(tx *gorm.DB) (bool, error) {
	cfg, err := loadOrInitSystemPermissionConfig(tx)
	if err != nil {
		return false, err
	}
	if !registrationDisabledByEnv() && !cfg.RegistrationClosed {
		return false, nil
	}
	var activeCount int64
	if err := tx.Model(&model.TeamUser{}).Where("active = ?", true).Count(&activeCount).Error; err != nil {
		return false, err
	}
	return activeCount > 0, nil
}

func applySystemPermissionToUser(cfg systemPermissionConfig, user *model.TeamUser) {
	if user == nil {
		return
	}
	if user.ID != "" && user.ID == cfg.SuperAdminUserID {
		user.IsSuperAdmin = true
		user.Permissions = append([]string(nil), allSystemPermissionKeys...)
		return
	}
	user.IsSuperAdmin = false
	normalized, err := normalizeSystemPermissions(cfg.Grants[user.ID])
	if err != nil || len(normalized) == 0 {
		user.Permissions = []string{}
		return
	}
	user.Permissions = normalized
}

func enrichTeamUserPermissions(tx *gorm.DB, user *model.TeamUser) error {
	cfg, err := loadOrInitSystemPermissionConfig(tx)
	if err != nil {
		return err
	}
	applySystemPermissionToUser(cfg, user)
	return nil
}

func (s *Service) GetSystemPermissionState(actorUserID string) (string, bool, []model.TeamUser, error) {
	var superAdminID string
	var registrationClosed bool
	var users []model.TeamUser
	err := s.db.Transaction(func(tx *gorm.DB) error {
		cfg, err := loadOrInitSystemPermissionConfig(tx)
		if err != nil {
			return err
		}
		if actorUserID != "" && actorUserID != cfg.SuperAdminUserID {
			return ErrForbidden
		}
		superAdminID = cfg.SuperAdminUserID
		registrationClosed = cfg.RegistrationClosed || registrationDisabledByEnv()
		if err := tx.Order("created_at ASC, id ASC").Find(&users).Error; err != nil {
			return err
		}
		for i := range users {
			applySystemPermissionToUser(cfg, &users[i])
		}
		return nil
	})
	if err != nil {
		return "", false, nil, err
	}
	return superAdminID, registrationClosed, users, nil
}

func (s *Service) SetRegistrationClosed(actorUserID string, closed bool) (bool, error) {
	err := s.db.Transaction(func(tx *gorm.DB) error {
		cfg, err := loadOrInitSystemPermissionConfig(tx)
		if err != nil {
			return err
		}
		if actorUserID != "" && actorUserID != cfg.SuperAdminUserID {
			return ErrForbidden
		}
		cfg.RegistrationClosed = closed
		updatedBy := actorUserID
		if updatedBy == "" {
			updatedBy = cfg.SuperAdminUserID
		}
		return saveSystemPermissionConfig(tx, cfg, updatedBy)
	})
	if err != nil {
		return false, err
	}
	return closed || registrationDisabledByEnv(), nil
}

func (s *Service) UpdateSystemPermissionUser(actorUserID, targetUserID string, permissions []string) (model.TeamUser, error) {
	targetUserID = strings.TrimSpace(targetUserID)
	if targetUserID == "" {
		return model.TeamUser{}, ErrInvalid
	}
	normalized, err := normalizeSystemPermissions(permissions)
	if err != nil {
		return model.TeamUser{}, err
	}
	var target model.TeamUser
	err = s.db.Transaction(func(tx *gorm.DB) error {
		cfg, err := loadOrInitSystemPermissionConfig(tx)
		if err != nil {
			return err
		}
		if actorUserID != "" && actorUserID != cfg.SuperAdminUserID {
			return ErrForbidden
		}
		if err := tx.Where("id = ?", targetUserID).First(&target).Error; err != nil {
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return ErrInvalid
			}
			return err
		}
		if target.ID != cfg.SuperAdminUserID {
			if len(normalized) == 0 {
				delete(cfg.Grants, target.ID)
			} else {
				cfg.Grants[target.ID] = normalized
			}
			updatedBy := actorUserID
			if updatedBy == "" {
				updatedBy = cfg.SuperAdminUserID
			}
			if err := saveSystemPermissionConfig(tx, cfg, updatedBy); err != nil {
				return err
			}
		}
		applySystemPermissionToUser(cfg, &target)
		return nil
	})
	if err != nil {
		return model.TeamUser{}, err
	}
	return target, nil
}

func (s *Service) ChangeAccountPassword(userID, oldPassword, newPassword string) error {
	userID = strings.TrimSpace(userID)
	if userID == "" || len(newPassword) < 12 || len(newPassword) > 72 || len(oldPassword) > 72 {
		return ErrInvalid
	}
	passwordHash, err := bcrypt.GenerateFromPassword([]byte(newPassword), bcrypt.DefaultCost)
	if err != nil {
		return err
	}
	return s.db.Transaction(func(tx *gorm.DB) error {
		var user model.TeamUser
		if err := tx.Where("id = ? AND active = ?", userID, true).First(&user).Error; err != nil {
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return ErrCredentials
			}
			return err
		}
		if bcrypt.CompareHashAndPassword([]byte(user.PasswordHash), []byte(oldPassword)) != nil {
			return ErrCredentials
		}
		if err := tx.Model(&model.TeamUser{}).Where("id = ?", user.ID).Updates(map[string]any{
			"password_hash":  string(passwordHash),
			"login_failures": 0,
			"locked_until":   nil,
		}).Error; err != nil {
			return err
		}
		return tx.Model(&model.TeamMember{}).Where("user_id = ?", user.ID).Update("password_hash", string(passwordHash)).Error
	})
}

func (s *Service) AdminManageAccountUser(actorUserID, targetUserID string, active *bool, newPassword string, transferSuperAdmin bool) (model.TeamUser, error) {
	targetUserID = strings.TrimSpace(targetUserID)
	if targetUserID == "" {
		return model.TeamUser{}, ErrInvalid
	}
	trimmedPassword := strings.TrimSpace(newPassword)
	var passwordHash string
	if trimmedPassword != "" {
		if len(newPassword) < 12 || len(newPassword) > 72 {
			return model.TeamUser{}, ErrInvalid
		}
		encoded, err := bcrypt.GenerateFromPassword([]byte(newPassword), bcrypt.DefaultCost)
		if err != nil {
			return model.TeamUser{}, err
		}
		passwordHash = string(encoded)
	}
	var target model.TeamUser
	err := s.db.Transaction(func(tx *gorm.DB) error {
		cfg, err := loadOrInitSystemPermissionConfig(tx)
		if err != nil {
			return err
		}
		if actorUserID != "" && actorUserID != cfg.SuperAdminUserID {
			return ErrForbidden
		}
		if err := tx.Where("id = ?", targetUserID).First(&target).Error; err != nil {
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return ErrInvalid
			}
			return err
		}
		if active != nil {
			if target.ID == cfg.SuperAdminUserID && !*active {
				return ErrInvalid
			}
			if err := tx.Model(&model.TeamUser{}).Where("id = ?", target.ID).Update("active", *active).Error; err != nil {
				return err
			}
			target.Active = *active
			if !*active {
				if err := tx.Where("user_id = ?", target.ID).Delete(&model.TeamUserSession{}).Error; err != nil {
					return err
				}
			}
		}
		if passwordHash != "" {
			if err := tx.Model(&model.TeamUser{}).Where("id = ?", target.ID).Updates(map[string]any{
				"password_hash":  passwordHash,
				"login_failures": 0,
				"locked_until":   nil,
			}).Error; err != nil {
				return err
			}
			if err := tx.Model(&model.TeamMember{}).Where("user_id = ?", target.ID).Update("password_hash", passwordHash).Error; err != nil {
				return err
			}
			if err := tx.Where("user_id = ?", target.ID).Delete(&model.TeamUserSession{}).Error; err != nil {
				return err
			}
			target.PasswordHash = passwordHash
			target.LoginFailures = 0
			target.LockedUntil = nil
		}
		if transferSuperAdmin {
			if !target.Active {
				return ErrInvalid
			}
			cfg.SuperAdminUserID = target.ID
			updatedBy := actorUserID
			if updatedBy == "" {
				updatedBy = cfg.SuperAdminUserID
			}
			if err := saveSystemPermissionConfig(tx, cfg, updatedBy); err != nil {
				return err
			}
		}
		applySystemPermissionToUser(cfg, &target)
		return nil
	})
	if err != nil {
		return model.TeamUser{}, err
	}
	return target, nil
}

func (s *Service) CheckAccountSystemPermission(token, permission string) (model.TeamUser, bool) {
	user, err := s.AuthenticateAccount(token)
	if err != nil || !AccountHasSystemPermission(user, permission) {
		return model.TeamUser{}, false
	}
	return user, true
}

// AccountHasSystemPermission checks an authenticated account's global grants.
func AccountHasSystemPermission(user model.TeamUser, permission string) bool {
	if user.IsSuperAdmin {
		return true
	}
	for _, granted := range user.Permissions {
		if granted == permission {
			return true
		}
	}
	return false
}

// AdminCreateAccountUser allows the super-admin to provision a brand-new TeamUser account
// even when self-registration is closed.
func (s *Service) AdminCreateAccountUser(actorUserID, login, displayName, password string) (model.TeamUser, error) {
	login = strings.ToLower(strings.TrimSpace(login))
	displayName = strings.TrimSpace(displayName)
	if !validAccount(login, displayName, password) {
		return model.TeamUser{}, ErrInvalid
	}
	passwordHash, err := bcrypt.GenerateFromPassword([]byte(password), bcrypt.DefaultCost)
	if err != nil {
		return model.TeamUser{}, err
	}
	user := model.TeamUser{
		ID:           kernel.NewID(),
		Login:        login,
		DisplayName:  displayName,
		PasswordHash: string(passwordHash),
		Active:       true,
	}
	err = s.db.Transaction(func(tx *gorm.DB) error {
		cfg, err := loadOrInitSystemPermissionConfig(tx)
		if err != nil {
			return err
		}
		if actorUserID != "" && actorUserID != cfg.SuperAdminUserID {
			return ErrForbidden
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
		applySystemPermissionToUser(cfg, &user)
		return nil
	})
	if err != nil {
		return model.TeamUser{}, err
	}
	return user, nil
}
