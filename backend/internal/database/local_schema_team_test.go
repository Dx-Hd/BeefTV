package database

import (
	"fmt"
	"path/filepath"
	"strings"
	"testing"

	"infinite-canvas/backend/internal/artcritique"
	"infinite-canvas/backend/internal/model"

	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

func TestTeamMigrationsRollbackWithLedgerFailure(t *testing.T) {
	for _, tc := range []struct {
		version     int64
		drop        []string
		columns     []string
		columnTable string
		table       string
		tables      []string
	}{
		{version: 38},
		{version: 39, drop: []string{"ALTER TABLE dxtv_team_generation_charges DROP COLUMN media_reference_snapshot"}, columns: []string{"media_reference_snapshot"}},
		{version: 40, drop: []string{"ALTER TABLE dxtv_team_generation_charges DROP COLUMN has_mask", "ALTER TABLE dxtv_team_generation_charges DROP COLUMN transparent_background"}, columns: []string{"has_mask", "transparent_background"}},
		{version: 41, drop: []string{"DROP TABLE dxtv_team_generation_batches"}, table: "dxtv_team_generation_batches"},
		{version: 42, drop: []string{"ALTER TABLE dxtv_team_generation_charges DROP COLUMN audio_speed", "ALTER TABLE dxtv_team_generation_charges DROP COLUMN audio_pitch", "ALTER TABLE dxtv_team_generation_charges DROP COLUMN audio_volume"}, columns: []string{"audio_speed", "audio_pitch", "audio_volume"}},
		{version: 43, drop: []string{"ALTER TABLE image_submissions DROP COLUMN team_send_token", "ALTER TABLE image_submissions DROP COLUMN team_send_expires_at", "ALTER TABLE image_submissions DROP COLUMN team_send_state"}, columns: []string{"team_send_token", "team_send_expires_at", "team_send_state"}, columnTable: "image_submissions"},
		{version: 44, drop: []string{"DROP TABLE dxtv_team_user_sessions", "DROP TABLE dxtv_team_users", "DROP INDEX idx_dxtv_team_members_user_id", "ALTER TABLE dxtv_team_members DROP COLUMN user_id"}, columns: []string{"user_id"}, columnTable: "dxtv_team_members", table: "dxtv_team_users"},
		{version: 45, drop: []string{"DROP TABLE dxtv_team_canvas_workflow_revisions", "DROP TABLE dxtv_team_canvas_workflows"}, table: "dxtv_team_canvas_workflows"},
		{version: 46, drop: []string{"DROP TABLE dxtv_team_text_submissions"}, table: "dxtv_team_text_submissions"},
		{version: 47, drop: []string{"DROP TABLE dxtv_team_canvas_workflow_runs"}, table: "dxtv_team_canvas_workflow_runs"},
		{version: 48, drop: []string{"DROP TABLE dxtv_team_canvas_workflow_run_steps"}, table: "dxtv_team_canvas_workflow_run_steps"},
		{version: 49, drop: []string{"DROP TABLE dxtv_team_assistant_turns", "DROP TABLE dxtv_team_assistant_operations", "DROP TABLE dxtv_team_assistant_receipts", "DROP TABLE dxtv_team_assistant_model_proposals", "DROP TABLE dxtv_team_assistant_model_calls"}, tables: []string{"dxtv_team_assistant_turns", "dxtv_team_assistant_operations", "dxtv_team_assistant_receipts", "dxtv_team_assistant_model_proposals", "dxtv_team_assistant_model_calls"}},
		{version: 50, drop: []string{"DROP TABLE team_canvas_imports"}, table: "team_canvas_imports"},
		{version: 51, drop: []string{"DROP TABLE team_canvas_copy_receipts"}, table: "team_canvas_copy_receipts"},
		{version: 52, drop: []string{"DROP TABLE team_canvas_storyboard_runs"}, table: "team_canvas_storyboard_runs"},
		{version: 53, drop: []string{"DROP TABLE dxtv_team_upscale_submissions"}, table: "dxtv_team_upscale_submissions"},
		{version: 54, drop: []string{"DROP TABLE team_transcription_submissions", "DROP TABLE team_transcription_quotes"}, tables: []string{"team_transcription_quotes", "team_transcription_submissions"}},
		{version: 55, drop: []string{"DROP TABLE dxtv_team_art_critique_stages", "DROP TABLE dxtv_team_art_critique_runs"}, tables: []string{"dxtv_team_art_critique_runs", "dxtv_team_art_critique_stages"}},
		{version: 56, drop: []string{"DROP TABLE team_skill_grants"}, table: "team_skill_grants"},
		{version: 57, drop: []string{"ALTER TABLE dxtv_team_generation_charges DROP COLUMN media_skill_proof_hash"}, columns: []string{"media_skill_proof_hash"}},
		{version: 58, drop: []string{"ALTER TABLE dxtv_team_generation_charges DROP COLUMN media_character_proof_hash"}, columns: []string{"media_character_proof_hash"}},
	} {
		t.Run(fmt.Sprintf("v%d", tc.version), func(t *testing.T) {
			db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "migration.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
			if err != nil {
				t.Fatal(err)
			}
			connection, err := db.DB()
			if err != nil {
				t.Fatal(err)
			}
			t.Cleanup(func() { _ = connection.Close() })
			if err := MigrateLocalSchema(db); err != nil {
				t.Fatal(err)
			}
			charge := model.TeamGenerationCharge{ID: "charge", TeamID: "team", MemberID: "member", OperationID: "operation", RequestHash: "hash", CanvasID: "canvas", NodeID: "image", TaskID: "task", Status: "reserved", Kind: "image", ModelKey: "fixture::image", Resolution: "1024x1024", ImageReferenceSnapshot: "resource:original", Points: 8, APICostMicros: 400000}
			if tc.version == 58 {
				charge.MediaSkillProofHash = "legacy-skill-proof"
			}
			previousFingerprint := model.TeamGenerationChargeFingerprint(charge)
			if err := db.Create(&charge).Error; err != nil {
				t.Fatal(err)
			}
			if err := db.Create(&model.TeamPointAccount{TeamID: "team", Balance: 192}).Error; err != nil {
				t.Fatal(err)
			}
			if err := db.Create(&model.ImageSubmission{AttemptID: "attempt", TaskID: "task", UserID: "team", RequestCipher: "synthetic-cipher", SendCount: 2}).Error; err != nil {
				t.Fatal(err)
			}
			if tc.version == 44 {
				member := model.TeamMember{ID: "legacy-member", TeamID: "team", Login: "legacy", DisplayName: "旧成员", PasswordHash: "fixture-hash", Role: "editor", Active: true}
				if err := db.Create(&member).Error; err != nil {
					t.Fatal(err)
				}
				if err := db.Create(&model.TeamSession{SecretHash: "legacy-session", MemberID: member.ID}).Error; err != nil {
					t.Fatal(err)
				}
			}
			for _, statement := range tc.drop {
				if err := db.Exec(statement).Error; err != nil {
					t.Fatal(err)
				}
			}
			if err := db.Exec("DELETE FROM local_schema_migrations WHERE version >= ?", tc.version).Error; err != nil {
				t.Fatal(err)
			}
			var prior []localSchemaMigration
			if err := db.Order("version").Find(&prior).Error; err != nil {
				t.Fatal(err)
			}
			if err := db.Exec(fmt.Sprintf("CREATE TRIGGER fail_team_migration BEFORE INSERT ON local_schema_migrations WHEN NEW.version = %d BEGIN SELECT RAISE(ABORT, 'injected team migration failure'); END", tc.version)).Error; err != nil {
				t.Fatal(err)
			}
			if err := MigrateLocalSchema(db); err == nil || !strings.Contains(err.Error(), "injected team migration failure") {
				t.Fatalf("migration failure not injected: %v", err)
			}
			version, err := currentSchemaVersion(db)
			if err != nil || version != tc.version-1 {
				t.Fatalf("failed migration advanced ledger: version=%d err=%v", version, err)
			}
			var after []localSchemaMigration
			if err := db.Order("version").Find(&after).Error; err != nil || len(after) != len(prior) {
				t.Fatalf("historical ledger changed: %v", err)
			}
			for i := range prior {
				if after[i].Version != prior[i].Version || after[i].Name != prior[i].Name || !after[i].AppliedAt.Equal(prior[i].AppliedAt) {
					t.Fatal("historical migration record changed")
				}
			}
			columnTable := tc.columnTable
			if columnTable == "" {
				columnTable = "dxtv_team_generation_charges"
			}
			for _, column := range tc.columns {
				if db.Migrator().HasColumn(columnTable, column) {
					t.Fatalf("column %s survived failed migration", column)
				}
			}
			if tc.table != "" && db.Migrator().HasTable(tc.table) {
				t.Fatal("batch table survived failed migration")
			}
			for _, table := range tc.tables {
				if db.Migrator().HasTable(table) {
					t.Fatalf("table %s survived failed migration", table)
				}
			}
			var saved struct {
				Status, ImageReferenceKey string
				Points, APICostMicros     int64
			}
			if err := db.Table("dxtv_team_generation_charges").Select("status, image_reference_key, points, api_cost_micros").Where("id = ?", charge.ID).Scan(&saved).Error; err != nil || saved.Status != charge.Status || saved.ImageReferenceKey != "resource:original" || saved.Points != charge.Points || saved.APICostMicros != charge.APICostMicros {
				t.Fatalf("failed migration changed charge: %+v %v", saved, err)
			}
			var account model.TeamPointAccount
			if err := db.First(&account, "team_id = ?", "team").Error; err != nil || account.Balance != 192 {
				t.Fatalf("failed migration changed balance: %+v %v", account, err)
			}
			var submission struct {
				RequestCipher string
				SendCount     int
			}
			if err := db.Table("image_submissions").Select("request_cipher, send_count").Where("attempt_id = ?", "attempt").Scan(&submission).Error; err != nil || submission.RequestCipher != "synthetic-cipher" || submission.SendCount != 2 {
				t.Fatalf("failed migration changed frozen request: %+v %v", submission, err)
			}
			if err := db.Exec("DROP TRIGGER fail_team_migration").Error; err != nil {
				t.Fatal(err)
			}
			if err := MigrateLocalSchema(db); err != nil {
				t.Fatal(err)
			}
			if err := MigrateLocalSchema(db); err != nil {
				t.Fatal(err)
			}
			if err := RequireLocalSchema(db); err != nil {
				t.Fatal(err)
			}
			if tc.version == 57 || tc.version == 58 {
				var upgraded model.TeamGenerationCharge
				if err := db.First(&upgraded, "id = ?", charge.ID).Error; err != nil || upgraded.MediaSkillProofHash != charge.MediaSkillProofHash || upgraded.MediaCharacterProofHash != "" || model.TeamGenerationChargeFingerprint(upgraded) != previousFingerprint {
					t.Fatalf("legacy charge identity changed after migration: %+v %v", upgraded, err)
				}
			}
			if tc.version == 44 {
				var member model.TeamMember
				if err := db.First(&member, "id = ?", "legacy-member").Error; err != nil || member.TeamID != "team" || member.UserID != "" || member.Login != "legacy" || member.DisplayName != "旧成员" || member.PasswordHash != "fixture-hash" || member.Role != "editor" || !member.Active {
					t.Fatalf("legacy member changed: %+v %v", member, err)
				}
				var session model.TeamSession
				if err := db.First(&session, "secret_hash = ?", "legacy-session").Error; err != nil || session.MemberID != member.ID {
					t.Fatalf("legacy session changed: %+v %v", session, err)
				}
			}
			expectedReference := "resource:original"
			if tc.version == 38 {
				expectedReference = model.TeamImageReferenceSnapshot([]string{expectedReference})
			}
			if err := db.Table("dxtv_team_generation_charges").Select("status, image_reference_key, points, api_cost_micros").Where("id = ?", charge.ID).Scan(&saved).Error; err != nil || saved.Status != charge.Status || saved.ImageReferenceKey != expectedReference || saved.Points != charge.Points || saved.APICostMicros != charge.APICostMicros {
				t.Fatalf("migration retry changed charge: %+v %v", saved, err)
			}
			if err := db.First(&account, "team_id = ?", "team").Error; err != nil || account.Balance != 192 {
				t.Fatalf("migration retry changed balance: %+v %v", account, err)
			}
			expectedSendState := "uncertain"
			if tc.version >= 44 {
				expectedSendState = ""
			}
			var restored model.ImageSubmission
			if err := db.First(&restored, "attempt_id = ?", "attempt").Error; err != nil || restored.RequestCipher != "synthetic-cipher" || restored.SendCount != 2 || restored.TeamSendToken != "" || restored.TeamSendExpiresAt != nil || restored.TeamSendState != expectedSendState {
				t.Fatalf("migration retry changed frozen request or lost send evidence: %+v %v", restored, err)
			}
			if tc.version == 58 {
				charge.MediaCharacterProofHash = "fixture-character-proof"
				if err := db.Model(&charge).Select("MediaCharacterProofHash").Updates(&charge).Error; err != nil {
					t.Fatal(err)
				}
				var bound model.TeamGenerationCharge
				if err := db.First(&bound, "id = ?", charge.ID).Error; err != nil {
					t.Fatal(err)
				}
				if bound.MediaCharacterProofHash != charge.MediaCharacterProofHash || model.TeamGenerationChargeFingerprint(bound) != model.TeamGenerationChargeFingerprint(charge) {
					t.Fatal("character proof did not round-trip through the migrated charge")
				}
			}
		})
	}
}

func TestTeamAccountSchemaRejectsMissingStructures(t *testing.T) {
	for _, tc := range []struct {
		name       string
		statements []string
	}{
		{name: "account table", statements: []string{"DROP TABLE dxtv_team_users"}},
		{name: "session table", statements: []string{"DROP TABLE dxtv_team_user_sessions"}},
		{name: "unique login index", statements: []string{"DROP INDEX idx_dxtv_team_users_login"}},
		{name: "member account link", statements: []string{"DROP INDEX idx_dxtv_team_members_user_id", "ALTER TABLE dxtv_team_members DROP COLUMN user_id"}},
		{name: "text submission table", statements: []string{"DROP TABLE dxtv_team_text_submissions"}},
		{name: "text charge uniqueness", statements: []string{"DROP INDEX idx_dxtv_team_text_submissions_charge_id"}},
		{name: "team workflow run table", statements: []string{"DROP TABLE dxtv_team_canvas_workflow_runs"}},
		{name: "team workflow intent uniqueness", statements: []string{"DROP INDEX idx_dxtv_team_workflow_run_intent"}},
		{name: "team workflow step uniqueness", statements: []string{"DROP INDEX idx_dxtv_team_workflow_run_step"}},
		{name: "team workflow steps table", statements: []string{"DROP TABLE dxtv_team_canvas_workflow_run_steps"}},
		{name: "team workflow sequence uniqueness", statements: []string{"DROP INDEX idx_dxtv_team_wf_step_sequence"}},
		{name: "team workflow node uniqueness", statements: []string{"DROP INDEX idx_dxtv_team_wf_step_node"}},
		{name: "team workflow operation uniqueness", statements: []string{"DROP INDEX idx_dxtv_team_wf_step_operation"}},
		{name: "team assistant turn table", statements: []string{"DROP TABLE dxtv_team_assistant_turns"}},
		{name: "team assistant operation table", statements: []string{"DROP TABLE dxtv_team_assistant_operations"}},
		{name: "team assistant receipt table", statements: []string{"DROP TABLE dxtv_team_assistant_receipts"}},
		{name: "team assistant proposal table", statements: []string{"DROP TABLE dxtv_team_assistant_model_proposals"}},
		{name: "team assistant model call table", statements: []string{"DROP TABLE dxtv_team_assistant_model_calls"}},
		{name: "team assistant task uniqueness", statements: []string{"DROP INDEX idx_dxtv_team_assistant_model_calls_task_id"}},
		{name: "team assistant charge uniqueness", statements: []string{"DROP INDEX idx_dxtv_team_assistant_model_calls_charge_id"}},
		{name: "team assistant composite primary key", statements: []string{"ALTER TABLE dxtv_team_assistant_operations RENAME TO old_team_assistant_operations", "CREATE TABLE dxtv_team_assistant_operations AS SELECT * FROM old_team_assistant_operations", "DROP TABLE old_team_assistant_operations"}},
		{name: "team canvas import table", statements: []string{"DROP TABLE team_canvas_imports"}},
		{name: "team canvas import uniqueness", statements: []string{"DROP INDEX idx_team_canvas_import_operation"}},
		{name: "team canvas copy table", statements: []string{"DROP TABLE team_canvas_copy_receipts"}},
		{name: "team canvas copy operation uniqueness", statements: []string{"DROP INDEX idx_team_canvas_copy_operation"}},
		{name: "team canvas copy target uniqueness", statements: []string{"DROP INDEX idx_team_canvas_copy_target"}},
		{name: "team storyboard table", statements: []string{"DROP TABLE team_canvas_storyboard_runs"}},
		{name: "team storyboard operation uniqueness", statements: []string{"DROP INDEX idx_team_canvas_storyboard_operation"}},
		{name: "team storyboard charge uniqueness", statements: []string{"DROP INDEX idx_team_canvas_storyboard_charge"}},
		{name: "team storyboard task uniqueness", statements: []string{"DROP INDEX idx_team_canvas_storyboard_task"}},
		{name: "team upscale table", statements: []string{"DROP TABLE dxtv_team_upscale_submissions"}},
		{name: "team upscale charge uniqueness", statements: []string{"DROP INDEX idx_dxtv_team_upscale_submissions_charge_id"}},
		{name: "team transcription quote table", statements: []string{"DROP TABLE team_transcription_quotes"}},
		{name: "team transcription submission table", statements: []string{"DROP TABLE team_transcription_submissions"}},
		{name: "team transcription operation uniqueness", statements: []string{"DROP INDEX idx_team_transcription_operation"}},
		{name: "team transcription quote uniqueness", statements: []string{"DROP INDEX idx_team_transcription_submissions_quote_id"}},
		{name: "team transcription charge uniqueness", statements: []string{"DROP INDEX idx_team_transcription_submissions_charge_id"}},
		{name: "art critique runs table", statements: []string{"DROP TABLE dxtv_team_art_critique_runs"}},
		{name: "art critique stages table", statements: []string{"DROP TABLE dxtv_team_art_critique_stages"}},
		{name: "art critique run identity", statements: []string{"DROP INDEX idx_art_run_identity"}},
		{name: "art critique stage operation", statements: []string{"DROP INDEX idx_art_stage_operation"}},
		{name: "art critique stage identity", statements: []string{"DROP INDEX idx_art_run_stage"}},
		{name: "art critique stage charge", statements: []string{"DROP INDEX idx_art_stage_charge"}},
		{name: "art critique stage task", statements: []string{"DROP INDEX idx_art_stage_task"}},
		{name: "art critique run primary key", statements: []string{"ALTER TABLE dxtv_team_art_critique_runs RENAME TO old_art_critique_runs", "CREATE TABLE dxtv_team_art_critique_runs AS SELECT * FROM old_art_critique_runs", "DROP TABLE old_art_critique_runs"}},
		{name: "art critique stage partial index", statements: []string{"DROP INDEX idx_art_stage_operation", "CREATE UNIQUE INDEX idx_art_stage_operation ON dxtv_team_art_critique_stages(team_id, operation_id) WHERE operation_id <> ''"}},
		{name: "art critique stage index order", statements: []string{"DROP INDEX idx_art_run_stage", "CREATE UNIQUE INDEX idx_art_run_stage ON dxtv_team_art_critique_stages(name, run_id)"}},
		{name: "team media skill proof", statements: []string{"ALTER TABLE dxtv_team_generation_charges DROP COLUMN media_skill_proof_hash"}},
		{name: "team media character proof", statements: []string{"ALTER TABLE dxtv_team_generation_charges DROP COLUMN media_character_proof_hash"}},
		{name: "team skill grant table", statements: []string{"DROP TABLE team_skill_grants"}},
		{name: "team skill grant scope", statements: []string{"DROP INDEX idx_team_skill_grant_scope"}},
		{name: "team skill grant active index", statements: []string{"DROP INDEX idx_team_skill_grant_active"}},
		{name: "team skill grant partial scope", statements: []string{"DROP INDEX idx_team_skill_grant_scope", "CREATE UNIQUE INDEX idx_team_skill_grant_scope ON team_skill_grants(team_id, member_id, skill_id) WHERE active = 1"}},
		{name: "team skill grant scope order", statements: []string{"DROP INDEX idx_team_skill_grant_scope", "CREATE UNIQUE INDEX idx_team_skill_grant_scope ON team_skill_grants(member_id, team_id, skill_id)"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "team-account-schema.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
			if err != nil {
				t.Fatal(err)
			}
			connection, err := db.DB()
			if err != nil {
				t.Fatal(err)
			}
			t.Cleanup(func() { _ = connection.Close() })
			if err := MigrateLocalSchema(db); err != nil {
				t.Fatal(err)
			}
			for _, statement := range tc.statements {
				if err := db.Exec(statement).Error; err != nil {
					t.Fatal(err)
				}
			}
			if err := RequireLocalSchema(db); err == nil {
				t.Fatal("incomplete account schema was accepted")
			}
			status, err := ReadSchemaStatus(db)
			if err != nil || status.Ready {
				t.Fatalf("incomplete account schema is ready: %+v %v", status, err)
			}
		})
	}
}

func TestTeamAssistantAndImportMigrationsEnforceOperationIdentity(t *testing.T) {
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "team-assistant-identity.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	for _, record := range []any{
		&model.TeamAssistantTurn{ID: "turn", TeamID: "team", MemberID: "member", CanvasID: "canvas", Permission: "edit", State: "active"},
		&model.TeamAssistantOperation{TurnID: "turn", OperationID: "operation", Operation: "edit", PayloadHash: "hash"},
		&model.TeamAssistantReceipt{TurnID: "turn", OperationID: "operation", Operation: "edit", PayloadHash: "hash", ResultJSON: "{}"},
		&model.TeamAssistantModelProposal{TurnID: "turn", CallID: "call", ModelKey: "model", PromptHash: "hash", InputFingerprint: "input", RequestFingerprint: "request", TargetFingerprint: "target", HeaderFingerprint: "header", State: "confirmed"},
	} {
		if err := db.Create(record).Error; err != nil {
			t.Fatal(err)
		}
		if err := db.Create(record).Error; err == nil {
			t.Fatalf("duplicate assistant identity accepted for %T", record)
		}
	}
	call := model.TeamAssistantModelCall{TurnID: "turn", CallID: "call", TeamID: "team", MemberID: "member", CanvasID: "canvas", SessionHash: "hash", TaskID: "task", ChargeID: "charge", State: "reserved"}
	if err := db.Create(&call).Error; err != nil {
		t.Fatal(err)
	}
	duplicateCall := call
	duplicateCall.TaskID, duplicateCall.ChargeID = "other-task", "other-charge"
	if err := db.Create(&duplicateCall).Error; err == nil {
		t.Fatal("duplicate call identity accepted")
	}
	duplicateTask := call
	duplicateTask.CallID, duplicateTask.ChargeID = "other-call", "other-charge"
	if err := db.Create(&duplicateTask).Error; err == nil {
		t.Fatal("duplicate task accepted")
	}
	duplicateCharge := call
	duplicateCharge.CallID, duplicateCharge.TaskID = "other-call", "other-task"
	if err := db.Create(&duplicateCharge).Error; err == nil {
		t.Fatal("duplicate charge accepted")
	}
	operation := model.TeamCanvasImport{ID: "import-one", TeamID: "team", MemberID: "member", OperationID: "import-operation", ContentHash: "hash", Status: "staging", ResultJSON: "{}", StagingJSON: "{}"}
	if err := db.Create(&operation).Error; err != nil {
		t.Fatal(err)
	}
	duplicateImport := operation
	duplicateImport.ID = "import-two"
	if err := db.Create(&duplicateImport).Error; err == nil {
		t.Fatal("duplicate team import operation accepted")
	}
	otherMember := operation
	otherMember.ID, otherMember.MemberID = "import-three", "other-member"
	if err := db.Create(&otherMember).Error; err != nil {
		t.Fatalf("different member import rejected: %v", err)
	}
	copyReceipt := model.TeamCanvasCopyReceipt{ID: "copy-one", TeamID: "team", MemberID: "member", OperationID: "copy-operation", RequestHash: "hash", SourceCanvasID: "source", TargetCanvasID: "target", ResultJSON: "{}"}
	if err := db.Create(&copyReceipt).Error; err != nil {
		t.Fatal(err)
	}
	duplicateCopy := copyReceipt
	duplicateCopy.ID, duplicateCopy.TargetCanvasID = "copy-two", "other-target"
	if err := db.Create(&duplicateCopy).Error; err == nil {
		t.Fatal("duplicate team copy operation accepted")
	}
	duplicateTarget := copyReceipt
	duplicateTarget.ID, duplicateTarget.OperationID = "copy-three", "other-operation"
	if err := db.Create(&duplicateTarget).Error; err == nil {
		t.Fatal("duplicate target canvas accepted")
	}
	storyboard := model.TeamCanvasStoryboardRun{ID: "storyboard-one", TeamID: "team", MemberID: "member", OperationID: "storyboard-operation", CanvasID: "canvas", NodeID: "node", CanvasRevision: 1, ContextHash: "context", RowsHash: "rows", ChargeID: "storyboard-charge", TaskID: "storyboard-task"}
	if err := db.Create(&storyboard).Error; err != nil {
		t.Fatal(err)
	}
	duplicateStoryboard := storyboard
	duplicateStoryboard.ID, duplicateStoryboard.MemberID, duplicateStoryboard.TaskID, duplicateStoryboard.ChargeID = "storyboard-two", "other-member", "task-two", "charge-two"
	if err := db.Create(&duplicateStoryboard).Error; err == nil {
		t.Fatal("duplicate storyboard operation accepted")
	}
	duplicateStoryboard = storyboard
	duplicateStoryboard.ID, duplicateStoryboard.OperationID, duplicateStoryboard.ChargeID = "storyboard-three", "operation-three", "charge-three"
	if err := db.Create(&duplicateStoryboard).Error; err == nil {
		t.Fatal("duplicate storyboard task accepted")
	}
	duplicateStoryboard = storyboard
	duplicateStoryboard.ID, duplicateStoryboard.OperationID, duplicateStoryboard.TaskID = "storyboard-four", "operation-four", "task-four"
	if err := db.Create(&duplicateStoryboard).Error; err == nil {
		t.Fatal("duplicate storyboard charge accepted")
	}
	otherTeam := storyboard
	otherTeam.ID, otherTeam.TeamID, otherTeam.TaskID, otherTeam.ChargeID = "storyboard-five", "other-team", "task-five", "charge-five"
	if err := db.Create(&otherTeam).Error; err != nil {
		t.Fatalf("different team storyboard operation rejected: %v", err)
	}
	upscale := model.TeamUpscaleSubmission{TaskID: "upscale-task", ChargeID: "upscale-charge", TeamID: "team", MemberID: "member", CanvasID: "canvas"}
	if err := db.Create(&upscale).Error; err != nil {
		t.Fatal(err)
	}
	duplicateUpscale := upscale
	duplicateUpscale.ChargeID = "another-charge"
	if err := db.Create(&duplicateUpscale).Error; err == nil {
		t.Fatal("duplicate upscale task accepted")
	}
	duplicateUpscale = upscale
	duplicateUpscale.TaskID = "another-task"
	if err := db.Create(&duplicateUpscale).Error; err == nil {
		t.Fatal("duplicate upscale charge accepted")
	}
	transcription := model.TeamTranscriptionSubmission{TaskID: "transcription-task", ChargeID: "transcription-charge", QuoteID: "transcription-quote", TeamID: "team", MemberID: "member", OperationID: "operation", CanvasID: "canvas", NodeID: "node"}
	if err := db.Create(&transcription).Error; err != nil {
		t.Fatal(err)
	}
	for _, duplicate := range []model.TeamTranscriptionSubmission{
		func() model.TeamTranscriptionSubmission {
			value := transcription
			value.ChargeID, value.QuoteID, value.OperationID = "other-charge", "other-quote", "other-operation"
			return value
		}(),
		func() model.TeamTranscriptionSubmission {
			value := transcription
			value.TaskID, value.QuoteID, value.OperationID = "other-task", "other-quote", "other-operation"
			return value
		}(),
		func() model.TeamTranscriptionSubmission {
			value := transcription
			value.TaskID, value.ChargeID, value.OperationID = "other-task", "other-charge", "other-operation"
			return value
		}(),
		func() model.TeamTranscriptionSubmission {
			value := transcription
			value.TaskID, value.ChargeID, value.QuoteID = "other-task", "other-charge", "other-quote"
			return value
		}(),
	} {
		if err := db.Create(&duplicate).Error; err == nil {
			t.Fatal("duplicate transcription task, charge, quote or operation accepted")
		}
	}
	grant := model.TeamSkillGrant{ID: "grant", TeamID: "team", MemberID: "member", SkillID: "skill", VersionID: "version", ContentHash: "hash", Revision: 1, Active: true, UpdatedBy: "admin"}
	if err := db.Create(&grant).Error; err != nil {
		t.Fatal(err)
	}
	duplicateGrant := grant
	duplicateGrant.ID, duplicateGrant.Active = "grant-duplicate", false
	if err := db.Create(&duplicateGrant).Error; err == nil {
		t.Fatal("revoked duplicate grant accepted")
	}
	otherGrant := grant
	otherGrant.ID, otherGrant.MemberID = "other-member-grant", "other-member"
	if err := db.Create(&otherGrant).Error; err != nil {
		t.Fatalf("different member grant rejected: %v", err)
	}
	run := artcritique.Run{ID: "run", TeamID: "team", ClientRunID: "intent", MemberID: "member", CanvasID: "canvas", NodeID: "node"}
	if err := db.Create(&run).Error; err != nil {
		t.Fatal(err)
	}
	duplicateRun := run
	duplicateRun.ID = "other-run"
	if err := db.Create(&duplicateRun).Error; err == nil {
		t.Fatal("duplicate art critique run identity accepted")
	}
	stage := artcritique.Stage{ID: "stage", TeamID: "team", MemberID: "member", RunID: "run", Name: "analysis", OperationID: "operation", ChargeID: "art-charge", TaskID: "art-task"}
	if err := db.Create(&stage).Error; err != nil {
		t.Fatal(err)
	}
	for _, duplicate := range []artcritique.Stage{
		func() artcritique.Stage {
			value := stage
			value.ID, value.RunID, value.Name, value.ChargeID, value.TaskID = "op-duplicate", "other-run", "other", "other-charge", "other-task"
			return value
		}(),
		func() artcritique.Stage {
			value := stage
			value.ID, value.OperationID, value.ChargeID, value.TaskID = "stage-duplicate", "other-op", "other-charge", "other-task"
			return value
		}(),
		func() artcritique.Stage {
			value := stage
			value.ID, value.RunID, value.Name, value.OperationID, value.TaskID = "charge-duplicate", "other-run", "other", "other-op", "other-task"
			return value
		}(),
		func() artcritique.Stage {
			value := stage
			value.ID, value.RunID, value.Name, value.OperationID, value.ChargeID = "task-duplicate", "other-run", "other", "other-op", "other-charge"
			return value
		}(),
	} {
		if err := db.Create(&duplicate).Error; err == nil {
			t.Fatal("duplicate art critique operation, stage, charge or task accepted")
		}
	}
}

