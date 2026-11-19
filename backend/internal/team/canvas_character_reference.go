package team

import (
	"encoding/json"
	"errors"
	"strings"

	"infinite-canvas/backend/internal/assets"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type canvasCharacterReference struct {
	Asset      model.Asset
	Version    model.AssetVersion
	Definition map[string]any
	ProjectID  string
}

func resolveCanvasCharacterReference(tx *gorm.DB, teamID, canvasID string, meta map[string]any, lock bool) (canvasCharacterReference, error) {
	invalid := canvasCharacterReference{}
	if storyboardString(meta["workflowKind"]) != "character" || !generationSpecialReferenceReady(meta) {
		return invalid, ErrGenerationMode
	}
	assetID := storyboardString(meta["characterAssetId"])
	policy := storyboardString(meta["characterVersionPolicy"])
	if assetID == "" || assets.ValidID(assetID) != assetID || (policy != "" && policy != "current" && policy != "pinned") {
		return invalid, ErrGenerationMode
	}
	if lock {
		result := tx.Model(&model.Asset{}).Where("id = ? AND user_id = ?", assetID, teamID).UpdateColumn("id", gorm.Expr("id"))
		if result.Error != nil {
			return invalid, result.Error
		}
		if result.RowsAffected != 1 {
			return invalid, ErrGenerationMode
		}
	}
	repo := repository.New(tx)
	asset, err := repo.AssetForUser(teamID, assetID)
	if err != nil {
		return invalid, canvasCharacterLookupError(err)
	}
	if asset.Kind != "entity" || asset.Category != model.AssetCategoryCharacter || asset.Status == model.AssetVersionStatusArchived {
		return invalid, ErrGenerationMode
	}
	var canvas model.CanvasProject
	if err := tx.Select("id", "project_id").Where("id = ? AND user_id = ?", canvasID, teamID).First(&canvas).Error; err != nil {
		return invalid, canvasCharacterLookupError(err)
	}
	if canvas.ProjectID != "" {
		var count int64
		if err := tx.Table("project_asset_links AS l").Joins("JOIN projects AS p ON p.id = l.project_id").Where("l.project_id = ? AND l.asset_id = ? AND p.user_id = ?", canvas.ProjectID, assetID, teamID).Count(&count).Error; err != nil {
			return invalid, err
		}
		if count != 1 {
			return invalid, ErrGenerationMode
		}
	}
	versionID := asset.PrimaryVersionID
	if policy == "pinned" {
		versionID = storyboardString(meta["characterVersionId"])
	}
	if versionID == "" || assets.ValidID(versionID) != versionID {
		return invalid, ErrGenerationMode
	}
	if lock {
		result := tx.Model(&model.AssetVersion{}).Where("id = ? AND asset_id = ?", versionID, assetID).UpdateColumn("id", gorm.Expr("id"))
		if result.Error != nil {
			return invalid, result.Error
		}
		if result.RowsAffected != 1 {
			return invalid, ErrGenerationMode
		}
	}
	version, err := repo.AssetVersionForAsset(assetID, versionID)
	if err != nil {
		return invalid, canvasCharacterLookupError(err)
	}
	var definition map[string]any
	if version.Status == model.AssetVersionStatusArchived || json.Unmarshal([]byte(version.DefinitionJSON), &definition) != nil || definition == nil {
		return invalid, ErrGenerationMode
	}
	return canvasCharacterReference{Asset: *asset, Version: *version, Definition: definition, ProjectID: canvas.ProjectID}, nil
}

func (r canvasCharacterReference) prompt() string {
	parts := []string{"【角色卡：" + strings.TrimSpace(r.Asset.Title) + "】"}
	for _, key := range []string{"role", "appearance", "physique", "clothing", "personality", "props", "consistencyPrompt"} {
		if value := storyboardString(r.Definition[key]); value != "" {
			parts = append(parts, value)
		}
	}
	return strings.Join(parts, "\n")
}

func (r canvasCharacterReference) definitionProof() (string, error) {
	return storyboardDigest([]any{r.ProjectID, r.Asset.ID, r.Asset.Title, r.Asset.Status, r.Version.ID, r.Version.Status, r.Version.Version, r.Definition})
}

func canvasCharacterLookupError(err error) error {
	if errors.Is(err, gorm.ErrRecordNotFound) {
		return ErrGenerationMode
	}
	return err
}
