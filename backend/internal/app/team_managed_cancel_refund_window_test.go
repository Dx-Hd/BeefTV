package app

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/team"
)

func TestManagedCancelDoesNotRefundWhileUpstreamStillProcessing(t *testing.T) {
	for _, kind := range []string{"image", "video", "audio"} {
		t.Run(kind, func(t *testing.T) {
			entered, release, generated := make(chan struct{}), make(chan struct{}), make(chan struct{})
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				switch {
				case r.Method == http.MethodGet && r.URL.Path == "/v1/models":
					writeManagedFirstSendDiscovery(w, kind)
				case r.Method == http.MethodPost && r.URL.Path == "/v1/media/tasks":
					_, _ = io.Copy(io.Discard, r.Body)
					close(entered)
					<-release
					close(generated)
				default:
					http.NotFound(w, r)
				}
			}))
			t.Cleanup(server.Close)
			released := false
			defer func() {
				if !released {
					close(release)
				}
			}()
			svc, db, task, attempt, client, base, request := managedFirstSendFixture(t, kind, server.URL)
			token := strings.Repeat("s", 43)
			hash := sha256.Sum256([]byte(token))
			member := model.TeamMember{ID: "member", TeamID: task.UserID, Login: "fixture", DisplayName: "fixture", PasswordHash: "fixture", Role: team.RoleEditor, Active: true}
			session := model.TeamSession{SecretHash: hex.EncodeToString(hash[:]), MemberID: member.ID, ExpiresAt: time.Now().Add(time.Hour)}
			for _, item := range []any{&member, &session} {
				if err := db.Create(item).Error; err != nil {
					t.Fatal(err)
				}
			}
			ctx, cancel := context.WithCancel(base)
			svc.registerActiveTask(task.ID, cancel)
			defer svc.unregisterActiveTask(task.ID)
			defer cancel()
			done := make(chan error, 1)
			go func() { _, err := client.Execute(ctx, request, nil); done <- err }()
			select {
			case <-entered:
			case err := <-done:
				t.Fatalf("first request did not reach fake upstream: %v", err)
			case <-time.After(5 * time.Second):
				cancel()
				t.Fatal("first request timed out")
			}
			var before model.ImageSubmission
			if err := db.First(&before, "attempt_id = ?", attempt.ID).Error; err != nil {
				t.Fatal(err)
			}
			if before.SendCount != 1 || before.TeamSendToken == "" {
				t.Fatalf("first request was not registered: count=%d token=%t", before.SendCount, before.TeamSendToken != "")
			}
			generation := team.NewGeneration(db, svc, svc.TaskService())
			cancelled, err := generation.Cancel(context.Background(), token, task.ID)
			if err != nil {
				t.Fatalf("team cancellation failed: %v", err)
			}
			var sendErr error
			select {
			case sendErr = <-done:
			case <-time.After(5 * time.Second):
				t.Fatal("local request did not end after team cancellation")
			}
			var after model.ImageSubmission
			var storedTask model.Task
			if err := db.First(&after, "attempt_id = ?", attempt.ID).Error; err != nil {
				t.Fatal(err)
			}
			if err := db.First(&storedTask, "id = ?", task.ID).Error; err != nil {
				t.Fatal(err)
			}
			select {
			case <-generated:
				t.Fatal("fake upstream finished before the refund attempt")
			default:
			}
			_, refundErr := team.New(db).ResolveGeneration(task.UserID, "charge", team.Principal{WorkspaceID: "owner"}, "refunded", "synthetic review")
			var charge model.TeamGenerationCharge
			var account model.TeamPointAccount
			if err := db.First(&charge, "id = ?", "charge").Error; err != nil {
				t.Fatal(err)
			}
			if err := db.First(&account, "team_id = ?", task.UserID).Error; err != nil {
				t.Fatal(err)
			}
			t.Logf("cancel response task=%s charge=%s; stored task=%s charge=%s balance=%d; local cancelled=%t token_present=%t; refund_blocked=%t", cancelled.Task, cancelled.Charge.Status, storedTask.Status, charge.Status, account.Balance, errors.Is(sendErr, context.Canceled), after.TeamSendToken != "", errors.Is(refundErr, team.ErrGenerationReview))
			close(release)
			released = true
			select {
			case <-generated:
				t.Log("fake upstream completed simulated generation after the refund attempt")
			case <-time.After(5 * time.Second):
				t.Fatal("fake upstream did not finish its simulated generation")
			}
			if cancelled.Task != model.TaskStatusCancelled || storedTask.Status != model.TaskStatusCancelled || !errors.Is(sendErr, context.Canceled) {
				t.Fatalf("cancellation did not end the original request: task=%s send=%v", storedTask.Status, sendErr)
			}
			if refundErr == nil || charge.Status != "reserved" || account.Balance != 90 {
				t.Errorf("refund was allowed before the fake upstream finished: err=%v charge=%s balance=%d", refundErr, charge.Status, account.Balance)
			}
		})
	}
}