func TestTeamAdvancedAudioMigrationPreservesOldCharges(t *testing.T) {
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "audio-options-upgrade.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	charge := model.TeamGenerationCharge{ID: "old-audio", TeamID: "team", MemberID: "member", OperationID: "operation", RequestHash: "hash", CanvasID: "canvas", NodeID: "audio", TaskID: "task", Status: "reserved", Kind: "audio", ModelKey: "channel::speech", Resolution: "", AudioVoice: "alloy", AudioFormat: "mp3", Points: 3, APICostMicros: 600}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	for _, statement := range []string{"ALTER TABLE dxtv_team_generation_charges DROP COLUMN audio_speed", "ALTER TABLE dxtv_team_generation_charges DROP COLUMN audio_pitch", "ALTER TABLE dxtv_team_generation_charges DROP COLUMN audio_volume", "DELETE FROM local_schema_migrations WHERE version >= 42"} {
		if err := db.Exec(statement).Error; err != nil {
			t.Fatal(err)
		}
	}
	if err := RequireLocalSchema(db); err == nil {
		t.Fatal("missing audio snapshot columns accepted as ready")
	}
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	var saved model.TeamGenerationCharge
	if err := db.First(&saved, "id = ?", charge.ID).Error; err != nil || saved.AudioSpeed != "" || saved.AudioPitch != "" || saved.AudioVolume != "" || saved.Status != "reserved" || saved.Points != 3 || saved.APICostMicros != 600 {
		t.Fatalf("old audio charge changed during migration: %+v %v", saved, err)
	}
	if err := RequireLocalSchema(db); err != nil {
		t.Fatal(err)
	}
}

