package database

import (
	"path/filepath"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"
)

func TestLegacyUnregisteredTeamMediaMigrationEvidence(t *testing.T) {
	db, err := Open(Config{Driver: "sqlite", DSN: filepath.Join(t.TempDir(), "legacy.db")})
	if err != nil {
		t.Fatal(err)
	}
	conn, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = conn.Close() })
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		name, kind, state, extra, want string
	}{
		{"image-unknown", "image", "submission_unknown", "", "uncertain"},
		{"audio-accepted", "audio", "accepted", "", "uncertain"},
		{"video-prior-unknown", "video", "not_sent", "prior", "uncertain"},
		{"image-receipt", "image", "rejected_no_job", "receipt", "uncertain"},
		{"audio-missing-route", "audio", "", "started", "uncertain"},
		{"video-orphan-receipt", "video", "", "orphan-receipt", "uncertain"},
		{"video-not-started", "video", "", "queued", ""},
		{"image-preflight-unsent", "image", "rejected_no_job", "preflight", ""},
		{"image-frozen-unsent", "image", "submission_unknown", "frozen", ""},
		{"image-frozen-receipt", "image", "not_sent", "frozen-receipt", "uncertain"},
		{"audio-frozen-prior", "audio", "not_sent", "frozen-prior", "uncertain"},
		{"image-frozen-upload", "image", "submission_unknown", "frozen-upload", ""},
		{"image-frozen-nested-create", "image", "not_sent", "frozen-nested-create", "uncertain"},
		{"video-frozen-old-round", "video", "not_sent", "frozen-old-round", ""},
		{"audio-personal", "audio", "submission_unknown", "personal", ""},
		{"video-old-round", "video", "not_sent", "old-round", ""},
	} {
		now := time.Now().Add(-time.Minute)
		task := model.Task{ID: tc.name + "-task", UserID: "team", Type: "canvas_" + tc.kind, Status: model.TaskStatusFailed, StartedAt: &now, Attempts: 1}
		if tc.extra == "queued" || tc.extra == "orphan-receipt" {
			task.Status, task.StartedAt, task.Attempts = model.TaskStatusQueued, nil, 0
		}
		if tc.extra == "preflight" {
			task.Stage, task.ErrorCode = "请求尚未提交", "request_not_sent"
		}
		if tc.extra == "old-round" || tc.extra == "frozen-old-round" {
			task.RouteRun = 1
		}
		if err := db.Create(&task).Error; err != nil {
			t.Fatal(err)
		}
		charge := model.TeamGenerationCharge{ID: tc.name + "-charge", TeamID: task.UserID, TaskID: task.ID, OperationID: tc.name, RouteRun: task.RouteRun, Status: "reserved", Kind: tc.kind}
		if tc.extra != "personal" {
			if err := db.Create(&charge).Error; err != nil {
				t.Fatal(err)
			}
		}
		attemptID := tc.name + "-attempt"
		if tc.state != "" {
			attempt := model.RouteAttempt{ID: attemptID, TaskID: task.ID, RouteRun: task.RouteRun, AttemptNumber: 1, DispatchState: tc.state, StartedAt: now}
			if tc.extra == "prior" || tc.extra == "frozen-prior" {
				attempt.AttemptNumber = 2
			}
			if err := db.Create(&attempt).Error; err != nil {
				t.Fatal(err)
			}
		}
		if tc.extra == "prior" || tc.extra == "old-round" || tc.extra == "frozen-prior" || tc.extra == "frozen-old-round" {
			previous := model.RouteAttempt{ID: tc.name + "-previous", TaskID: task.ID, RouteRun: task.RouteRun, AttemptNumber: 1, DispatchState: "submission_unknown", StartedAt: now.Add(-time.Minute)}
			if tc.extra == "old-round" || tc.extra == "frozen-old-round" {
				previous.RouteRun = 0
			}
			if err := db.Create(&previous).Error; err != nil {
				t.Fatal(err)
			}
			if tc.extra == "frozen-prior" {
				if err := db.Create(&model.ImageSubmission{AttemptID: previous.ID, TaskID: task.ID, UserID: task.UserID, RequestCipher: "previous-cipher"}).Error; err != nil {
					t.Fatal(err)
				}
			}
		}
		if tc.extra == "receipt" || tc.extra == "frozen-receipt" || tc.extra == "frozen-upload" || tc.extra == "frozen-nested-create" || tc.extra == "orphan-receipt" {
			receipt := model.ApiCallLog{ID: tc.name + "-receipt", UserID: task.UserID, TaskID: task.ID, RequestKind: "create", Method: "POST", Path: "/v1/images/generations", StatusCode: 200}
			if tc.extra == "frozen-upload" {
				receipt.Path = "/v1/media/uploads"
			} else if tc.extra == "frozen-nested-create" {
				receipt.Path = "/v1/media/uploads/ref/images/generations"
			}
			if err := db.Create(&receipt).Error; err != nil {
				t.Fatal(err)
			}
		}
		if tc.extra == "frozen" || strings.HasPrefix(tc.extra, "frozen-") {
			if err := db.Create(&model.ImageSubmission{AttemptID: attemptID, TaskID: task.ID, UserID: task.UserID, RequestCipher: "fixture-cipher"}).Error; err != nil {
				t.Fatal(err)
			}
		}
	}
	for _, sql := range []string{
		"ALTER TABLE image_submissions DROP COLUMN team_send_token",
		"ALTER TABLE image_submissions DROP COLUMN team_send_expires_at",
		"ALTER TABLE image_submissions DROP COLUMN team_send_state",
		"DELETE FROM local_schema_migrations WHERE version >= 43",
	} {
		if err := db.Exec(sql).Error; err != nil {
			t.Fatal(err)
		}
	}
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct{ name, attemptID, want string }{
		{"image-unknown", "image-unknown-attempt", "uncertain"},
		{"audio-accepted", "audio-accepted-attempt", "uncertain"},
		{"video-prior-unknown", "video-prior-unknown-previous", "uncertain"},
		{"image-receipt", "image-receipt-attempt", "uncertain"},
		{"audio-missing-route", "legacy-team-audio-missing-route-charge", "uncertain"},
		{"video-orphan-receipt", "legacy-team-video-orphan-receipt-charge", "uncertain"},
		{"image-frozen-unsent", "image-frozen-unsent-attempt", ""},
		{"image-frozen-receipt", "image-frozen-receipt-attempt", "uncertain"},
		{"audio-frozen-prior", "audio-frozen-prior-attempt", "uncertain"},
		{"image-frozen-upload", "image-frozen-upload-attempt", ""},
		{"image-frozen-nested-create", "image-frozen-nested-create-attempt", "uncertain"},
		{"video-frozen-old-round", "video-frozen-old-round-attempt", ""},
	} {
		var row model.ImageSubmission
		if err := db.First(&row, "attempt_id = ?", tc.attemptID).Error; err != nil || row.TeamSendState != tc.want {
			t.Fatalf("%s: state=%s err=%v", tc.name, row.TeamSendState, err)
		}
		if strings.Contains(tc.name, "frozen") && row.RequestCipher != "fixture-cipher" {
			t.Fatal("migration changed a frozen request")
		}
		if !strings.Contains(tc.name, "frozen") && row.RequestCipher != "" {
			t.Fatalf("%s gained replayable bytes", tc.name)
		}
	}
	for _, name := range []string{"video-not-started", "image-preflight-unsent", "audio-personal", "video-old-round"} {
		var count int64
		if err := db.Model(&model.ImageSubmission{}).Where("task_id = ?", name+"-task").Count(&count).Error; err != nil || count != 0 {
			t.Fatalf("%s: unexpected markers=%d err=%v", name, count, err)
		}
	}
}

