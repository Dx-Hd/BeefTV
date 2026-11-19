package team

import (
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"strings"

	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/skills"

	"gorm.io/gorm"
	"gorm.io/gorm/clause"
)

type teamSkillGrantRow = model.TeamSkillGrant

func checkTeamStoryboardSkillRequirements(service *skills.Service, scope string, pin skills.Pin) error {
	requirements, err := service.AgentRequirements(scope, pin)
	if err != nil {
		return err
	}
	for _, requirement := range requirements {
		if requirement != "beeftv.canvas" {
			return kernel.BadAuthRequest("团队分镜不支持该技能所需能力：" + requirement)
		}
	}
	return nil
}

type TeamSkillItem struct {
	SkillID     string `json:"skillId"`
	Name        string `json:"name"`
	Description string `json:"description"`
	VersionID   string `json:"versionId"`
	Version     string `json:"version"`
	ContentHash string `json:"contentHash"`
	Revision    int64  `json:"revision,omitempty"`
	Active      bool   `json:"active"`
}

type TeamSkillMutation struct {
	MemberID         string `json:"memberId"`
	SkillID          string `json:"skillId"`
	VersionID        string `json:"versionId"`
	ContentHash      string `json:"contentHash"`
	ExpectedRevision int64  `json:"expectedRevision"`
}

func teamSkillScope(teamID string) string {
	digest := sha256.Sum256([]byte("beeftv-team-skill\x00" + teamID))
	return "ts:" + hex.EncodeToString(digest[:16])
}

func teamSkillMember(tx *gorm.DB, token string, admin bool) (model.TeamMember, error) {
	member, err := authenticate(tx, token)
	if err != nil {
		return member, err
	}
	roles := []string{RoleAdmin, RoleEditor, RoleViewer}
	if admin {
		roles = []string{RoleAdmin}
	}
	if _, err := authorize(tx, member.TeamID, Principal{MemberID: member.ID}, roles...); err != nil {
		return member, err
	}
	return member, nil
}

func teamSkillService(tx *gorm.DB, g *Generation) (*skills.Service, error) {
	if g == nil || g.skillBinder == nil {
		return nil, ErrGenerationMode
	}
	provider, ok := g.skillBinder.BindDomain(tx).(interface {
		TeamStoryboardSkillService() (*skills.Service, error)
	})
	if !ok {
		return nil, ErrGenerationMode
	}
	return provider.TeamStoryboardSkillService()
}

func eligibleTeamSkill(tx *gorm.DB, teamID, skillID string) (model.Skill, error) {
	var skill model.Skill
	if skillID == "" || strings.TrimSpace(skillID) != skillID || len(skillID) > 80 {
		return skill, ErrInvalid
	}
	if err := tx.Where("id = ? AND status = ?", skillID, 1).First(&skill).Error; err != nil {
		return skill, err
	}
	if skill.IsPrivate && skill.OwnerID != teamID {
		return skill, ErrForbidden
	}
	return skill, nil
}

func teamSkillItem(skill model.Skill, version model.SkillVersion, grant *teamSkillGrantRow) TeamSkillItem {
	item := TeamSkillItem{SkillID: skill.ID, Name: skill.Name, Description: skill.Description, VersionID: version.ID, Version: version.VersionLabel, ContentHash: version.ContentHash}
	if grant != nil {
		item.Active, item.Revision = grant.Active, grant.Revision
	}
	return item
}

func (g *Generation) TeamSkillCandidates(token string) ([]TeamSkillItem, error) {
	result := []TeamSkillItem{}
	err := g.db.Transaction(func(tx *gorm.DB) error {
		member, err := teamSkillMember(tx, token, true)
		if err != nil {
			return err
		}
		var list []model.Skill
		if err := tx.Select("id", "name", "description", "current_version_id").Where("status = ? AND (is_private = ? OR owner_id = ?)", 1, false, member.TeamID).Order("name, id").Limit(500).Find(&list).Error; err != nil {
			return err
		}
		for _, skill := range list {
			var version model.SkillVersion
			if err := tx.Where("id = ? AND skill_id = ?", skill.CurrentVersionID, skill.ID).First(&version).Error; err != nil {
				if errors.Is(err, gorm.ErrRecordNotFound) {
					continue
				}
				return err
			}
			if skills.ValidatePin(skills.Pin{SkillID: skill.ID, VersionID: version.ID, ContentHash: version.ContentHash}) != nil {
				continue
			}
			result = append(result, teamSkillItem(skill, version, nil))
		}
		return nil
	})
	return result, err
}