func TestTeamBatchMigrationPreservesOldChargesAndRequiresUniqueReceipt(t *testing.T) {
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "batch-upgrade.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	charge := model.TeamGenerationCharge{ID: "old-image", TeamID: "team", MemberID: "member", OperationID: "operation", RequestHash: "hash", CanvasID: "canvas", NodeID: "image", TaskID: "task", Status: "settled", Kind: "image", ModelKey: "channel::image", Resolution: "1024x1024", Quality: "standard", Points: 8, APICostMicros: 400000}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Exec("DROP TABLE dxtv_team_generation_batches").Error; err != nil {
		t.Fatal(err)
	}
	if err := RequireLocalSchema(db); err == nil {
		t.Fatal("missing batch receipt table accepted as ready")
	}
	if err := db.Exec("DELETE FROM local_schema_migrations WHERE version >= 41").Error; err != nil {
		t.Fatal(err)
	}
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	var saved model.TeamGenerationCharge
	if err := db.First(&saved, "id = ?", charge.ID).Error; err != nil || saved.Status != "settled" || saved.Points != 8 || saved.APICostMicros != 400000 {
		t.Fatalf("old charge changed during batch migration: %+v %v", saved, err)
	}
	receipt := model.TeamGenerationBatch{ID: "batch-one", TeamID: "team", MemberID: "member", OperationID: "batch-operation", RequestHash: "hash", CanvasID: "canvas", Points: 8, ChargeIDs: `["old-image"]`}
	if err := db.Create(&receipt).Error; err != nil {
		t.Fatal(err)
	}
	receipt.ID = "batch-two"
	if err := db.Create(&receipt).Error; err == nil {
		t.Fatal("duplicate team batch operation accepted")
	}
	if err := RequireLocalSchema(db); err != nil {
		t.Fatal(err)
	}
}

