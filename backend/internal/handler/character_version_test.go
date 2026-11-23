package handler

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"

	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/project"
	"infinite-canvas/backend/internal/repository"

	"github.com/gin-gonic/gin"
	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
)

func TestProjectCharacterVersionHTTP(t *testing.T) {
	gin.SetMode(gin.TestMode)
	db, err := gorm.Open(sqlite.Open("file:"+kernel.NewID()+"?mode=memory&cache=shared"), &gorm.Config{})
	if err != nil {
		t.Fatal(err)
	}
	if err := db.AutoMigrate(&model.Project{}, &model.ProjectAssetLink{}, &model.Asset{}, &model.AssetVersion{}, &model.AssetRepresentation{}, &model.CharacterVoiceBinding{}, &model.VoiceProfile{}, &model.Shot{}, &model.ShotAssetReference{}); err != nil {
		t.Fatal(err)
	}
	now := time.Now()
	for _, item := range []any{
		&model.Project{ID: "project", UserID: "owner", Name: "项目", Status: model.ProjectStatusActive, Revision: 1, CreatedAt: now, UpdatedAt: now},
		&model.Asset{ID: "character", UserID: "owner", Kind: "entity", Category: model.AssetCategoryCharacter, Status: model.AssetVersionStatusConfirmed, PrimaryVersionID: "current", Title: "角色", PayloadJSON: `{}`, CreatedAt: now, UpdatedAt: now},
		&model.ProjectAssetLink{ID: "link", ProjectID: "project", AssetID: "character", CreatedAt: now},
		&model.AssetVersion{ID: "old", AssetID: "character", Version: 1, Status: model.AssetVersionStatusConfirmed, DefinitionJSON: `{"role":"旧设定"}`, CreatedAt: now, UpdatedAt: now},
		&model.AssetVersion{ID: "current", AssetID: "character", Version: 2, Status: model.AssetVersionStatusConfirmed, DefinitionJSON: `{"role":"新设定"}`, CreatedAt: now, UpdatedAt: now},
		&model.AssetVersion{ID: "foreign", AssetID: "other", Version: 1, Status: model.AssetVersionStatusConfirmed, DefinitionJSON: `{"role":"其他设定"}`, CreatedAt: now, UpdatedAt: now},
	} {
		if err := db.Create(item).Error; err != nil {
			t.Fatal(err)
		}
	}
	router := gin.New()
	RegisterProjectRoutes(router.Group("/api"), &rateOwners{}, project.New(repository.New(db), project.Dependencies{}), nil)
	for _, tc := range []struct{ query, version, role string }{
		{"", "current", "新设定"},
		{"?versionId=old", "old", "旧设定"},
	} {
		recorder := httptest.NewRecorder()
		router.ServeHTTP(recorder, httptest.NewRequest(http.MethodGet, "/api/projects/project/characters/character"+tc.query, nil))
		var response struct {
			Code int                     `json:"code"`
			Data project.CharacterDetail `json:"data"`
		}
		if err := json.Unmarshal(recorder.Body.Bytes(), &response); err != nil || recorder.Code != http.StatusOK || response.Code != 0 || response.Data.Character.VersionID != tc.version || response.Data.Character.Definition["role"] != tc.role {
			t.Fatalf("query %q: status %d, response %s, decode %v", tc.query, recorder.Code, recorder.Body, err)
		}
	}
	recorder := httptest.NewRecorder()
	router.ServeHTTP(recorder, httptest.NewRequest(http.MethodGet, "/api/projects/project/characters/character?versionId=foreign", nil))
	if recorder.Code != http.StatusNotFound {
		t.Fatalf("foreign version returned status %d: %s", recorder.Code, recorder.Body)
	}
}