func TestLegacyUnregisteredTeamMediaMigrationRollsBackMarkers(t *testing.T) {
	db, err := Open(Config{Driver: "sqlite", DSN: filepath.Join(t.TempDir(), "rollback.db")})
	if err != nil {
		t.Fatal(err)
	}
	conn, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = conn.Close() })
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	now := time.Now()
	task := model.Task{ID: "task", UserID: "team", Type: "canvas_audio", Status: model.TaskStatusRunning, StartedAt: &now, Attempts: 1}
	attempt := model.RouteAttempt{ID: "attempt", TaskID: task.ID, AttemptNumber: 1, DispatchState: "submission_unknown", StartedAt: now}
	charge := model.TeamGenerationCharge{ID: "charge", TeamID: task.UserID, TaskID: task.ID, OperationID: "operation", Status: "reserved", Kind: "audio"}
	for _, value := range []any{&task, &attempt, &charge} {
		if err := db.Create(value).Error; err != nil {
			t.Fatal(err)
		}
	}
	for _, sql := range []string{
		"ALTER TABLE image_submissions DROP COLUMN team_send_token",
		"ALTER TABLE image_submissions DROP COLUMN team_send_expires_at",
		"ALTER TABLE image_submissions DROP COLUMN team_send_state",
		"DELETE FROM local_schema_migrations WHERE version >= 43",
		"CREATE TRIGGER fail_legacy_migration BEFORE INSERT ON local_schema_migrations WHEN NEW.version = 43 BEGIN SELECT RAISE(ABORT, 'injected migration failure'); END",
	} {
		if err := db.Exec(sql).Error; err != nil {
			t.Fatal(err)
		}
	}
	if err := MigrateLocalSchema(db); err == nil {
		t.Fatal("expected migration failure")
	}
	var count int64
	if err := db.Table("image_submissions").Where("task_id = ?", task.ID).Count(&count).Error; err != nil || count != 0 {
		t.Fatalf("failed migration retained markers: count=%d err=%v", count, err)
	}
	if db.Migrator().HasColumn("image_submissions", "team_send_state") {
		t.Fatal("failed migration retained the fence column")
	}
	if err := db.Exec("DROP TRIGGER fail_legacy_migration").Error; err != nil {
		t.Fatal(err)
	}
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	var marker model.ImageSubmission
	if err := db.First(&marker, "attempt_id = ?", attempt.ID).Error; err != nil || marker.TeamSendState != model.TeamSendUncertain {
		t.Fatalf("migration retry lost marker: state=%s err=%v", marker.TeamSendState, err)
	}
}