func (g *Generation) TeamSkillCatalog(token string) ([]TeamSkillItem, error) {
	result := []TeamSkillItem{}
	err := g.db.Transaction(func(tx *gorm.DB) error {
		member, err := teamSkillMember(tx, token, false)
		if err != nil {
			return err
		}
		var grants []teamSkillGrantRow
		if err := tx.Where("team_id = ? AND member_id = ? AND active = ?", member.TeamID, member.ID, true).Order("skill_id").Limit(500).Find(&grants).Error; err != nil {
			return err
		}
		for _, grant := range grants {
			skill, version, err := loadTeamSkillGrant(tx, member, grant, false)
			if err != nil {
				if errors.Is(err, gorm.ErrRecordNotFound) || errors.Is(err, ErrForbidden) || errors.Is(err, ErrGenerationChanged) {
					continue
				}
				return err
			}
			result = append(result, teamSkillItem(skill, version, &grant))
		}
		return nil
	})
	return result, err
}

func (g *Generation) TeamMemberSkillGrants(token, memberID string) ([]TeamSkillItem, error) {
	result := []TeamSkillItem{}
	err := g.db.Transaction(func(tx *gorm.DB) error {
		admin, err := teamSkillMember(tx, token, true)
		if err != nil {
			return err
		}
		var member model.TeamMember
		if err := tx.Where("id = ? AND team_id = ?", memberID, admin.TeamID).First(&member).Error; err != nil {
			return err
		}
		var grants []teamSkillGrantRow
		if err := tx.Where("team_id = ? AND member_id = ?", admin.TeamID, member.ID).Order("skill_id").Limit(500).Find(&grants).Error; err != nil {
			return err
		}
		for _, grant := range grants {
			item := TeamSkillItem{SkillID: grant.SkillID, VersionID: grant.VersionID, ContentHash: grant.ContentHash, Revision: grant.Revision, Active: grant.Active}
			skill, err := eligibleTeamSkill(tx, admin.TeamID, grant.SkillID)
			if err != nil && !errors.Is(err, gorm.ErrRecordNotFound) && !errors.Is(err, ErrForbidden) {
				return err
			}
			if err == nil {
				var version model.SkillVersion
				err = tx.Where("id = ? AND skill_id = ?", grant.VersionID, grant.SkillID).First(&version).Error
				if err != nil && !errors.Is(err, gorm.ErrRecordNotFound) {
					return err
				}
				if err == nil {
					item = teamSkillItem(skill, version, &grant)
				}
			}
			result = append(result, item)
		}
		return nil
	})
	return result, err
}

func loadTeamSkillGrant(tx *gorm.DB, member model.TeamMember, grant teamSkillGrantRow, lock bool) (model.Skill, model.SkillVersion, error) {
	var empty model.SkillVersion
	if !member.Active || grant.TeamID != member.TeamID || grant.MemberID != member.ID || !grant.Active || grant.Revision < 1 || grant.Revision > 9007199254740991 {
		return model.Skill{}, empty, ErrForbidden
	}
	if lock {
		result := tx.Model(&teamSkillGrantRow{}).Where("id = ? AND team_id = ? AND member_id = ? AND revision = ? AND active = ?", grant.ID, member.TeamID, member.ID, grant.Revision, true).UpdateColumn("revision", gorm.Expr("revision"))
		if result.Error != nil {
			return model.Skill{}, empty, result.Error
		}
		if result.RowsAffected != 1 {
			return model.Skill{}, empty, ErrGenerationChanged
		}
	}
	skill, err := eligibleTeamSkill(tx, member.TeamID, grant.SkillID)
	if err != nil {
		return skill, empty, err
	}
	var version model.SkillVersion
	if err := tx.Where("id = ? AND skill_id = ?", grant.VersionID, grant.SkillID).First(&version).Error; err != nil {
		return skill, empty, err
	}
	if version.EntryPath != "SKILL.md" || version.ContentHash != grant.ContentHash || skills.ValidatePin(skills.Pin{SkillID: skill.ID, VersionID: version.ID, ContentHash: version.ContentHash}) != nil {
		return skill, empty, ErrGenerationChanged
	}
	return skill, version, nil
}

