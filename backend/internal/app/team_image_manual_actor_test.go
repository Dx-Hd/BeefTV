package app

import (
	"context"
	"net/http"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"
	localtask "infinite-canvas/backend/internal/task"
)

func TestTeamImageManualReplayRechecksSession(t *testing.T) {
	for _, scenario := range []string{"allowed", "missing-actor", "revoked-session", "wrong-charge"} {
		t.Run(scenario, func(t *testing.T) {
			f := newTeamImageRecoveryFixture(t)
			if err := f.db.AutoMigrate(&model.TeamMember{}, &model.TeamSession{}); err != nil {
				t.Fatal(err)
			}
			member := model.TeamMember{ID: f.charge.MemberID, TeamID: f.task.UserID, Login: "manual-image-editor", DisplayName: "fixture", PasswordHash: "synthetic", Role: "editor", Active: true}
			session := model.TeamSession{SecretHash: "synthetic-manual-image", MemberID: member.ID, ExpiresAt: time.Now().Add(time.Hour)}
			for _, row := range []any{&member, &session} {
				if err := f.db.Create(row).Error; err != nil {
					t.Fatal(err)
				}
			}
			task := f.failed(t)
			ctx := localtask.WithManualRecovery(context.Background())
			if scenario != "missing-actor" {
				chargeID := f.charge.ID
				if scenario == "wrong-charge" {
					chargeID = "different-charge"
				}
				ctx = localtask.WithTeamManualRecovery(ctx, task.UserID, task.ID, chargeID, member.ID, session.SecretHash, task.RouteRun)
			}
			send := func(req *http.Request, admit func() error) ([]byte, string, error) {
				if scenario == "revoked-session" {
					if err := f.db.Where("secret_hash = ?", session.SecretHash).Delete(&model.TeamSession{}).Error; err != nil {
						t.Fatal(err)
					}
				}
				return f.send(req, admit)
			}
			_, _, err := f.service.mediaAttempts().SendImageSubmissionWithMode(ctx, task, f.row, send, noImageWait, true)
			if scenario == "allowed" {
				if err != nil || f.hits.Load() != 1 {
					t.Fatalf("authorized original replay failed: hits=%d err=%v", f.hits.Load(), err)
				}
			} else if err == nil || f.hits.Load() != 0 {
				t.Fatalf("%s crossed the recovery fence: hits=%d err=%v", scenario, f.hits.Load(), err)
			}
		})
	}
}
