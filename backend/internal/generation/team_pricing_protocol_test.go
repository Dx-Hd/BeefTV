package generation

import (
	"context"
	"path/filepath"
	"testing"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

func TestTeamDirectProtocolGuard(t *testing.T) {
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "fixture.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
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
	if err := db.Create(&model.Team{ID: "team", WorkspaceID: "owner", Name: "Team"}).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Task{ID: "task", UserID: "team", Type: "fixture", Status: model.TaskStatusRunning, RouteRun: 1, InputJSON: `{}`}).Error; err != nil {
		t.Fatal(err)
	}
	charge := model.TeamGenerationCharge{ID: "charge", TeamID: "team", MemberID: "member", OperationID: "operation", RequestHash: "hash", CanvasID: "canvas", NodeID: "node", TaskID: "task", RouteRun: 1, Status: "reserved", ModelKey: "channel::model", Kind: "image"}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	guard := NewTeamPricingGuard(repository.New(db))
	ctx := WithRuntime(context.Background(), Runtime{TeamPricing: guard, Call: CallMeta{UserID: "team", TaskID: "task", RequestKind: "create"}})
	for _, tc := range []struct {
		kind     string
		protocol model.ChannelInterfaceType
	}{
		{"image", model.ChannelInterfaceOpenAIImage},
		{"video", model.ChannelInterfaceNewAPIChannel2},
		{"audio", model.ChannelInterfaceOpenAIAudio},
	} {
		t.Run(tc.kind, func(t *testing.T) {
			if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", charge.ID).Update("kind", tc.kind).Error; err != nil {
				t.Fatal(err)
			}
			input := Input{Mode: tc.kind, Config: Config{Model: "model", InterfaceType: string(tc.protocol)}}
			if err := guard.CheckMode(ctx, input); err != nil {
				t.Fatalf("supported protocol rejected: %v", err)
			}
			input.Config.InterfaceType = "unsupported"
			if err := guard.CheckMode(ctx, input); err == nil {
				t.Fatal("unsupported protocol accepted")
			}
		})
	}
}