func (g *Generation) GrantTeamSkill(token string, request TeamSkillMutation) (TeamSkillItem, error) {
	var result TeamSkillItem
	if request.ExpectedRevision < 0 || request.ExpectedRevision >= 9007199254740991 || strings.TrimSpace(request.MemberID) != request.MemberID || request.MemberID == "" || len(request.MemberID) > 36 || skills.ValidatePin(skills.Pin{SkillID: request.SkillID, VersionID: request.VersionID, ContentHash: request.ContentHash}) != nil {
		return result, ErrInvalid
	}
	err := g.db.Transaction(func(tx *gorm.DB) error {
		admin, err := teamSkillMember(tx, token, true)
		if err != nil {
			return err
		}
		locked := tx.Model(&model.Team{}).Where("id = ?", admin.TeamID).UpdateColumn("id", gorm.Expr("id"))
		if locked.Error != nil {
			return locked.Error
		}
		if locked.RowsAffected != 1 {
			return ErrForbidden
		}
		var member model.TeamMember
		if err := tx.Where("id = ? AND team_id = ? AND active = ?", request.MemberID, admin.TeamID, true).First(&member).Error; err != nil {
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return ErrForbidden
			}
			return err
		}
		skill, err := eligibleTeamSkill(tx, admin.TeamID, request.SkillID)
		if err != nil {
			return err
		}
		var version model.SkillVersion
		if err := tx.Where("id = ? AND skill_id = ?", request.VersionID, skill.ID).First(&version).Error; err != nil {
			return err
		}
		pin := skills.Pin{SkillID: skill.ID, VersionID: version.ID, ContentHash: version.ContentHash}
		if skill.CurrentVersionID != version.ID || request.ContentHash != version.ContentHash || skills.ValidatePin(pin) != nil || version.EntryPath != "SKILL.md" {
			return ErrGenerationChanged
		}
		scope := teamSkillScope(admin.TeamID)
		state := model.UserSkillState{ID: kernel.NewID(), UserID: scope, SkillID: skill.ID, Added: true, InstalledVersionID: version.ID, AutoUpdate: false}
		if err := tx.Clauses(clause.OnConflict{Columns: []clause.Column{{Name: "user_id"}, {Name: "skill_id"}}, DoUpdates: clause.AssignmentColumns([]string{"added", "installed_version_id", "auto_update", "updated_at"})}).Create(&state).Error; err != nil {
			return err
		}
		service, err := teamSkillService(tx, g)
		if err != nil {
			return err
		}
		if _, err := service.AgentVersion(scope, pin); err != nil {
			return err
		}
		if err := checkTeamStoryboardSkillRequirements(service, scope, pin); err != nil {
			return err
		}
		var grant teamSkillGrantRow
		err = tx.Where("team_id = ? AND member_id = ? AND skill_id = ?", admin.TeamID, member.ID, skill.ID).First(&grant).Error
		if errors.Is(err, gorm.ErrRecordNotFound) {
			if request.ExpectedRevision != 0 {
				return kernel.NewAppError(409, "技能授权已变化，请重新读取")
			}
			grant = teamSkillGrantRow{ID: kernel.NewID(), TeamID: admin.TeamID, MemberID: member.ID, SkillID: skill.ID, VersionID: version.ID, ContentHash: version.ContentHash, Revision: 1, Active: true, UpdatedBy: admin.ID}
			if err := tx.Create(&grant).Error; err != nil {
				return err
			}
		} else if err != nil {
			return err
		} else {
			if grant.Revision != request.ExpectedRevision {
				return kernel.NewAppError(409, "技能授权已变化，请重新读取")
			}
			updated := tx.Model(&teamSkillGrantRow{}).Where("id = ? AND revision = ?", grant.ID, request.ExpectedRevision).Updates(map[string]any{"version_id": version.ID, "content_hash": version.ContentHash, "revision": grant.Revision + 1, "active": true, "updated_by": admin.ID})
			if updated.Error != nil {
				return updated.Error
			}
			if updated.RowsAffected != 1 {
				return kernel.NewAppError(409, "技能授权已变化，请重新读取")
			}
			grant.VersionID, grant.ContentHash, grant.Revision, grant.Active = version.ID, version.ContentHash, grant.Revision+1, true
		}
		result = teamSkillItem(skill, version, &grant)
		return nil
	})
	return result, err
}

func (g *Generation) RevokeTeamSkill(token, memberID, skillID string, expectedRevision int64) error {
	if memberID == "" || len(memberID) > 36 || strings.TrimSpace(memberID) != memberID || skillID == "" || len(skillID) > 80 || strings.TrimSpace(skillID) != skillID || expectedRevision < 1 || expectedRevision >= 9007199254740991 {
		return ErrInvalid
	}
	return g.db.Transaction(func(tx *gorm.DB) error {
		admin, err := teamSkillMember(tx, token, true)
		if err != nil {
			return err
		}
		locked := tx.Model(&model.Team{}).Where("id = ?", admin.TeamID).UpdateColumn("id", gorm.Expr("id"))
		if locked.Error != nil {
			return locked.Error
		}
		if locked.RowsAffected != 1 {
			return ErrForbidden
		}
		updated := tx.Model(&teamSkillGrantRow{}).Where("team_id = ? AND member_id = ? AND skill_id = ? AND revision = ? AND active = ?", admin.TeamID, memberID, skillID, expectedRevision, true).Updates(map[string]any{"active": false, "revision": expectedRevision + 1, "updated_by": admin.ID})
		if updated.Error != nil {
			return updated.Error
		}
		if updated.RowsAffected != 1 {
			return kernel.NewAppError(409, "技能授权已变化，请重新读取")
		}
		var count int64
		if err := tx.Model(&teamSkillGrantRow{}).Where("team_id = ? AND skill_id = ? AND active = ?", admin.TeamID, skillID, true).Count(&count).Error; err != nil {
			return err
		}
		if count == 0 {
			if err := tx.Model(&model.UserSkillState{}).Where("user_id = ? AND skill_id = ?", teamSkillScope(admin.TeamID), skillID).Update("added", false).Error; err != nil {
				return err
			}
		}
		return nil
	})
}
