package app

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"sync/atomic"
	"testing"
	"time"

	"gorm.io/gorm"
	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/team"
)

func managedFirstSendFixture(t *testing.T, kind, serverURL string) (*Service, *gorm.DB, model.Task, *model.RouteAttempt, *beeftv.MediaClient, context.Context, beeftv.MediaRequest) {
	t.Helper()
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	svc, db, task, _ := managedMissingImageFixture(t, serverURL)
	expires := time.Now().Add(time.Minute)
	task.Type, task.Status, task.LeaseOwner, task.LeaseExpiresAt = "canvas_"+kind, model.TaskStatusRunning, "worker", &expires
	task.InputJSON = `{"mode":"` + kind + `","config":{"channelId":"beeftv"}}`
	if err := db.Save(&task).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.ImageSubmission{}).Where("task_id = ?", task.ID).Update("send_count", 0).Error; err != nil {
		t.Fatal(err)
	}
	previous, err := svc.repo.LatestRouteAttempt(task.ID)
	if err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.RouteAttempt{}).Where("id = ?", previous.ID).Update("dispatch_state", "not_sent").Error; err != nil {
		t.Fatal(err)
	}
	attempt := &model.RouteAttempt{ID: "fresh-attempt", TaskID: task.ID, RouteRun: task.RouteRun, AttemptNumber: previous.AttemptNumber + 1, ChannelID: beeftv.ChannelID, Status: "dispatching", DispatchState: "submission_unknown", StartedAt: time.Now()}
	if err := db.Create(attempt).Error; err != nil {
		t.Fatal(err)
	}
	ctx := generation.WithEndpoints(context.Background(), generation.Endpoints{BeefTVVideoBaseURL: serverURL})
	ctx = withProviderSubmissionKey(withProviderAnalytics(ctx, svc, task), attempt)
	ctx = context.WithValue(ctx, imageTaskContext{}, task)
	ref := generation.SubmissionKeyFromContext(ctx)
	charge := model.TeamGenerationCharge{ID: "charge", TeamID: task.UserID, MemberID: "member", OperationID: "operation", RequestHash: "fixture", CanvasID: "canvas", NodeID: "node", TaskID: task.ID, RouteRun: task.RouteRun, Status: "reserved", Kind: kind, ModelKey: "beeftv::fixture-model", Resolution: "fixture", Points: 10}
	for _, value := range []any{&model.Team{ID: task.UserID, WorkspaceID: "owner", Name: "fixture"}, &model.TeamPointAccount{TeamID: task.UserID, Balance: 90}, &charge} {
		if err := db.Create(value).Error; err != nil {
			t.Fatal(err)
		}
	}
	client := &beeftv.MediaClient{BaseURL: serverURL, APIKey: "fixture", AllowHTTPTest: true, State: svc.mediaAttempts().ManagedPort()}
	return svc, db, task, attempt, client, ctx, beeftv.MediaRequest{TaskRef: ref, MediaType: kind, Model: "fixture-model", Operation: "generate"}
}

func writeManagedFirstSendDiscovery(w http.ResponseWriter, kind string) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set(beeftv.MediaProtocolHeader, beeftv.MediaProtocolVersion)
	_ = json.NewEncoder(w).Encode(map[string]any{
		"media_protocol": beeftv.MediaDiscovery{Version: beeftv.MediaProtocolVersion, SupportedMediaTypes: []string{kind}, TaskSubmitURL: "/v1/media/tasks", TaskQueryURLTemplate: "/v1/media/tasks/{task_ref}", UploadsURL: "/v1/media/uploads"},
		"data":           []any{map[string]any{"id": "fixture-model", "media_capabilities_version": "fixture", "media_capabilities": map[string]any{"audio": beeftv.MediaCapability{Operations: []string{"generate"}, MaxOutputs: 1}}}},
	})
}