func TestTeamImageAdvancedMigrationPreservesOldCharges(t *testing.T) {
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "image-advanced-upgrade.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	charge := model.TeamGenerationCharge{ID: "old-image", TeamID: "team", MemberID: "member", OperationID: "operation", RequestHash: "hash", CanvasID: "canvas", NodeID: "image", TaskID: "task", Status: "settled", Kind: "image", ModelKey: "channel::image", Resolution: "1024x1024", Quality: "medium", Points: 8, APICostMicros: 400000, MediaReferenceSnapshot: (model.TeamMediaReferences{Images: []model.TeamMediaReference{{StorageKey: "resource:source"}}}).Snapshot()}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	for _, statement := range []string{"ALTER TABLE dxtv_team_generation_charges DROP COLUMN has_mask", "ALTER TABLE dxtv_team_generation_charges DROP COLUMN transparent_background", "DELETE FROM local_schema_migrations WHERE version >= 40"} {
		if err := db.Exec(statement).Error; err != nil {
			t.Fatal(err)
		}
	}
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	var saved model.TeamGenerationCharge
	if err := db.First(&saved, "id = ?", charge.ID).Error; err != nil || saved.HasMask || saved.TransparentBackground || saved.MediaReferenceSnapshot != charge.MediaReferenceSnapshot || saved.Points != charge.Points || saved.APICostMicros != charge.APICostMicros || saved.Status != charge.Status {
		t.Fatalf("old image charge changed during advanced option migration: %+v %v", saved, err)
	}
	if err := RequireLocalSchema(db); err != nil {
		t.Fatal(err)
	}
}

