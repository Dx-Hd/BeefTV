package team

import (
	"encoding/json"
	"errors"
	"net/http"
	"net/url"
	"path"
	"strings"
	"unicode/utf8"

	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/project"
	"infinite-canvas/backend/internal/prompts"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type CanvasLinkedProject struct {
	ID               string              `json:"id"`
	Name             string              `json:"name"`
	Status           model.ProjectStatus `json:"status"`
	Revision         int64               `json:"revision"`
	StylePresetID    string              `json:"stylePresetId"`
	StyleProfileJSON string              `json:"styleProfileJson"`
}

type CanvasLinkedProjectDetail struct {
	Project      CanvasLinkedProject        `json:"project"`
	Units        []model.ProjectUnit        `json:"units"`
	Assets       []project.AssetSummary     `json:"assets"`
	AssetFolders []model.ProjectAssetFolder `json:"assetFolders"`
}

func canvasLinkedProject(tx *gorm.DB, member model.TeamMember, canvasID, projectID string) (*model.Project, error) {
	if canvasID == "" || canvasID != strings.TrimSpace(canvasID) || projectID == "" || projectID != strings.TrimSpace(projectID) || utf8.RuneCountInString(canvasID) > 80 || utf8.RuneCountInString(projectID) > 80 {
		return nil, ErrInvalid
	}
	service := project.New(repository.New(tx), project.Dependencies{})
	item, err := service.Owned(member.TeamID, projectID)
	if err != nil {
		return nil, err
	}
	var canvas model.CanvasProject
	if err := tx.Select("id").Where("id = ? AND user_id = ? AND project_id = ?", canvasID, member.TeamID, projectID).First(&canvas).Error; err != nil {
		return nil, err
	}
	return item, nil
}

func safeCanvasStyleProfile(raw string) string {
	if strings.TrimSpace(raw) == "" {
		return ""
	}
	var profile prompts.StyleProfileDocument
	if json.Unmarshal([]byte(raw), &profile) != nil {
		return ""
	}
	profile.CoverURL = safeCanvasStyleURL(profile.CoverURL)
	if profile.Tags == nil {
		profile.Tags = []string{}
	}
	if profile.ExecutionPolicy == "" {
		profile.ExecutionPolicy = "compatible-fallback"
	}
	selection := make(map[string]string)
	for _, key := range []string{"world", "medium", "tone", "character"} {
		if value, ok := profile.Selection[key]; ok {
			selection[key] = value
		}
	}
	profile.Selection = selection
	for index := range profile.Assets {
		asset := &profile.Assets[index]
		asset.SourceURL = safeCanvasStyleURL(asset.SourceURL)
		for position, value := range asset.ReferenceURLs {
			asset.ReferenceURLs[position] = safeCanvasStyleURL(value)
		}
		if asset.License != nil {
			source := strings.TrimSpace(asset.License.Source)
			lowerSource := strings.ToLower(source)
			if strings.HasPrefix(lowerSource, "http://") || strings.HasPrefix(lowerSource, "https://") || strings.HasPrefix(source, "/") {
				asset.License.Source = safeCanvasStyleURL(source)
			}
		}
		if asset.Status == "validated" && ((asset.Kind == "lora" && strings.TrimSpace(asset.SourceID) == "" && asset.SourceURL == "") || (asset.Kind == "reference" && len(prompts.NonEmptyStyleProfileStrings(asset.ReferenceURLs)) == 0 && len(prompts.NonEmptyStyleProfileStrings(asset.ReferenceResourceIDs)) == 0)) {
			asset.Status = "unavailable"
		}
	}
	encoded, err := json.Marshal(profile)
	if err != nil {
		return ""
	}
	var document map[string]any
	if json.Unmarshal(encoded, &document) != nil {
		return ""
	}
	removeCanvasStyleNulls(document)
	encoded, err = json.Marshal(document)
	if err != nil {
		return ""
	}
	return string(encoded)
}

func removeCanvasStyleNulls(value any) {
	switch item := value.(type) {
	case map[string]any:
		for key, child := range item {
			if child == nil {
				delete(item, key)
			} else {
				removeCanvasStyleNulls(child)
			}
		}
	case []any:
		for _, child := range item {
			removeCanvasStyleNulls(child)
		}
	}
}

func safeCanvasStyleURL(value string) string {
	if value == "" {
		return ""
	}
	parsed, err := url.Parse(value)
	if err != nil || parsed.User != nil || (parsed.Scheme != "" && parsed.Scheme != "http" && parsed.Scheme != "https") || (parsed.Scheme == "" && (parsed.Host != "" || !strings.HasPrefix(parsed.Path, "/"))) || (parsed.Scheme != "" && parsed.Host == "") {
		return ""
	}
	cleanPath := path.Clean(parsed.Path)
	if (cleanPath == "/api" || strings.HasPrefix(cleanPath, "/api/")) && cleanPath != "/api/team" && !strings.HasPrefix(cleanPath, "/api/team/") {
		return ""
	}
	parsed.RawQuery, parsed.Fragment = "", ""
	return parsed.String()
}

func canvasLinkedProjectView(item *model.Project) CanvasLinkedProject {
	return CanvasLinkedProject{ID: item.ID, Name: item.Name, Status: item.Status, Revision: item.Revision, StylePresetID: item.StylePresetID, StyleProfileJSON: safeCanvasStyleProfile(item.StyleProfileJSON)}
}

func (s *CanvasWorkspace) CanvasProjectDetail(token, canvasID, projectID string) (CanvasLinkedProjectDetail, error) {
	var result CanvasLinkedProjectDetail
	err := s.scopedDB(token, false, func(tx *gorm.DB, member model.TeamMember) error {
		item, err := canvasLinkedProject(tx, member, canvasID, projectID)
		if err != nil {
			return err
		}
		repo := repository.New(tx)
		units, err := repo.ProjectUnitSummaries(item.ID)
		if err != nil {
			return err
		}
		service := project.New(repo, project.Dependencies{})
		assets, err := service.ProjectAssets(member.TeamID, item.ID)
		if err != nil {
			return err
		}
		folders, err := service.ProjectAssetFolders(member.TeamID, item.ID)
		if err != nil {
			return err
		}
		for index := range assets {
			assets[index].Character = nil
			assets[index].Source = ""
			key := assets[index].StorageKey
			if !strings.HasPrefix(key, "resource:") {
				assets[index].StorageKey = ""
			} else {
				resource, resourceErr := repo.ResourceForUser(member.TeamID, strings.TrimPrefix(key, "resource:"))
				if resourceErr != nil && !errors.Is(resourceErr, gorm.ErrRecordNotFound) {
					return resourceErr
				}
				if resourceErr != nil || resource.Status != model.ResourceStatusReady || resource.Kind != assets[index].MediaType {
					assets[index].StorageKey = ""
				}
			}
		}
		result = CanvasLinkedProjectDetail{Project: canvasLinkedProjectView(item), Units: units, Assets: assets, AssetFolders: folders}
		return nil
	})
	return result, err
}

func (s *CanvasWorkspace) CanvasProjectUnit(token, canvasID, projectID, unitID string) (model.ProjectUnit, error) {
	var unit model.ProjectUnit
	err := s.scopedDB(token, false, func(tx *gorm.DB, member model.TeamMember) error {
		if _, err := canvasLinkedProject(tx, member, canvasID, projectID); err != nil {
			return err
		}
		var err error
		unit, err = project.New(repository.New(tx), project.Dependencies{}).GetProjectUnit(member.TeamID, projectID, unitID)
		return err
	})
	return unit, err
}

func (s *CanvasWorkspace) UpdateCanvasProjectStyle(token, canvasID, projectID string, revision int64, presetID, profileJSON string) (CanvasLinkedProject, error) {
	if revision < 1 || revision >= 9007199254740991 || utf8.RuneCountInString(presetID) > 64 {
		return CanvasLinkedProject{}, ErrInvalid
	}
	var result CanvasLinkedProject
	err := s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		item, err := canvasLinkedProject(tx, member, canvasID, projectID)
		if err != nil {
			return err
		}
		if item.Status == model.ProjectStatusArchived {
			return kernel.BadAuthRequest("项目已归档，不能修改画风")
		}
		locked := tx.Model(&model.Project{}).Where("id = ? AND user_id = ? AND revision = ?", projectID, member.TeamID, revision).UpdateColumn("revision", gorm.Expr("revision"))
		if locked.Error != nil {
			return locked.Error
		}
		if locked.RowsAffected != 1 {
			return kernel.NewAppError(http.StatusConflict, "项目已被其他操作更新，请刷新后重试")
		}
		updated, err := project.New(repository.New(tx), project.Dependencies{}).UpdateProject(member.TeamID, projectID, project.UpdateProjectRequest{StylePresetID: &presetID, StyleProfileJSON: &profileJSON})
		if err != nil {
			return err
		}
		result = canvasLinkedProjectView(&updated)
		return nil
	})
	return result, err
}