func TestTeamManagedFirstSendFencesCancelledRefund(t *testing.T) {
	for _, kind := range []string{"image", "video", "audio"} {
		t.Run(kind, func(t *testing.T) {
			entered, release := make(chan struct{}), make(chan struct{})
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				w.Header().Set("Content-Type", "application/json")
				switch {
				case r.Method == http.MethodGet && r.URL.Path == "/v1/models":
					writeManagedFirstSendDiscovery(w, kind)
				case r.Method == http.MethodPost && r.URL.Path == "/v1/media/tasks":
					close(entered)
					<-release
					_ = json.NewEncoder(w).Encode(map[string]any{"task_ref": r.Header.Get("Idempotency-Key"), "media_type": kind, "status": "failed", "error": map[string]any{"code": "fixture_failure", "message": "fixture"}})
				default:
					http.NotFound(w, r)
				}
			}))
			t.Cleanup(server.Close)
			svc, db, task, attempt, client, ctx, request := managedFirstSendFixture(t, kind, server.URL)
			done := make(chan error, 1)
			go func() { _, err := client.Execute(ctx, request, nil); done <- err }()
			select {
			case <-entered:
			case err := <-done:
				t.Fatalf("first send did not reach fake upstream: %v", err)
			case <-time.After(5 * time.Second):
				close(release)
				t.Fatal("first send timed out")
			}
			var active model.ImageSubmission
			if err := db.First(&active, "attempt_id = ?", attempt.ID).Error; err != nil {
				close(release)
				t.Fatal(err)
			}
			cancelled, err := svc.repo.CancelTaskIfStatus(task.UserID, task.ID, model.TaskStatusRunning, time.Now())
			if err != nil || !cancelled {
				close(release)
				t.Fatalf("cancel failed: %v", err)
			}
			_, refundErr := team.New(db).ResolveGeneration(task.UserID, "charge", team.Principal{WorkspaceID: "owner"}, "refunded", "fixture review")
			close(release)
			<-done
			if active.TeamSendToken == "" || active.TeamSendExpiresAt == nil || !errors.Is(refundErr, team.ErrGenerationReview) {
				t.Fatalf("first send did not fence refund: token=%t refund=%v", active.TeamSendToken != "", refundErr)
			}
			if err := db.First(&active, "attempt_id = ?", attempt.ID).Error; err != nil || active.TeamSendToken != "" {
				t.Fatalf("first-send fence was not released: %v", err)
			}
		})
	}
}

func TestTeamManagedRefundBeforeFirstSendAllowsDiscoveryOnly(t *testing.T) {
	for _, kind := range []string{"image", "video", "audio"} {
		t.Run(kind, func(t *testing.T) {
			discovering, release := make(chan struct{}), make(chan struct{})
			var posts atomic.Int32
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				switch {
				case r.Method == http.MethodGet && r.URL.Path == "/v1/models":
					close(discovering)
					<-release
					writeManagedFirstSendDiscovery(w, kind)
				case r.Method == http.MethodPost && r.URL.Path == "/v1/media/tasks":
					posts.Add(1)
					w.WriteHeader(http.StatusInternalServerError)
				default:
					http.NotFound(w, r)
				}
			}))
			t.Cleanup(server.Close)
			svc, db, task, _, client, ctx, request := managedFirstSendFixture(t, kind, server.URL)
			done := make(chan error, 1)
			go func() { _, err := client.Execute(ctx, request, nil); done <- err }()
			select {
			case <-discovering:
			case err := <-done:
				t.Fatalf("discovery did not begin: %v", err)
			case <-time.After(5 * time.Second):
				close(release)
				t.Fatal("discovery timed out")
			}
			cancelled, err := svc.repo.CancelTaskIfStatus(task.UserID, task.ID, model.TaskStatusRunning, time.Now())
			if err != nil || !cancelled {
				close(release)
				t.Fatalf("cancel failed: %v", err)
			}
			_, refundErr := team.New(db).ResolveGeneration(task.UserID, "charge", team.Principal{WorkspaceID: "owner"}, "refunded", "fixture review")
			close(release)
			sendErr := <-done
			if refundErr != nil || sendErr == nil || posts.Load() != 0 {
				t.Fatalf("refund before first send: refund=%v send=%v posts=%d", refundErr, sendErr, posts.Load())
			}
		})
	}
}

