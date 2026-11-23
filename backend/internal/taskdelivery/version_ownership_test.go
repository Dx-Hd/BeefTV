package taskdelivery

import (
	"encoding/json"
	"testing"
	"time"

	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"
	localtask "infinite-canvas/backend/internal/task"

	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
)

func TestDeliveryRequiresPrimaryVersionOfOutputAsset(t *testing.T) {
	for _, tc := range []struct {
		name    string
		version string
		valid   bool
	}{
		{"own version", "own-version", true},
		{"other asset version", "other-version", false},
		{"missing version", "missing-version", false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			db, err := gorm.Open(sqlite.Open("file:"+kernel.NewID()+"?mode=memory&cache=shared"), &gorm.Config{})
			if err != nil {
				t.Fatal(err)
			}
			if err := db.AutoMigrate(&model.Asset{}, &model.AssetVersion{}, &model.AssetRepresentation{}, &model.Resource{}, &model.Result{}, &model.Task{}); err != nil {
				t.Fatal(err)
			}
			now := time.Now()
			task := model.Task{ID: "task", UserID: "user-a", Type: "canvas_image", Status: model.TaskStatusSucceeded, CreatedAt: now, UpdatedAt: now}
			assetID := localtask.MaterializedAssetID(task.ID, 0)
			items := []any{
				&task,
				&model.Resource{ID: "own-resource", UserID: task.UserID, Kind: "image", Status: model.ResourceStatusReady, CreatedAt: now, UpdatedAt: now},
				&model.Asset{ID: assetID, UserID: task.UserID, Kind: "image", PrimaryVersionID: tc.version, CreatedAt: now, UpdatedAt: now},
				&model.Asset{ID: "other-asset", UserID: "user-b", Kind: "image", CreatedAt: now, UpdatedAt: now},
				&model.AssetVersion{ID: "own-version", AssetID: assetID, Version: 1, DefinitionJSON: "{}", CreatedAt: now, UpdatedAt: now},
				&model.AssetVersion{ID: "other-version", AssetID: "other-asset", Version: 1, DefinitionJSON: "{}", CreatedAt: now, UpdatedAt: now},
			}
			for _, item := range items {
				if err := db.Create(item).Error; err != nil {
					t.Fatal(err)
				}
			}
			store := NewRepoStore(repository.New(db), nil)
			output := localtask.CanonicalOutput{OutputIndex: 0, MediaType: "image", ResourceID: "own-resource"}
			if err := store.WithTx(func(tx Store) error {
				return (&Deliverer{}).deliverOne(tx, task, output, model.AssetRepresentation{}, now)
			}); err != nil {
				t.Fatal(err)
			}
			var records []model.Result
			if err := db.Where("task_id = ?", task.ID).Find(&records).Error; err != nil || len(records) != 1 {
				t.Fatalf("delivery result: %+v %v", records, err)
			}
			var stored localtask.CanonicalOutput
			if err := json.Unmarshal([]byte(records[0].Payload), &stored); err != nil {
				t.Fatal(err)
			}
			var representations []model.AssetRepresentation
			if err := db.Find(&representations).Error; err != nil {
				t.Fatal(err)
			}
			if tc.valid {
				if stored.MaterializedAssetID != assetID || stored.MaterializationErrorCode != "" || len(representations) != 1 || representations[0].AssetVersionID != "own-version" {
					t.Fatalf("valid output was not bound to its version: %+v %+v", stored, representations)
				}
			} else if stored.MaterializedAssetID != "" || stored.MaterializationErrorCode != localtask.MaterializeErrorPersistFailed || len(representations) != 0 {
				t.Fatalf("invalid version accepted: %+v %+v", stored, representations)
			}
		})
	}
}
