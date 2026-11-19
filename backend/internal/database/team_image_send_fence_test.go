package database

import (
	"path/filepath"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"
)

func TestTeamImageSendFenceMigrationPreservesFrozenSubmission(t *testing.T) {
	db, err := Open(Config{Driver: "sqlite", DSN: filepath.Join(t.TempDir(), "workspace.db")})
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
	row := model.ImageSubmission{AttemptID: "attempt", TaskID: "task", UserID: "user", RequestCipher: "fixture-cipher", SendCount: 2}
	if err := db.Create(&row).Error; err != nil {
		t.Fatal(err)
	}
	teamRow := model.ImageSubmission{AttemptID: "team-attempt", TaskID: "team-task", UserID: "team", RequestCipher: "team-fixture-cipher", SendCount: 1}
	charge := model.TeamGenerationCharge{ID: "charge", TeamID: "team", TaskID: "team-task", Status: "reserved", Kind: "image"}
	if err := db.Create(&teamRow).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	for _, item := range []struct {
		name, prior string
	}{
		{"unbound-create", ""},
		{"upload-only", "upload"},
		{"old-round", "old"},
		{"missing-create", "missing"},
		{"earlier-unknown", "attempt"},
		{"earlier-receipt", "receipt"},
	} {
		taskID := item.name + "-task"
		attemptID := item.name + "-attempt"
		now := time.Now()
		event := model.TaskRequestEvidence{Method: "POST", Operation: "submit", Outcome: "not_dispatched", TransportPhase: "connect", StartedAt: now.Format(time.RFC3339Nano)}
		if item.prior == "upload" {
			event.Operation = "reference_create"
		}
		if item.prior == "old" {
			event.StartedAt = now.Add(-time.Hour).Format(time.RFC3339Nano)
		}
		diagnostic := &model.TaskFailureDiagnostics{Requests: []model.TaskRequestEvidence{event}}
		task := model.Task{ID: taskID, UserID: "team", RouteRun: 1, Status: model.TaskStatusFailed, ErrorCode: "request_not_sent", FailureDiagnostics: diagnostic}
		attempt := model.RouteAttempt{ID: attemptID, TaskID: taskID, RouteRun: 1, AttemptNumber: 2, DispatchState: "submission_unknown", StartedAt: now}
		submission := model.ImageSubmission{AttemptID: attemptID, TaskID: taskID, UserID: "team", RequestCipher: "fixture", SendCount: 1}
		if item.prior == "missing" {
			submission.SendCount = 2
		}
		charged := model.TeamGenerationCharge{ID: item.name + "-charge", TeamID: "team", TaskID: taskID, OperationID: item.name, RouteRun: 1, Status: "reserved", Kind: "image"}
		for _, value := range []any{&task, &attempt, &submission, &charged} {
			if err := db.Create(value).Error; err != nil {
				t.Fatal(err)
			}
		}
		if item.prior == "attempt" {
			previous := model.RouteAttempt{ID: item.name + "-previous", TaskID: taskID, RouteRun: 1, AttemptNumber: 1, DispatchState: "submission_unknown", StartedAt: now.Add(-time.Second)}
			if err := db.Create(&previous).Error; err != nil {
				t.Fatal(err)
			}
		}
		if item.prior == "old" {
			previous := model.RouteAttempt{ID: item.name + "-previous", TaskID: taskID, RouteRun: 0, AttemptNumber: 1, DispatchState: "submission_unknown", StartedAt: now.Add(-time.Hour)}
			if err := db.Create(&previous).Error; err != nil {
				t.Fatal(err)
			}
		}
		if item.prior == "receipt" {
			receipt := model.ApiCallLog{ID: item.name + "-receipt", UserID: "team", TaskID: taskID, RequestKind: "create", Method: "POST", StatusCode: 200, StartedAt: now}
			if err := db.Create(&receipt).Error; err != nil {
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
	var got model.ImageSubmission
	if err := db.First(&got, "attempt_id = ?", row.AttemptID).Error; err != nil {
		t.Fatal(err)
	}
	if got.RequestCipher != row.RequestCipher || got.SendCount != row.SendCount || got.TeamSendToken != "" || got.TeamSendExpiresAt != nil || got.TeamSendState != "" {
		t.Fatal("migration changed the frozen submission")
	}
	got = model.ImageSubmission{}
	if err := db.First(&got, "attempt_id = ?", teamRow.AttemptID).Error; err != nil || got.TeamSendState != "uncertain" || got.SendCount != 1 || got.RequestCipher != teamRow.RequestCipher {
		t.Fatalf("migration did not retain the previous team send as uncertain: %+v %v", got, err)
	}
	for _, item := range []struct{ name, want string }{{"unbound-create", "uncertain"}, {"upload-only", "uncertain"}, {"old-round", "uncertain"}, {"missing-create", "uncertain"}, {"earlier-unknown", "uncertain"}, {"earlier-receipt", "uncertain"}} {
		got = model.ImageSubmission{}
		if err := db.First(&got, "attempt_id = ?", item.name+"-attempt").Error; err != nil || got.TeamSendState != item.want {
			t.Fatalf("historical %s evidence: state=%s err=%v", item.name, got.TeamSendState, err)
		}
	}
	if err := RequireLocalSchema(db); err != nil {
		t.Fatal(err)
	}
}