func TestTeamManagedCancelledLocalHTTPDoesNotReleaseRefund(t *testing.T) {
	for _, kind := range []string{"image", "video", "audio"} {
		t.Run(kind, func(t *testing.T) {
			entered, release := make(chan struct{}), make(chan struct{})
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				switch {
				case r.Method == http.MethodGet && r.URL.Path == "/v1/models":
					writeManagedFirstSendDiscovery(w, kind)
				case r.Method == http.MethodPost && r.URL.Path == "/v1/media/tasks":
					close(entered)
					<-release
					w.WriteHeader(http.StatusAccepted)
				default:
					http.NotFound(w, r)
				}
			}))
			t.Cleanup(server.Close)
			svc, db, task, _, client, ctx, request := managedFirstSendFixture(t, kind, server.URL)
			ctx, cancel := context.WithCancel(ctx)
			defer cancel()
			done := make(chan error, 1)
			go func() { _, err := client.Execute(ctx, request, nil); done <- err }()
			select {
			case <-entered:
			case err := <-done:
				t.Fatalf("first send did not reach fake upstream: %v", err)
			case <-time.After(5 * time.Second):
				close(release)
				t.Fatal("fake upstream was not reached")
			}
			cancelled, err := svc.repo.CancelTaskIfStatus(task.UserID, task.ID, model.TaskStatusRunning, time.Now())
			if err != nil || !cancelled {
				close(release)
				t.Fatalf("cancel failed: %v", err)
			}
			cancel()
			select {
			case <-done:
			case <-time.After(5 * time.Second):
				close(release)
				t.Fatal("local HTTP did not return after cancellation")
			}
			_, refundErr := team.New(db).ResolveGeneration(task.UserID, "charge", team.Principal{WorkspaceID: "owner"}, "refunded", "fixture review")
			close(release)
			if !errors.Is(refundErr, team.ErrGenerationReview) {
				t.Fatalf("cancelled local HTTP permitted refund while upstream remained active: %v", refundErr)
			}
			if err := db.Model(&model.Task{}).Where("id = ?", task.ID).Update("beef_billing_state", "refunded").Error; err != nil {
				t.Fatal(err)
			}
			if _, err := team.New(db).ReconcileBatch(context.Background(), ""); err != nil {
				t.Fatal(err)
			}
			var charge model.TeamGenerationCharge
			if err := db.First(&charge, "id = ?", "charge").Error; err != nil || charge.Status != "refunded" {
				t.Fatalf("provider refund evidence was not reconciled: status=%s err=%v", charge.Status, err)
			}
		})
	}
}

func TestTeamManagedNoConnectionAutomaticallyRefunds(t *testing.T) {
	for _, kind := range []string{"image", "video", "audio"} {
		t.Run(kind, func(t *testing.T) {
			var server *httptest.Server
			server = httptest.NewUnstartedServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.Method != http.MethodGet || r.URL.Path != "/v1/models" {
					t.Errorf("unexpected fake upstream request: %s %s", r.Method, r.URL.Path)
					return
				}
				w.Header().Set("Connection", "close")
				writeManagedFirstSendDiscovery(w, kind)
				w.(http.Flusher).Flush()
				_ = server.Listener.Close()
			}))
			server.Start()
			t.Cleanup(server.Close)
			_, db, task, attempt, client, ctx, request := managedFirstSendFixture(t, kind, server.URL)
			client.Poll = func(context.Context) error { return errors.New("stop after failed query") }
			if _, err := client.Execute(ctx, request, nil); err == nil {
				t.Fatal("closed fake listener unexpectedly accepted the submission")
			}
			var row model.ImageSubmission
			if err := db.First(&row, "attempt_id = ?", attempt.ID).Error; err != nil || row.TeamSendState != "not_sent" || row.SendCount != 1 {
				t.Fatalf("no-connection evidence was not persisted: state=%s count=%d err=%v", row.TeamSendState, row.SendCount, err)
			}
			if err := db.Model(&model.Task{}).Where("id = ?", task.ID).Updates(map[string]any{"status": model.TaskStatusFailed, "stage": "请求尚未提交", "lease_owner": "", "lease_expires_at": nil}).Error; err != nil {
				t.Fatal(err)
			}
			if _, err := team.New(db).ReconcileBatch(context.Background(), ""); err != nil {
				t.Fatal(err)
			}
			var charge model.TeamGenerationCharge
			if err := db.First(&charge, "id = ?", "charge").Error; err != nil || charge.Status != "refunded" {
				t.Fatalf("no-connection team charge was not automatically refunded: status=%s err=%v", charge.Status, err)
			}
		})
	}
}