func TestTeamMediaReferenceMigrationPreservesOldCharges(t *testing.T) {
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "media-reference-upgrade.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	charge := model.TeamGenerationCharge{ID: "old-sound", TeamID: "team", MemberID: "member", OperationID: "operation", RequestHash: "hash", CanvasID: "canvas", NodeID: "video", TaskID: "task", Status: "settled", Kind: "video", ModelKey: "channel::video", Resolution: "720p", GenerateAudio: true, Points: 135, APICostMicros: 2750000, RateRevision: 2}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	for _, statement := range []string{"ALTER TABLE dxtv_team_generation_charges DROP COLUMN media_reference_snapshot", "DELETE FROM local_schema_migrations WHERE version >= 39"} {
		if err := db.Exec(statement).Error; err != nil {
			t.Fatal(err)
		}
	}
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	var saved model.TeamGenerationCharge
	if err := db.First(&saved, "id = ?", charge.ID).Error; err != nil || saved.MediaReferenceSnapshot != "" || !saved.GenerateAudio || saved.Points != charge.Points || saved.APICostMicros != charge.APICostMicros || saved.RateRevision != charge.RateRevision || saved.Status != charge.Status {
		t.Fatalf("old charge changed during media snapshot migration: %+v %v", saved, err)
	}
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err := RequireLocalSchema(db); err != nil {
		t.Fatal(err)
	}
}

