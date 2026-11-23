package handler

import (
	"net/http"
	"path/filepath"
	"testing"

	"github.com/gin-gonic/gin"
	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/taskruntime"
)

func TestTaskRetryHTTPUsesPersistedSendEvidence(t *testing.T) {
	gin.SetMode(gin.TestMode)
	for _, tc := range []struct {
		name       string
		post       bool
		wantStatus int
	}{
		{"proven unsent", false, http.StatusOK},
		{"create post without task id", true, http.StatusConflict},
	} {
		t.Run(tc.name, func(t *testing.T) {
			db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "retry.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
			if err != nil {
				t.Fatal(err)
			}
			closeHandlerTestDB(t, db)
			if err := database.MigrateLocalSchema(db); err != nil {
				t.Fatal(err)
			}
			service := app.NewLocal(repository.New(db), t.TempDir())
			t.Cleanup(func() { _ = service.Close() })
			owner, err := service.LocalWorkspaceOwner()
			if err != nil {
				t.Fatal(err)
			}
			task := model.Task{ID: "retry-guard", UserID: owner.ID, Type: "canvas_video", Status: model.TaskStatusFailed, Stage: taskruntime.StageRequestNotSent, RouteRun: 1, Prompt: "scene", InputJSON: `{"mode":"video","prompt":"scene","config":{}}`}
			if err := db.Create(&task).Error; err != nil {
				t.Fatal(err)
			}
			if tc.post {
				if err := db.Create(&model.ApiCallLog{ID: "create-log", UserID: owner.ID, TaskID: task.ID, Capability: "video", RequestKind: "create", Method: "POST"}).Error; err != nil {
					t.Fatal(err)
				}
			}
			router := gin.New()
			router.Use(RuntimeDependenciesMiddleware(defaultRuntimeDependencies(service)))
			RegisterTaskRoutes(router.Group("/api"), service)
			response := creationAuthCall(t, router, http.MethodPost, "/api/tasks/"+task.ID+"/retry", nil, "{}")
			if response.Code != tc.wantStatus {
				t.Fatalf("status=%d body=%s", response.Code, response.Body.String())
			}
			stored := loadTask(t, db, task.ID)
			if tc.post && (stored.Status != model.TaskStatusFailed || stored.RouteRun != 1) {
				t.Fatalf("ambiguous POST was requeued: %+v", stored)
			}
			if !tc.post && (stored.Status != model.TaskStatusQueued || stored.RouteRun != 2 || stored.InputJSON != task.InputJSON) {
				t.Fatalf("safe retry lost its original request: %+v", stored)
			}
		})
	}
}
