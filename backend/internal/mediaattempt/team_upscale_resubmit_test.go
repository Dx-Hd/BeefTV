package mediaattempt

import (
	"context"
	"path/filepath"
	"testing"

	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

type upscaleRecoveryRuntime struct{ Runtime }

func (upscaleRecoveryRuntime) ForTask(ctx context.Context, task model.Task) context.Context {
	return generation.WithCallMeta(ctx, generation.CallMeta{UserID: task.UserID, TaskID: task.ID})
}

func TestTeamUpscaleMissingReceiptNeverResubmits(t *testing.T) {
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "upscale.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := db.AutoMigrate(&model.Team{}, &model.TeamGenerationCharge{}, &model.Task{}); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Team{ID: "team", WorkspaceID: "owner", Name: "team"}).Error; err != nil {
		t.Fatal(err)
	}
	outcome := "unrecoverable"
	teamTask := model.Task{ID: "team-task", UserID: "team", Operation: "media.upscale.topaz", Status: model.TaskStatusFailed, RouteRun: 1, RecoveryOutcome: &outcome}
	if err := db.Create(&teamTask).Error; err != nil {
		t.Fatal(err)
	}
	charge := model.TeamGenerationCharge{ID: "charge", TeamID: "team", MemberID: "member", TaskID: teamTask.ID, OperationID: "op", Kind: "upscale", Status: "reserved", RouteRun: 1}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	service := New(Dependencies{Repository: repository.New(db), Runtime: upscaleRecoveryRuntime{}})
	if result, resubmitted, err := service.ResolveMissingManagedSubmission(context.Background(), teamTask); err != nil || result != "" || resubmitted {
		t.Fatalf("team original task should remain unknown: %q %v %v", result, resubmitted, err)
	}
	personalTask := model.Task{ID: "personal", UserID: "personal", Operation: "media.upscale.topaz", RecoveryOutcome: &outcome}
	if result, resubmitted, err := service.ResolveMissingManagedSubmission(context.Background(), personalTask); err != nil || result != outcome || resubmitted {
		t.Fatalf("personal behavior changed: %q %v %v", result, resubmitted, err)
	}
}