func TestTeamImageReferenceSnapshotMigrationPreservesSingleImage(t *testing.T) {
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "image-snapshot-upgrade.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	charge := model.TeamGenerationCharge{ID: "single-image", TeamID: "team", MemberID: "member", OperationID: "operation", RequestHash: "hash", CanvasID: "canvas", NodeID: "image", TaskID: "task", Status: "reserved", Kind: "image", ModelKey: "channel::image", Resolution: "1024x1024", Quality: "standard", ImageReferenceSnapshot: "resource:source", Points: 8, APICostMicros: 400000}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Exec("DELETE FROM local_schema_migrations WHERE version >= 38").Error; err != nil {
		t.Fatal(err)
	}
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	var saved model.TeamGenerationCharge
	if err := db.First(&saved, "id = ?", charge.ID).Error; err != nil || saved.ImageReferenceSnapshot != model.TeamImageReferenceSnapshot([]string{"resource:source"}) || model.TeamImageReferenceCount(saved.ImageReferenceSnapshot) != 1 || saved.Points != 8 || saved.APICostMicros != 400000 || saved.Status != "reserved" {
		t.Fatalf("single-reference record changed: %+v %v", saved, err)
	}
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err := RequireLocalSchema(db); err != nil {
		t.Fatal(err)
	}
}

