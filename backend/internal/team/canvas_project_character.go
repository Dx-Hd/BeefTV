package team

import (
	"errors"
	"strings"

	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/project"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type CanvasCharacterEdit struct {
	CanvasID   string         `json:"canvasId"`
	VersionID  string         `json:"versionId"`
	Name       string         `json:"name"`
	Definition map[string]any `json:"definition"`
}

type CanvasCharacterRepresentations struct {
	CanvasID        string                                 `json:"canvasId"`
	VersionID       string                                 `json:"versionId"`
	Representations []project.CharacterRepresentationInput `json:"representations"`
}

type CanvasCharacterVoice struct {
	CanvasID         string `json:"canvasId"`
	VersionID        string `json:"versionId"`
	VoiceProfileID   string `json:"voiceProfileId"`
	SampleResourceID string `json:"sampleResourceId"`
	VoiceName        string `json:"voiceName"`
	Instructions     string `json:"instructions"`
}

func (s *CanvasWorkspace) CanvasProjectCharacters(token, canvasID, projectID string) ([]project.CharacterDetail, error) {
	items := []project.CharacterDetail{}
	err := s.scopedDB(token, false, func(tx *gorm.DB, member model.TeamMember) error {
		if _, err := canvasLinkedProject(tx, member, canvasID, projectID); err != nil {
			return err
		}
		service := project.New(repository.New(tx), project.Dependencies{})
		assets, err := service.ProjectAssets(member.TeamID, projectID)
		if err != nil {
			return err
		}
		for _, asset := range assets {
			if asset.Category != model.AssetCategoryCharacter || asset.Status == model.AssetVersionStatusArchived {
				continue
			}
			detail, err := service.ProjectCharacter(member.TeamID, projectID, asset.ID)
			if err != nil {
				return err
			}
			clean, err := cleanTeamCharacter(tx, member.TeamID, detail)
			if err != nil {
				return err
			}
			items = append(items, clean)
		}
		return nil
	})
	return items, err
}

func (s *CanvasWorkspace) CanvasProjectCharacter(token, canvasID, projectID, assetID, versionID string) (project.CharacterDetail, error) {
	var result project.CharacterDetail
	err := s.scopedDB(token, false, func(tx *gorm.DB, member model.TeamMember) error {
		if _, err := canvasLinkedProject(tx, member, canvasID, projectID); err != nil {
			return err
		}
		service := project.New(repository.New(tx), project.Dependencies{})
		var detail project.CharacterDetail
		var err error
		if versionID == "" {
			detail, err = service.ProjectCharacter(member.TeamID, projectID, assetID)
		} else {
			detail, err = service.ProjectCharacterVersion(member.TeamID, projectID, assetID, versionID)
		}
		if err != nil {
			return err
		}
		if detail.Asset.Status == model.AssetVersionStatusArchived {
			return gorm.ErrRecordNotFound
		}
		result, err = cleanTeamCharacter(tx, member.TeamID, detail)
		return err
	})
	return result, err
}

func (s *CanvasWorkspace) CreateCanvasProjectCharacter(token, projectID string, req CanvasCharacterEdit) (project.CharacterDetail, error) {
	definition, err := teamCharacterDefinition(req.Definition, true)
	if err != nil || !safeTeamCharacterText(req.Name) {
		return project.CharacterDetail{}, ErrInvalid
	}
	return s.writeCanvasProjectCharacter(token, req.CanvasID, projectID, "", "", func(service *project.Service, member model.TeamMember) (project.CharacterDetail, error) {
		return service.CreateProjectCharacter(member.TeamID, projectID, project.CreateProjectCharacterRequest{Name: req.Name, Definition: definition})
	})
}

func (s *CanvasWorkspace) UpdateCanvasProjectCharacter(token, projectID, assetID string, req CanvasCharacterEdit) (project.CharacterDetail, error) {
	definition, err := teamCharacterDefinition(req.Definition, true)
	if err != nil || !safeTeamCharacterText(req.Name) {
		return project.CharacterDetail{}, ErrInvalid
	}
	return s.writeCanvasProjectCharacter(token, req.CanvasID, projectID, assetID, req.VersionID, func(service *project.Service, member model.TeamMember) (project.CharacterDetail, error) {
		return service.UpdateProjectCharacter(member.TeamID, projectID, assetID, project.UpdateProjectCharacterRequest{Name: req.Name, Definition: definition})
	})
}

