package task

import (
	"fmt"
	"testing"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/taskruntime"
)

func TestCharacterRetryPreservesStoredRequestInSQLite(t *testing.T) {
	for _, mode := range []string{"text", "image", "video", "audio"} {
		t.Run(mode, func(t *testing.T) {
			svc, db, _ := specializedSQLite(t, func(deps *Dependencies, _ *drainRuntime) {
				deps.Catalog = passCatalog{}
				deps.Secrets = passSecrets{}
				deps.Media = allowMedia{}
				deps.Policy = staticPolicy{limit: 8}
				deps.Images = guardedRetryImages{}
				deps.Failures = failClass{}
				deps.Present = identityPresent{}
			})
			if err := db.AutoMigrate(&model.TaskTextDelta{}, &model.RouteAttempt{}, &model.ImageSubmission{}, &model.ApiCallLog{}, &model.Result{}); err != nil {
				t.Fatal(err)
			}
			seedSQLiteUser(t, db, "owner", "canvas", "old-image", "image/png")
			input := fmt.Sprintf(`{"mode":%q,"prompt":"original","referenceImages":[{"storageKey":"resource:old-image"}],"metadata":{"nodeId":"target","resolvedCharacterVersions":[{"assetId":"role","versionId":"v1"}]}}`, mode)
			original := model.Task{ID: "original", UserID: "owner", ProjectID: "canvas", Type: "canvas_" + mode, Status: model.TaskStatusFailed, Stage: taskruntime.StageRequestNotSent, InputJSON: input, Prompt: "original"}
			if err := db.Create(&original).Error; err != nil {
				t.Fatal(err)
			}
			retried, err := svc.Retry("owner", original.ID)
			if err != nil {
				t.Fatal(err)
			}
			var stored model.Task
			if err := db.First(&stored, "id = ?", original.ID).Error; err != nil {
				t.Fatal(err)
			}
			if retried.ID != original.ID || stored.Status != model.TaskStatusQueued || stored.InputJSON != input {
				t.Fatalf("retry did not preserve original task and input: status=%s id=%s", stored.Status, retried.ID)
			}
		})
	}
}

func TestCharacterRetryDoesNotReplaceMissingOriginalResource(t *testing.T) {
	svc, db, _ := specializedSQLite(t, func(deps *Dependencies, _ *drainRuntime) {
		deps.Catalog = passCatalog{}
		deps.Secrets = passSecrets{}
		deps.Media = allowMedia{}
		deps.Policy = staticPolicy{limit: 8}
		deps.Images = imageGuard{}
		deps.Failures = failClass{}
		deps.Present = identityPresent{}
	})
	if err := db.AutoMigrate(&model.TaskTextDelta{}); err != nil {
		t.Fatal(err)
	}
	seedSQLiteUser(t, db, "owner", "canvas", "", "")
	input := `{"mode":"image","referenceImages":[{"storageKey":"resource:missing-old-image"}],"metadata":{"nodeId":"target","resolvedCharacterVersions":[{"assetId":"role","versionId":"v1"}]}}`
	original := model.Task{ID: "original", UserID: "owner", ProjectID: "canvas", Type: "canvas_image", Status: model.TaskStatusFailed, InputJSON: input}
	if err := db.Create(&original).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := svc.Retry("owner", original.ID); err == nil {
		t.Fatal("missing original resource was accepted")
	}
	var stored model.Task
	if err := db.First(&stored, "id = ?", original.ID).Error; err != nil {
		t.Fatal(err)
	}
	if stored.Status != model.TaskStatusFailed || stored.InputJSON != input {
		t.Fatal("failed retry changed the original task")
	}
}
