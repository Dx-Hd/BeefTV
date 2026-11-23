package team

import (
	"errors"
	"testing"

	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

func TestCanvasCharacterReferenceRequiresScopedVersion(t *testing.T) {
	_, db, group, _ := fixture(t)
	for _, row := range []any{
		&model.Project{ID: "linked-project", UserID: group.ID, Name: "已关联"},
		&model.Project{ID: "unlinked-project", UserID: group.ID, Name: "未关联"},
		&model.Project{ID: "other-project", UserID: "other-team", Name: "其他团队"},
		&model.CanvasProject{ID: "linked", UserID: group.ID, ProjectID: "linked-project"},
		&model.CanvasProject{ID: "unlinked", UserID: group.ID, ProjectID: "unlinked-project"},
		&model.CanvasProject{ID: "other-canvas", UserID: "other-team", ProjectID: "other-project"},
		&model.CanvasProject{ID: "foreign-project-canvas", UserID: group.ID, ProjectID: "other-project"},
		&model.Asset{ID: "character", UserID: group.ID, Kind: "entity", Category: model.AssetCategoryCharacter, Status: model.AssetVersionStatusConfirmed, PrimaryVersionID: "current"},
		&model.Asset{ID: "other-character", UserID: group.ID, Kind: "entity", Category: model.AssetCategoryCharacter, Status: model.AssetVersionStatusConfirmed, PrimaryVersionID: "foreign"},
		&model.Asset{ID: "foreign-character", UserID: "other-team", Kind: "entity", Category: model.AssetCategoryCharacter, Status: model.AssetVersionStatusConfirmed, PrimaryVersionID: "foreign-team"},
		&model.ProjectAssetLink{ID: "owned-link", ProjectID: "linked-project", AssetID: "character"},
		&model.ProjectAssetLink{ID: "invalid-link", ProjectID: "other-project", AssetID: "character"},
		&model.AssetVersion{ID: "older", AssetID: "character", Version: 1, Status: model.AssetVersionStatusConfirmed, DefinitionJSON: `{"role":"旧设定"}`},
		&model.AssetVersion{ID: "current", AssetID: "character", Version: 2, Status: model.AssetVersionStatusConfirmed, DefinitionJSON: `{"role":"新设定"}`},
		&model.AssetVersion{ID: "archived", AssetID: "character", Version: 3, Status: model.AssetVersionStatusArchived, DefinitionJSON: `{}`},
		&model.AssetVersion{ID: "foreign", AssetID: "other-character", Version: 1, Status: model.AssetVersionStatusConfirmed, DefinitionJSON: `{}`},
		&model.AssetVersion{ID: "foreign-team", AssetID: "foreign-character", Version: 1, Status: model.AssetVersionStatusConfirmed, DefinitionJSON: `{}`},
	} {
		if err := db.Create(row).Error; err != nil {
			t.Fatal(err)
		}
	}
	for _, tc := range []struct {
		name, canvas, asset, policy, saved, wantVersion, wantRole string
	}{
		{"current", "linked", "character", "current", "older", "current", "新设定"},
		{"legacy-current", "linked", "character", "", "older", "current", "新设定"},
		{"pinned", "linked", "character", "pinned", "older", "older", "旧设定"},
		{"missing-pin", "linked", "character", "pinned", "", "", ""},
		{"unknown-policy", "linked", "character", "unknown", "older", "", ""},
		{"archived-pin", "linked", "character", "pinned", "archived", "", ""},
		{"foreign-version", "linked", "character", "pinned", "foreign", "", ""},
		{"foreign-asset", "linked", "foreign-character", "current", "", "", ""},
		{"unlinked-project", "unlinked", "character", "current", "", "", ""},
		{"foreign-canvas", "other-canvas", "character", "current", "", "", ""},
		{"foreign-project", "foreign-project-canvas", "character", "current", "", "", ""},
	} {
		t.Run(tc.name, func(t *testing.T) {
			err := db.Transaction(func(tx *gorm.DB) error {
				ref, err := resolveCanvasCharacterReference(tx, group.ID, tc.canvas, map[string]any{
					"workflowKind": "character", "characterAssetId": tc.asset, "characterVersionPolicy": tc.policy, "characterVersionId": tc.saved,
				}, true)
				if tc.wantVersion == "" {
					if !errors.Is(err, ErrGenerationMode) {
						t.Errorf("invalid character accepted: %+v, %v", ref, err)
					}
				} else if err != nil || ref.Version.ID != tc.wantVersion || ref.Definition["role"] != tc.wantRole || ref.ProjectID != "linked-project" {
					t.Errorf("character version mismatch: %+v, %v", ref, err)
				}
				return err
			})
			if tc.wantVersion != "" && err != nil {
				t.Fatal(err)
			}
		})
	}
}