func (s *CanvasWorkspace) ReplaceCanvasCharacterRepresentations(token, projectID, assetID string, req CanvasCharacterRepresentations) (project.CharacterDetail, error) {
	items := make([]project.CharacterRepresentationInput, len(req.Representations))
	for i, item := range req.Representations {
		items[i] = project.CharacterRepresentationInput{Role: item.Role, ResourceID: item.ResourceID}
	}
	return s.writeCanvasProjectCharacter(token, req.CanvasID, projectID, assetID, req.VersionID, func(service *project.Service, member model.TeamMember) (project.CharacterDetail, error) {
		return service.ReplaceProjectCharacterRepresentations(member.TeamID, projectID, assetID, project.ReplaceCharacterRepresentationsRequest{Representations: items})
	})
}

func (s *CanvasWorkspace) BindCanvasCharacterVoice(token, projectID, assetID string, req CanvasCharacterVoice) (project.CharacterDetail, error) {
	if (strings.TrimSpace(req.VoiceProfileID) == "") == (strings.TrimSpace(req.SampleResourceID) == "") || !safeTeamCharacterText(req.VoiceName) || !safeTeamCharacterText(req.Instructions) {
		return project.CharacterDetail{}, ErrInvalid
	}
	if strings.TrimSpace(req.Instructions) != "" {
		return project.CharacterDetail{}, kernel.BadAuthRequest("团队角色声音暂不支持额外指令")
	}
	var result project.CharacterDetail
	err := s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		service, err := lockedCanvasCharacter(tx, member, req.CanvasID, projectID, assetID, req.VersionID)
		if err != nil {
			return err
		}
		profileID := strings.TrimSpace(req.VoiceProfileID)
		if strings.HasPrefix(profileID, "builtin:") {
			key := strings.TrimPrefix(profileID, "builtin:")
			known := false
			for _, profile := range project.BuiltinVoiceProfiles() {
				if profile.ID == profileID {
					known = true
					break
				}
			}
			if !known {
				return ErrInvalid
			}
			profiles, err := service.ListVoiceProfiles(member.TeamID)
			if err != nil {
				return err
			}
			profileID = ""
			for _, profile := range profiles {
				if profile.Provider == "openai_compatible" && profile.VoiceKey == key {
					profileID = profile.ID
					break
				}
			}
			if profileID == "" {
				return ErrInvalid
			}
		} else if profileID != "" {
			profile, err := repository.New(tx).VoiceProfileForUser(member.TeamID, profileID)
			if err != nil {
				return err
			}
			if _, ok, err := cleanTeamVoice(tx, member.TeamID, project.VoiceProfileForOutput(*profile)); err != nil {
				return err
			} else if !ok {
				return ErrInvalid
			}
		}
		detail, err := service.BindProjectCharacterVoice(member.TeamID, projectID, assetID, project.BindCharacterVoiceRequest{VoiceProfileID: profileID, SampleResourceID: req.SampleResourceID, VoiceName: req.VoiceName, Instructions: req.Instructions})
		if err != nil {
			return err
		}
		result, err = cleanTeamCharacter(tx, member.TeamID, detail)
		return err
	})
	return result, err
}

func (s *CanvasWorkspace) UnbindCanvasCharacterVoice(token, canvasID, projectID, assetID, versionID string) (project.CharacterDetail, error) {
	return s.writeCanvasProjectCharacter(token, canvasID, projectID, assetID, versionID, func(service *project.Service, member model.TeamMember) (project.CharacterDetail, error) {
		return service.UnbindProjectCharacterVoice(member.TeamID, projectID, assetID)
	})
}

func (s *CanvasWorkspace) writeCanvasProjectCharacter(token, canvasID, projectID, assetID, versionID string, apply func(*project.Service, model.TeamMember) (project.CharacterDetail, error)) (project.CharacterDetail, error) {
	var result project.CharacterDetail
	err := s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		service, err := lockedCanvasCharacter(tx, member, canvasID, projectID, assetID, versionID)
		if err != nil {
			return err
		}
		detail, err := apply(service, member)
		if err != nil {
			return err
		}
		result, err = cleanTeamCharacter(tx, member.TeamID, detail)
		return err
	})
	return result, err
}

