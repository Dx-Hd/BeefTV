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

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
)

func TestTeamManagedNewAttemptDoesNotSendAfterUncertainAttempt(t *testing.T) {
	for _, previous := range []string{model.TeamSendNotSent, model.TeamSendUncertain} {
		t.Run(previous, func(t *testing.T) {
			f := newManagedRefundFixture(t, "image", "reserved", false)
			if err := f.db.Model(&model.ImageSubmission{}).Where("task_id = ?", f.task.ID).Update("team_send_state", previous).Error; err != nil {
				t.Fatal(err)
			}
			f.task.Status = model.TaskStatusRunning
			f.task.LeaseOwner = "fixture-worker"
			expires := time.Now().Add(time.Minute)
			f.task.LeaseExpiresAt = &expires
			if err := f.db.Save(&f.task).Error; err != nil {
				t.Fatal(err)
			}
			attempt := &model.RouteAttempt{ID: "next-attempt", TaskID: f.task.ID, RouteRun: f.task.RouteRun, AttemptNumber: 2, ChannelID: beeftv.ChannelID, Status: "selected", DispatchState: "not_sent", StartedAt: time.Now()}
			if err := f.db.Create(attempt).Error; err != nil {
				t.Fatal(err)
			}
			ctx := withProviderSubmissionKey(withProviderAnalytics(context.Background(), f.svc, f.task), attempt)
			ctx = context.WithValue(ctx, imageTaskContext{}, f.task)
			key := generation.SubmissionKeyFromContext(ctx)
			var posts atomic.Int32
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				w.Header().Set("Content-Type", "application/json")
				switch {
				case r.Method == http.MethodGet && r.URL.Path == "/v1/models":
					w.Header().Set(beeftv.MediaProtocolHeader, beeftv.MediaProtocolVersion)
					_ = json.NewEncoder(w).Encode(map[string]any{"media_protocol": beeftv.MediaDiscovery{Version: beeftv.MediaProtocolVersion, SupportedMediaTypes: []string{"image"}, TaskSubmitURL: "/v1/media/tasks", TaskQueryURLTemplate: "/v1/media/tasks/{task_ref}", UploadsURL: "/v1/media/uploads"}})
				case r.Method == http.MethodPost && r.URL.Path == "/v1/media/tasks":
					posts.Add(1)
					_ = json.NewEncoder(w).Encode(beeftv.MediaTask{TaskRef: key, MediaType: "image", Status: "failed", Error: &beeftv.MediaTaskError{Message: "synthetic response"}})
				default:
					t.Errorf("unexpected synthetic request %s %s", r.Method, r.URL.Path)
					http.NotFound(w, r)
				}
			}))
			defer server.Close()
			client := &beeftv.MediaClient{BaseURL: server.URL, APIKey: "fixture", AllowHTTPTest: true, State: f.svc.mediaAttempts().ManagedPort()}
			_, err := client.Execute(ctx, beeftv.MediaRequest{TaskRef: key, MediaType: "image", Model: "fixture", Operation: "generate"}, nil)
			if previous == model.TeamSendNotSent {
				if posts.Load() != 1 {
					t.Fatalf("definitely unsent previous attempt blocked: posts=%d err=%v", posts.Load(), err)
				}
				return
			}
			var unknown generation.SubmissionUnknownError
			if !errors.As(err, &unknown) || posts.Load() != 0 {
				t.Fatalf("an uncertain earlier attempt admitted another send: posts=%d err=%v", posts.Load(), err)
			}
			f.checkCharge(t, "reserved", 90)
		})
	}
}

func TestTeamManagedExistingAttemptOnlyQueries(t *testing.T) {
	for _, accepted := range []bool{false, true} {
		t.Run(map[bool]string{false: "uncertain", true: "accepted"}[accepted], func(t *testing.T) {
			f := newManagedRefundFixture(t, "image", "reserved", false)
			if err := f.db.Model(&model.ImageSubmission{}).Where("task_id = ?", f.task.ID).Updates(map[string]any{"response_accepted": accepted, "team_send_state": model.TeamSendUncertain}).Error; err != nil {
				t.Fatal(err)
			}
			attempt, err := f.svc.repo.LatestRouteAttempt(f.task.ID)
			if err != nil {
				t.Fatal(err)
			}
			ctx := withProviderSubmissionKey(withProviderAnalytics(context.Background(), f.svc, f.task), attempt)
			ctx = context.WithValue(ctx, imageTaskContext{}, f.task)
			var gets, posts atomic.Int32
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.Method == http.MethodGet && r.URL.Path == "/v1/media/tasks/original-ref-0001" {
					gets.Add(1)
					_ = json.NewEncoder(w).Encode(beeftv.MediaTask{TaskRef: "original-ref-0001", MediaType: "image", Status: "failed", Error: &beeftv.MediaTaskError{Message: "synthetic response"}})
					return
				}
				if r.Method == http.MethodPost {
					posts.Add(1)
				}
				t.Errorf("unexpected synthetic request %s %s", r.Method, r.URL.Path)
				http.NotFound(w, r)
			}))
			defer server.Close()
			client := &beeftv.MediaClient{BaseURL: server.URL, APIKey: "fixture", AllowHTTPTest: true, State: f.svc.mediaAttempts().ManagedPort()}
			_, _ = client.Execute(ctx, beeftv.MediaRequest{TaskRef: "original-ref-0001", MediaType: "image"}, nil)
			if gets.Load() != 1 || posts.Load() != 0 {
				t.Fatalf("existing attempt was not queried exactly once: gets=%d posts=%d", gets.Load(), posts.Load())
			}
			f.checkCharge(t, "reserved", 90)
		})
	}
}