func TestTeamVideoAudioMigrationPreservesOldCharges(t *testing.T) {
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "audio-video-charge-upgrade.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	charge := model.TeamGenerationCharge{ID: "old-video", TeamID: "team", MemberID: "member", OperationID: "operation", RequestHash: "hash", CanvasID: "canvas", NodeID: "video", TaskID: "task", Status: "settled", Kind: "video", ModelKey: "channel::video", Resolution: "720p", Points: 405}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	for _, statement := range []string{"ALTER TABLE dxtv_team_generation_charges DROP COLUMN generate_audio", "DELETE FROM local_schema_migrations WHERE version >= 37"} {
		if err := db.Exec(statement).Error; err != nil {
			t.Fatal(err)
		}
	}
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	var saved model.TeamGenerationCharge
	if err := db.First(&saved, "id = ?", charge.ID).Error; err != nil || saved.GenerateAudio || saved.Points != 405 || saved.Status != "settled" {
		t.Fatalf("old video charge changed during migration: %+v %v", saved, err)
	}
	if err := RequireLocalSchema(db); err != nil {
		t.Fatal(err)
	}
}

func TestTeamImageReferenceMigrationPreservesOldCharges(t *testing.T) {
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "reference-charge-upgrade.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	charge := model.TeamGenerationCharge{ID: "old-image", TeamID: "team", MemberID: "member", OperationID: "operation", RequestHash: "hash", CanvasID: "canvas", NodeID: "image", TaskID: "task", Status: "settled", Kind: "image", ModelKey: "channel::image", Resolution: "1024x1024", Quality: "standard", Points: 8}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	for _, statement := range []string{"ALTER TABLE dxtv_team_generation_charges DROP COLUMN image_reference_key", "DELETE FROM local_schema_migrations WHERE version >= 36"} {
		if err := db.Exec(statement).Error; err != nil {
			t.Fatal(err)
		}
	}
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	var saved model.TeamGenerationCharge
	if err := db.First(&saved, "id = ?", charge.ID).Error; err != nil || saved.ImageReferenceSnapshot != "" || saved.Points != 8 || saved.Status != "settled" {
		t.Fatalf("old image charge changed during migration: %+v %v", saved, err)
	}
	if err := RequireLocalSchema(db); err != nil {
		t.Fatal(err)
	}
}

func TestTeamVideoAspectMigrationPreservesOldCharges(t *testing.T) {
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "aspect-charge-upgrade.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	charge := model.TeamGenerationCharge{ID: "old-charge", TeamID: "team", MemberID: "member", OperationID: "operation", RequestHash: "hash", CanvasID: "canvas", NodeID: "video", TaskID: "task", Status: "settled", ModelKey: "channel::video", Resolution: "720p", DurationMs: 15000, Points: 405}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	for _, statement := range []string{"ALTER TABLE dxtv_team_generation_charges DROP COLUMN aspect_ratio", "DELETE FROM local_schema_migrations WHERE version >= 35"} {
		if err := db.Exec(statement).Error; err != nil {
			t.Fatal(err)
		}
	}
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	var saved model.TeamGenerationCharge
	if err := db.First(&saved, "id = ?", charge.ID).Error; err != nil || saved.AspectRatio != "" || saved.Resolution != "720p" || saved.Points != 405 || saved.Status != "settled" {
		t.Fatalf("old charge changed during migration: %+v %v", saved, err)
	}
	if err := db.Model(&saved).Update("aspect_ratio", "9:16").Error; err != nil {
		t.Fatal(err)
	}
	if err := db.First(&saved, "id = ?", charge.ID).Error; err != nil || saved.AspectRatio != "9:16" {
		t.Fatalf("new aspect ratio was not saved: %+v %v", saved, err)
	}
	if err := RequireLocalSchema(db); err != nil {
		t.Fatal(err)
	}
}

func TestTeamAudioChargeMigrationPreservesExistingImageCharges(t *testing.T) {
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "audio-charge-upgrade.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	charge := model.TeamGenerationCharge{ID: "charge", TeamID: "team", MemberID: "member", OperationID: "operation", RequestHash: "hash", CanvasID: "canvas", NodeID: "image", TaskID: "task", Status: "reserved", Kind: "image", ModelKey: "channel::image", Resolution: "1024x1024", Quality: "standard", Points: 8}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	for _, statement := range []string{"ALTER TABLE dxtv_team_generation_charges DROP COLUMN audio_voice", "ALTER TABLE dxtv_team_generation_charges DROP COLUMN audio_format", "ALTER TABLE dxtv_team_generation_charges DROP COLUMN text_characters", "ALTER TABLE dxtv_team_generation_charges DROP COLUMN points_per_thousand", "ALTER TABLE dxtv_team_generation_charges DROP COLUMN api_cost_micros_per_thousand", "DELETE FROM local_schema_migrations WHERE version >= 34"} {
		if err := db.Exec(statement).Error; err != nil {
			t.Fatal(err)
		}
	}
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	var saved model.TeamGenerationCharge
	if err := db.First(&saved, "id = ?", charge.ID).Error; err != nil || saved.Kind != "image" || saved.Quality != "standard" || saved.Points != 8 || saved.TextCharacters != 0 {
		t.Fatalf("image charge changed during migration: %+v %v", saved, err)
	}
	if err := RequireLocalSchema(db); err != nil {
		t.Fatal(err)
	}
}