func lockedCanvasCharacter(tx *gorm.DB, member model.TeamMember, canvasID, projectID, assetID, versionID string) (*project.Service, error) {
	if _, err := canvasLinkedProject(tx, member, canvasID, projectID); err != nil {
		return nil, err
	}
	service := project.New(repository.New(tx), project.Dependencies{})
	if assetID == "" {
		return service, nil
	}
	if strings.TrimSpace(versionID) == "" || versionID != strings.TrimSpace(versionID) {
		return nil, ErrInvalid
	}
	lock := tx.Model(&model.Asset{}).Where("id = ? AND user_id = ?", assetID, member.TeamID).UpdateColumn("id", gorm.Expr("id"))
	if lock.Error != nil {
		return nil, lock.Error
	}
	if lock.RowsAffected != 1 {
		return nil, gorm.ErrRecordNotFound
	}
	current, err := service.ProjectCharacter(member.TeamID, projectID, assetID)
	if err != nil {
		return nil, err
	}
	if current.Asset.Status == model.AssetVersionStatusArchived || current.Character.VersionID != versionID {
		return nil, kernel.NewAppError(kernel.CodeConflict, "角色版本已变化，请刷新后重试")
	}
	return service, nil
}

func safeTeamCharacterText(value string) bool {
	lower := strings.ToLower(value)
	for _, marker := range []string{"/api/resources/", "file://", "http://", "https://", "data:image/", "data:audio/", "data:video/", "authorization:", "authorization=", "bearer ", "cookie:", "cookie=", "token=", "api_key=", "api_key:", "api-key:", "api-key=", "apikey=", "apikey:", "secretkey=", "secretkey:", "secret_key=", "secret_key:", "password=", "password:"} {
		if strings.Contains(lower, marker) {
			return false
		}
	}
	return true
}

func teamCharacterDefinition(input map[string]any, strict bool) (map[string]any, error) {
	result := map[string]any{}
	for _, key := range []string{"role", "appearance", "physique", "clothing", "personality", "props", "consistencyPrompt", "multiViewPrompt", "voiceLanguage", "voiceAge", "voiceTimbre"} {
		value, exists := input[key]
		if !exists || value == nil {
			continue
		}
		text, ok := value.(string)
		if !ok || !safeTeamCharacterText(text) {
			if strict {
				return nil, ErrInvalid
			}
			continue
		}
		result[key] = text
	}
	if value, exists := input["aliases"]; exists && value != nil {
		values, ok := value.([]any)
		if stringsOnly, stringSlice := value.([]string); stringSlice {
			values = make([]any, len(stringsOnly))
			for index, item := range stringsOnly {
				values[index] = item
			}
			ok = true
		}
		if !ok {
			if strict {
				return nil, ErrInvalid
			}
			return result, nil
		}
		aliases := []string{}
		for _, value := range values {
			text, ok := value.(string)
			if !ok || !safeTeamCharacterText(text) {
				if strict {
					return nil, ErrInvalid
				}
				continue
			}
			aliases = append(aliases, text)
		}
		result["aliases"] = aliases
	}
	return result, nil
}

func cleanTeamVoice(tx *gorm.DB, teamID string, profile project.VoiceProfileSummary) (project.VoiceProfileSummary, bool, error) {
	if profile.Status != "active" || strings.TrimSpace(profile.ID) == "" || strings.TrimSpace(profile.VoiceKey) == "" || !safeTeamCharacterText(profile.ID) || !safeTeamCharacterText(profile.Name) || !safeTeamCharacterText(profile.VoiceKey) || !safeTeamCharacterText(profile.Provider) || !safeTeamCharacterText(profile.Language) || !safeTeamCharacterText(profile.Timbre) {
		return profile, false, nil
	}
	if profile.SampleResourceID != "" {
		resource, err := repository.New(tx).ResourceForUser(teamID, profile.SampleResourceID)
		if err != nil && !errors.Is(err, gorm.ErrRecordNotFound) {
			return profile, false, err
		}
		if err != nil || resource.Kind != "audio" || resource.Status != model.ResourceStatusReady || !project.SupportedVoiceSampleMimeType(resource.MimeType) || profile.VoiceKey != "sample:"+profile.SampleResourceID {
			return profile, false, nil
		}
	} else if strings.HasPrefix(profile.VoiceKey, "sample:") || profile.Provider == "user_upload" {
		return profile, false, nil
	}
	models := []string{}
	for _, value := range profile.CompatibleModels {
		if safeTeamCharacterText(value) {
			models = append(models, value)
		}
	}
	profile.CompatibleModels = models
	return profile, true, nil
}

