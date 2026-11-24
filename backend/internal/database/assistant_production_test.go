package database

import (
	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
	"infinite-canvas/backend/internal/model"
	"path/filepath"
	"testing"
)

func TestProductionAuthorizationMigrationPreservesV19HistoryAndRequiresColumn(t *testing.T) {
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "v19.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	sql, _ := db.DB()
	defer sql.Close()
	if err = MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err = db.Create(&model.AssistantTurn{TurnID: "old", UserID: "local", CanvasID: "canvas", State: "settled", ContinuationInvalidated: true}).Error; err != nil {
		t.Fatal(err)
	}
	if err = db.Exec("ALTER TABLE assistant_turns DROP COLUMN generation_authorization_json").Error; err != nil {
		t.Fatal(err)
	}
	if RequireLocalSchema(db) == nil {
		t.Fatal("missing authorization column accepted as ready")
	}
	if err = db.Exec("DELETE FROM local_schema_migrations WHERE version >= 20").Error; err != nil {
		t.Fatal(err)
	}
	var before []localSchemaMigration
	db.Order("version").Find(&before)
	if err = MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err = RequireLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	var turn model.AssistantTurn
	if err = db.First(&turn, "turn_id = ?", "old").Error; err != nil || turn.State != "settled" || !turn.ContinuationInvalidated || turn.GenerationAuthorizationJSON != "" {
		t.Fatal("old history changed", turn, err)
	}
	if err = db.Model(&turn).Update("generation_authorization_json", `{"sourceTurnId":"old"}`).Error; err != nil {
		t.Fatal(err)
	}
	if err = MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err = db.First(&turn, "turn_id = ?", "old").Error; err != nil || turn.GenerationAuthorizationJSON != `{"sourceTurnId":"old"}` {
		t.Fatal("repeated migration erased authorization", err)
	}
	var after []localSchemaMigration
	db.Order("version").Find(&after)
	if len(after) != len(before)+40 || after[len(before)+39].Name != "team-point-ledger-links" || after[len(before)+38].Name != "team-media-character-proof" || after[len(before)+37].Name != "team-media-skill-proof" || after[len(before)+36].Name != "team-skill-grants" || after[len(before)+35].Name != "team-art-critique-runs" || after[len(before)+34].Name != "team-transcription-submissions" || after[len(before)+33].Name != "team-upscale-submissions" || after[len(before)+32].Name != "team-canvas-storyboard-runs" || after[len(before)+31].Name != "team-canvas-copy-receipts" || after[len(before)+30].Name != "team-canvas-imports" || after[len(before)+29].Name != "team-assistant-calls" || after[len(before)+28].Name != "team-canvas-workflow-run-steps" || after[len(before)+27].Name != "team-canvas-workflow-runs" || after[len(before)+26].Name != "team-text-send-fence" || after[len(before)+25].Name != "team-canvas-workflow-templates" || after[len(before)+24].Name != "team-self-registration" || after[len(before)+23].Name != "team-image-send-fence" || after[len(before)+22].Name != "team-audio-advanced-options" || after[len(before)+21].Name != "team-generation-batches" || after[len(before)+20].Name != "team-image-advanced-options" || after[len(before)+19].Name != "team-media-reference-snapshots" || after[len(before)+18].Name != "team-image-reference-snapshots" || after[len(before)+17].Name != "team-video-audio" || after[len(before)+16].Name != "team-image-reference" || after[len(before)+15].Name != "team-video-aspect-ratio" || after[len(before)+14].Name != "team-audio-generation-charges" || after[len(before)+13].Name != "team-image-generation-charges" || after[len(before)+12].Name != "team-member-point-limits" || after[len(before)+11].Name != "team-generation-charges" || after[len(before)+10].Name != "team-membership" || after[len(before)].Name != "assistant-production-authorization" || after[len(before)+1].Name != "skill-market-release-metadata" || after[len(before)+5].Name != "reconcile-preview-assistant-schema" || after[len(before)+6].Name != "task-recovery-outcome" || after[len(before)+7].Name != "task-beeftv-settlement" || after[len(before)+8].Name != "managed-media-query-identity" || after[len(before)+9].Name != "task-failure-category" {
		t.Fatal("migration identity changed")
	}
	for i, row := range before {
		if row.Name != after[i].Name || !row.AppliedAt.Equal(after[i].AppliedAt) {
			t.Fatal("old ledger changed")
		}
	}
}
