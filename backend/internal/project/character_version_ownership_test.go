package project

import (
	"errors"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

func TestProjectCharacterVersionPreservesHistoricalDefinitionAndOwnership(t *testing.T) {
	svc, db := newTestService(t, nil)
	project := seedProject(t, db, model.Project{ID: "project", UserID: "user", Name: "测试项目"})
	created, err := svc.CreateProjectCharacter("user", project.ID, CreateProjectCharacterRequest{Name: "角色", Definition: map[string]any{"role": "旧设定"}})
	if err != nil {
		t.Fatal(err)
	}
	updated, err := svc.UpdateProjectCharacter("user", project.ID, created.Asset.ID, UpdateProjectCharacterRequest{Name: "角色", Definition: map[string]any{"role": "新设定"}})
	if err != nil {
		t.Fatal(err)
	}
	if updated.Character.VersionID == created.Character.VersionID {
		t.Fatal("update did not create a new version")
	}
	pinned, err := svc.ProjectCharacterVersion("user", project.ID, created.Asset.ID, created.Character.VersionID)
	if err != nil || pinned.Character.VersionID != created.Character.VersionID || pinned.Character.Definition["role"] != "旧设定" || pinned.Asset.Character == nil || pinned.Asset.Character.VersionID != pinned.Character.VersionID {
		t.Fatalf("historical character = %+v, %v", pinned, err)
	}
	current, err := svc.ProjectCharacter("user", project.ID, created.Asset.ID)
	if err != nil || current.Character.VersionID != updated.Character.VersionID || current.Character.Definition["role"] != "新设定" {
		t.Fatalf("current character = %+v, %v", current, err)
	}
	other, err := svc.CreateProjectCharacter("user", project.ID, CreateProjectCharacterRequest{Name: "另一角色"})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := svc.ProjectCharacterVersion("user", project.ID, created.Asset.ID, other.Character.VersionID); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("another asset's version accepted: %v", err)
	}
	if _, err := svc.ProjectCharacterVersion("other-user", project.ID, created.Asset.ID, created.Character.VersionID); err == nil {
		t.Fatal("another user read a historical version")
	}
	if err := db.Model(&model.Asset{}).Where("id = ?", created.Asset.ID).UpdateColumn("primary_version_id", other.Character.VersionID).Error; err != nil {
		t.Fatal(err)
	}
	pinned, err = svc.ProjectCharacterVersion("user", project.ID, created.Asset.ID, created.Character.VersionID)
	if err != nil || pinned.Character.VersionID != created.Character.VersionID {
		t.Fatalf("historical character depends on invalid current version: %+v, %v", pinned, err)
	}
	if err := db.Model(&model.AssetVersion{}).Where("id = ?", created.Character.VersionID).Update("status", model.AssetVersionStatusArchived).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := svc.ProjectCharacterVersion("user", project.ID, created.Asset.ID, created.Character.VersionID); err == nil {
		t.Fatal("archived historical version accepted")
	}
}

func TestCharacterRejectsAnotherAssetsPrimaryVersion(t *testing.T) {
	svc, db := newTestService(t, nil)
	ownProject := seedProject(t, db, model.Project{ID: "project-a", UserID: "user-a", Name: "测试项目"})
	otherProject := seedProject(t, db, model.Project{ID: "project-b", UserID: "user-b", Name: "其他测试项目"})
	own, err := svc.CreateProjectCharacter("user-a", ownProject.ID, CreateProjectCharacterRequest{Name: "角色甲", Definition: map[string]any{"role": "甲的设定"}})
	if err != nil {
		t.Fatal(err)
	}
	sameOwner, err := svc.CreateProjectCharacter("user-a", ownProject.ID, CreateProjectCharacterRequest{Name: "角色乙", Definition: map[string]any{"role": "乙的设定"}})
	if err != nil {
		t.Fatal(err)
	}
	foreign, err := svc.CreateProjectCharacter("user-b", otherProject.ID, CreateProjectCharacterRequest{Name: "角色丙", Definition: map[string]any{"role": "丙的设定"}})
	if err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct{ name, versionID string }{
		{"same owner", sameOwner.Character.VersionID},
		{"other owner", foreign.Character.VersionID},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if err := db.Model(&model.Asset{}).Where("id = ?", own.Asset.ID).Update("primary_version_id", tc.versionID).Error; err != nil {
				t.Fatal(err)
			}
			detail, err := svc.ProjectCharacter("user-a", ownProject.ID, own.Asset.ID)
			if !errors.Is(err, gorm.ErrRecordNotFound) || detail.Character.VersionID != "" {
				t.Fatalf("foreign version exposed through detail: %+v %v", detail, err)
			}
			if _, err := svc.UpdateProjectCharacter("user-a", ownProject.ID, own.Asset.ID, UpdateProjectCharacterRequest{Name: "更新", Definition: map[string]any{"role": "修改"}}); !errors.Is(err, gorm.ErrRecordNotFound) {
				t.Fatalf("foreign version accepted for update: %v", err)
			}
			now := time.Now()
			candidate := model.ProjectAssetCandidate{ID: "candidate-" + tc.name, ProjectID: ownProject.ID, Name: "候选", Category: model.AssetCategoryCharacter, Status: "pending_confirmation", DetailsJSON: `{}`, CreatedAt: now, UpdatedAt: now}
			if err := db.Create(&candidate).Error; err != nil {
				t.Fatal(err)
			}
			if _, err := svc.ConfirmProjectAssetCandidate("user-a", ownProject.ID, candidate.ID, ConfirmProjectAssetCandidateRequest{AssetID: own.Asset.ID}); !errors.Is(err, gorm.ErrRecordNotFound) {
				t.Fatalf("foreign version accepted for candidate merge: %v", err)
			}
			if err := db.First(&candidate, "id = ?", candidate.ID).Error; err != nil || candidate.Status != "pending_confirmation" {
				t.Fatalf("candidate changed after rejected merge: %+v %v", candidate, err)
			}
			var versions int64
			if err := db.Model(&model.AssetVersion{}).Where("asset_id = ?", own.Asset.ID).Count(&versions).Error; err != nil || versions != 1 {
				t.Fatalf("rejected operation created a version: %d %v", versions, err)
			}
		})
	}
	if err := db.Model(&model.Asset{}).Where("id = ?", own.Asset.ID).Update("primary_version_id", own.Character.VersionID).Error; err != nil {
		t.Fatal(err)
	}
	detail, err := svc.ProjectCharacter("user-a", ownProject.ID, own.Asset.ID)
	if err != nil || detail.Character.VersionID != own.Character.VersionID || detail.Character.Definition["role"] != "甲的设定" {
		t.Fatalf("valid character version: %+v %v", detail, err)
	}
}