func cleanTeamCharacter(tx *gorm.DB, teamID string, detail project.CharacterDetail) (project.CharacterDetail, error) {
	definition, _ := teamCharacterDefinition(detail.Character.Definition, false)
	detail.Character.Definition = definition
	representations := []project.CharacterRepresentationSummary{}
	roles := map[string]bool{}
	for _, item := range detail.Character.Representations {
		switch item.Role {
		case "primary", "front", "side", "back", "turnaround_sheet", "expression_sheet":
		default:
			continue
		}
		if !safeTeamCharacterText(item.ID) || item.MediaType != "image" {
			continue
		}
		resource, err := repository.New(tx).ResourceForUser(teamID, item.ResourceID)
		if err != nil && !errors.Is(err, gorm.ErrRecordNotFound) {
			return project.CharacterDetail{}, err
		}
		if err != nil || resource.Kind != "image" || resource.Status != model.ResourceStatusReady {
			continue
		}
		representations = append(representations, item)
		roles[item.Role] = true
	}
	detail.Character.Representations = representations
	detail.Character.VisualStatus = "missing"
	if roles["turnaround_sheet"] || (roles["front"] && roles["side"] && roles["back"]) {
		detail.Character.VisualStatus = "ready"
	} else if len(representations) > 0 {
		detail.Character.VisualStatus = "partial"
	}
	if detail.Character.Voice != nil {
		profile, ok, err := cleanTeamVoice(tx, teamID, detail.Character.Voice.Profile)
		if err != nil {
			return project.CharacterDetail{}, err
		}
		if !ok {
			detail.Character.Voice = nil
			detail.Character.VoiceStatus = "unavailable"
		} else {
			detail.Character.Voice.Profile = profile
			if !safeTeamCharacterText(detail.Character.Voice.Instructions) {
				detail.Character.Voice.Instructions = ""
			}
		}
	}
	if !safeTeamCharacterText(detail.Asset.Title) {
		detail.Asset.Title = ""
	}
	detail.Asset.StorageKey, detail.Asset.PreviewText, detail.Asset.Source = "", "", ""
	detail.Asset.Usages = []string{}
	detail.Asset.Character = &detail.Character
	return detail, nil
}

func (s *CanvasWorkspace) CanvasProjectVoiceProfiles(token, canvasID, projectID string) ([]project.VoiceProfileSummary, error) {
	items := []project.VoiceProfileSummary{}
	err := s.scopedDB(token, false, func(tx *gorm.DB, member model.TeamMember) error {
		if _, err := canvasLinkedProject(tx, member, canvasID, projectID); err != nil {
			return err
		}
		stored, err := repository.New(tx).VoiceProfiles(member.TeamID)
		if err != nil {
			return err
		}
		byKey := map[string]project.VoiceProfileSummary{}
		for _, row := range stored {
			item, ok, err := cleanTeamVoice(tx, member.TeamID, project.VoiceProfileForOutput(row))
			if err != nil {
				return err
			}
			if !ok {
				continue
			}
			if item.Provider == "openai_compatible" {
				byKey[item.VoiceKey] = item
			} else {
				items = append(items, item)
			}
		}
		for _, item := range project.BuiltinVoiceProfiles() {
			if stored, ok := byKey[item.VoiceKey]; ok {
				items = append(items, stored)
				delete(byKey, item.VoiceKey)
			} else {
				items = append(items, item)
			}
		}
		for _, item := range byKey {
			items = append(items, item)
		}
		return nil
	})
	return items, err
}
