package app

import (
	"context"
	"encoding/json"
	"errors"
	"net"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/team"
)

func TestLegacyDirectMediaNoConnectionStillRefundsAfterMigration(t *testing.T) {
	for _, kind := range []string{"generate", "edit", "audio", "video"} {
		for _, scenario := range []string{"clean", "frozen_clean", "prior_unknown", "frozen_prior_unknown", "accepted_receipt", "frozen_accepted_receipt", "crash_missing", "frozen_crash_missing", "omitted", "upload_only", "old_event"} {
			t.Run(kind+"/"+scenario, func(t *testing.T) {
				f := newDirectMediaFenceFixture(t, kind, "none")
				if err := database.MigrateLocalSchema(f.db); err != nil {
					t.Fatal(err)
				}
				if err := f.db.Where("task_id = ?", f.task.ID).Delete(&model.ImageSubmission{}).Error; err != nil {
					t.Fatal(err)
				}
				if err := f.db.Where("id = ?", f.row.AttemptID).Delete(&model.RouteAttempt{}).Error; err != nil {
					t.Fatal(err)
				}
				f.attempt.AttemptNumber = 1
				if err := f.db.Save(f.attempt).Error; err != nil {
					t.Fatal(err)
				}
				now := time.Now().Add(-time.Second)
				f.task.StartedAt, f.task.Attempts = &now, 1
				if err := f.db.Save(&f.task).Error; err != nil {
					t.Fatal(err)
				}
				listener, err := net.Listen("tcp", "127.0.0.1:0")
				if err != nil {
					t.Fatal(err)
				}
				address := listener.Addr().String()
				if err := listener.Close(); err != nil {
					t.Fatal(err)
				}
				req := f.request(t, "http://"+address)
				ctx, evidence := generation.WithTaskRequestEvidence(req.Context())
				runtime, _ := generation.RuntimeFromContext(ctx)
				runtime.DirectMedia = nil // Simulate the pre-v43 direct transport.
				req = req.WithContext(generation.WithRuntime(ctx, runtime))
				_, _, sendErr := generation.DoBinary(req)
				var noConnection generation.RequestNotSentError
				if !errors.As(sendErr, &noConnection) {
					t.Fatalf("expected no connection: %v", sendErr)
				}
				f.task.FailureDiagnostics = evidence.Snapshot(false)
				f.service.finishTaskRouteAttempt(f.attempt, &f.task, sendErr)
				_ = f.service.terminalCoordinator().HandleExecutionFailure(&f.task, sendErr, false, false)
				var logs []model.ApiCallLog
				if err := f.db.Select("path", "status", "status_code", "provider_request_id", "started_at", "created_at").Where("task_id = ? AND user_id = ? AND request_kind = ? AND method = ?", f.task.ID, f.task.UserID, "create", "POST").Find(&logs).Error; err != nil {
					t.Fatal(err)
				}
				if len(logs) != 1 {
					t.Fatalf("legacy no-connection create logs=%d", len(logs))
				}
				if strings.HasPrefix(scenario, "frozen_") {
					row := model.ImageSubmission{AttemptID: f.attempt.ID, TaskID: f.task.ID, UserID: f.task.UserID, RequestCipher: "fixture-cipher", CreatedAt: f.attempt.StartedAt}
					if err := f.db.Create(&row).Error; err != nil {
						t.Fatal(err)
					}
				}
				switch strings.TrimPrefix(scenario, "frozen_") {
				case "prior_unknown":
					if err := f.db.Model(f.attempt).Update("attempt_number", 2).Error; err != nil {
						t.Fatal(err)
					}
					previous := model.RouteAttempt{ID: "previous-attempt", TaskID: f.task.ID, RouteRun: f.task.RouteRun, AttemptNumber: 1, DispatchState: "submission_unknown", StartedAt: f.attempt.StartedAt.Add(-time.Minute)}
					if err := f.db.Create(&previous).Error; err != nil {
						t.Fatal(err)
					}
					if err := f.db.Model(&f.task).Update("attempts", 2).Error; err != nil {
						t.Fatal(err)
					}
				case "accepted_receipt":
					previous := model.ApiCallLog{ID: "previous-receipt", UserID: f.task.UserID, TaskID: f.task.ID, RequestKind: "create", Method: "POST", Path: f.path, Status: model.ApiCallStatusSucceeded, StatusCode: 200, StartedAt: f.attempt.StartedAt.Add(-time.Minute)}
					if err := f.db.Create(&previous).Error; err != nil {
						t.Fatal(err)
					}
				case "crash_missing":
					if err := f.db.Model(&f.task).Update("attempts", 2).Error; err != nil {
						t.Fatal(err)
					}
				case "omitted", "upload_only", "old_event":
					diagnostic := *f.task.FailureDiagnostics
					diagnostic.Requests = append([]model.TaskRequestEvidence(nil), diagnostic.Requests...)
					if len(diagnostic.Requests) != 1 {
						t.Fatalf("unexpected diagnostic requests: %d", len(diagnostic.Requests))
					}
					switch scenario {
					case "omitted":
						diagnostic.OmittedRequests = 1
					case "upload_only":
						diagnostic.Requests[0].Operation = "reference_create"
					case "old_event":
						diagnostic.Requests[0].StartedAt = f.attempt.StartedAt.Add(-time.Hour).Format(time.RFC3339Nano)
					}
					raw, err := json.Marshal(diagnostic)
					if err != nil {
						t.Fatal(err)
					}
					if err := f.db.Exec("UPDATE tasks SET failure_diagnostics = ? WHERE id = ?", string(raw), f.task.ID).Error; err != nil {
						t.Fatal(err)
					}
				}
				for _, sql := range []string{
					"ALTER TABLE image_submissions DROP COLUMN team_send_token",
					"ALTER TABLE image_submissions DROP COLUMN team_send_expires_at",
					"ALTER TABLE image_submissions DROP COLUMN team_send_state",
					"DELETE FROM local_schema_migrations WHERE version >= 43",
				} {
					if err := f.db.Exec(sql).Error; err != nil {
						t.Fatal(err)
					}
				}
				if err := database.MigrateLocalSchema(f.db); err != nil {
					t.Fatal(err)
				}
				if _, err := f.team.ReconcileBatch(context.Background(), ""); err != nil {
					t.Fatal(err)
				}
				var charge model.TeamGenerationCharge
				if err := f.db.First(&charge, "id = ?", f.charge.ID).Error; err != nil {
					t.Fatal(err)
				}
				var row model.ImageSubmission
				if err := f.db.First(&row, "attempt_id = ?", f.attempt.ID).Error; err != nil {
					t.Fatal(err)
				}
				if strings.HasPrefix(scenario, "frozen_") && row.RequestCipher != "fixture-cipher" {
					t.Fatal("migration changed the frozen request")
				}
				if scenario == "clean" || scenario == "frozen_clean" {
					if charge.Status != "refunded" || row.TeamSendState != model.TeamSendNotSent {
						t.Fatalf("proven unsent legacy %s not refunded: charge=%s marker=%s", kind, charge.Status, row.TeamSendState)
					}
				} else if charge.Status != "reserved" || row.TeamSendState != model.TeamSendUncertain || !errors.Is(f.refund(), team.ErrGenerationReview) {
					t.Fatalf("legacy %s evidence was ignored: charge=%s marker=%s", scenario, charge.Status, row.TeamSendState)
				}
			})
		}
	}
}