func TestLegacyMissingEvidenceTablesRollbackAndProtect(t *testing.T) {
	db, err := Open(Config{Driver: "sqlite", DSN: filepath.Join(t.TempDir(), "missing-tables.db")})
	if err != nil {
		t.Fatal(err)
	}
	conn, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = conn.Close() })
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	now := time.Now()
	task := model.Task{ID: "task", UserID: "team", Type: "canvas_video", Status: model.TaskStatusRunning, StartedAt: &now, Attempts: 1}
	charge := model.TeamGenerationCharge{ID: "charge", TeamID: task.UserID, TaskID: task.ID, OperationID: "operation", Status: "reserved", Kind: "video"}
	for _, value := range []any{&task, &charge} {
		if err := db.Create(value).Error; err != nil {
			t.Fatal(err)
		}
	}
	for _, sql := range []string{
		"DROP TABLE route_attempts",
		"DROP TABLE api_call_logs",
		"ALTER TABLE image_submissions DROP COLUMN team_send_token",
		"ALTER TABLE image_submissions DROP COLUMN team_send_expires_at",
		"ALTER TABLE image_submissions DROP COLUMN team_send_state",
		"DELETE FROM local_schema_migrations WHERE version >= 43",
		"CREATE TRIGGER fail_missing_tables BEFORE INSERT ON local_schema_migrations WHEN NEW.version = 43 BEGIN SELECT RAISE(ABORT, 'injected migration failure'); END",
	} {
		if err := db.Exec(sql).Error; err != nil {
			t.Fatal(err)
		}
	}
	if err := MigrateLocalSchema(db); err == nil {
		t.Fatal("expected migration failure")
	}
	if db.Migrator().HasTable(&model.RouteAttempt{}) || db.Migrator().HasTable(&model.ApiCallLog{}) || db.Migrator().HasColumn("image_submissions", "team_send_state") {
		t.Fatal("failed migration retained evidence schema")
	}
	var count int64
	if err := db.Table("image_submissions").Where("task_id = ?", task.ID).Count(&count).Error; err != nil || count != 0 {
		t.Fatalf("failed migration retained markers: count=%d err=%v", count, err)
	}
	if err := db.Exec("DROP TRIGGER fail_missing_tables").Error; err != nil {
		t.Fatal(err)
	}
	if err := MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	var marker model.ImageSubmission
	if err := db.First(&marker, "attempt_id = ?", "legacy-team-"+charge.ID).Error; err != nil || marker.TeamSendState != model.TeamSendUncertain {
		t.Fatalf("missing history was not protected: state=%s err=%v", marker.TeamSendState, err)
	}
}