func TestTeamImageChargeMigrationPreservesExistingVideoCharges(t *testing.T) {
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "image-charge-upgrade.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	charge := model.TeamGenerationCharge{ID: "charge", TeamID: "team", MemberID: "member", OperationID: "operation", RequestHash: "hash", CanvasID: "canvas", NodeID: "video", TaskID: "task", Status: "reserved", ModelKey: "channel::video", Resolution: "720p", DurationMs: 15000, Points: 405}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	for _, statement := range []string{"ALTER TABLE dxtv_team_generation_charges DROP COLUMN quality", "ALTER TABLE dxtv_team_generation_charges DROP COLUMN kind", "DELETE FROM local_schema_migrations WHERE version >= 33"} {
		if err := db.Exec(statement).Error; err != nil {
			t.Fatal(err)
		}
	}
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	var saved model.TeamGenerationCharge
	if err := db.First(&saved, "id = ?", charge.ID).Error; err != nil || saved.Kind != "video" || saved.Quality != "" || saved.Points != 405 || saved.DurationMs != 15000 {
		t.Fatalf("video charge changed during migration: %+v %v", saved, err)
	}
	if err := RequireLocalSchema(db); err != nil {
		t.Fatal(err)
	}
}

func TestTeamPointLimitMigrationPreservesExistingTeamData(t *testing.T) {
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "limit-upgrade.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.TeamPointAccount{TeamID: "team", Balance: 405}).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Migrator().DropTable(&model.TeamMemberPointLimit{}); err != nil {
		t.Fatal(err)
	}
	if err := db.Exec("DELETE FROM local_schema_migrations WHERE version >= 32").Error; err != nil {
		t.Fatal(err)
	}
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err := RequireLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	var account model.TeamPointAccount
	if err := db.First(&account, "team_id = ?", "team").Error; err != nil || account.Balance != 405 {
		t.Fatalf("account changed: %+v %v", account, err)
	}
	if err := db.Migrator().DropTable(&model.TeamMemberPointLimit{}); err != nil {
		t.Fatal(err)
	}
	if err := RequireLocalSchema(db); err == nil {
		t.Fatal("missing member limit table accepted")
	}
}

func TestTeamChargeMigrationPreservesAccountsAndRequiresIndexes(t *testing.T) {
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "charge-upgrade.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.TeamPointAccount{TeamID: "team", Balance: 195}).Error; err != nil {
		t.Fatal(err)
	}
	var before []localSchemaMigration
	if err := db.Where("version <= 30").Order("version").Find(&before).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Migrator().DropTable(&model.TeamGenerationCharge{}); err != nil {
		t.Fatal(err)
	}
	if err := db.Exec("DELETE FROM local_schema_migrations WHERE version >= 31").Error; err != nil {
		t.Fatal(err)
	}
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err := RequireLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	var account model.TeamPointAccount
	if err := db.First(&account, "team_id = ?", "team").Error; err != nil || account.Balance != 195 {
		t.Fatalf("account changed: %+v %v", account, err)
	}
	var after []localSchemaMigration
	if err := db.Where("version <= 30").Order("version").Find(&after).Error; err != nil || len(before) != len(after) {
		t.Fatalf("historical ledger changed: %v", err)
	}
	for i := range before {
		if before[i].Version != after[i].Version || before[i].Name != after[i].Name || !before[i].AppliedAt.Equal(after[i].AppliedAt) {
			t.Fatal("historical migration changed")
		}
	}
	if err := db.Migrator().DropIndex(&model.TeamGenerationCharge{}, "idx_dxtv_team_generation_op"); err != nil {
		t.Fatal(err)
	}
	if err := RequireLocalSchema(db); err == nil {
		t.Fatal("missing charge operation uniqueness accepted")
	}
}

func TestTeamMigrationPreservesWorkspaceAndRequiresIdentityConstraints(t *testing.T) {
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "team-upgrade.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := db.Exec("CREATE TABLE teams (id TEXT PRIMARY KEY, legacy_note TEXT); INSERT INTO teams VALUES ('legacy', 'keep')").Error; err != nil {
		t.Fatal(err)
	}
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Workspace{ID: "owner", Name: "保留的工作区"}).Error; err != nil {
		t.Fatal(err)
	}
	var before []localSchemaMigration
	if err := db.Where("version < 30").Order("version").Find(&before).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Migrator().DropTable(&model.TeamMemberPointLimit{}, &model.TeamGenerationCharge{}, &model.TeamPointEvent{}, &model.TeamPointAccount{}, &model.TeamGroupMember{}, &model.TeamGroup{}, &model.TeamSession{}, &model.TeamInvitation{}, &model.TeamMember{}, &model.Team{}); err != nil {
		t.Fatal(err)
	}
	if err := db.Exec("DELETE FROM local_schema_migrations WHERE version >= 30").Error; err != nil {
		t.Fatal(err)
	}
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err := RequireLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	var legacy string
	if err := db.Raw("SELECT legacy_note FROM teams WHERE id = ?", "legacy").Scan(&legacy).Error; err != nil || legacy != "keep" {
		t.Fatalf("legacy team data changed: %q %v", legacy, err)
	}
	var workspace model.Workspace
	if err := db.First(&workspace, "id = ?", "owner").Error; err != nil || workspace.Name != "保留的工作区" {
		t.Fatalf("workspace changed: %+v %v", workspace, err)
	}
	var after []localSchemaMigration
	if err := db.Where("version < 30").Order("version").Find(&after).Error; err != nil {
		t.Fatal(err)
	}
	if len(after) != len(before) {
		t.Fatal("historical migration count changed")
	}
	for i := range before {
		if before[i].Version != after[i].Version || before[i].Name != after[i].Name || !before[i].AppliedAt.Equal(after[i].AppliedAt) {
			t.Fatal("historical migration changed")
		}
	}
	if err := db.Migrator().DropIndex(&model.TeamMember{}, "idx_dxtv_team_member_login"); err != nil {
		t.Fatal(err)
	}
	if err := RequireLocalSchema(db); err == nil {
		t.Fatal("missing team login uniqueness accepted")
	}
}
