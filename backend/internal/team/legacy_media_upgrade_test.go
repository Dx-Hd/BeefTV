package team

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
)

func TestLegacyDirectMediaUpgradeFencesCancelledRefund(t *testing.T) {
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	for _, kind := range []string{"image", "audio", "video"} {
		for _, history := range []string{"route_present", "route_missing"} {
			t.Run(kind+"/"+history, func(t *testing.T) {
				entered, release := make(chan struct{}), make(chan struct{})
				upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
					if r.Method != http.MethodPost {
						http.NotFound(w, r)
						return
					}
					_, _ = io.Copy(io.Discard, r.Body)
					close(entered)
					<-release
					_, _ = w.Write([]byte(`{"id":"legacy-upstream-task"}`))
				}))
				t.Cleanup(upstream.Close)
				defer close(release)
				teams, db, group, owner := fixture(t)
				_, invite, err := teams.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
				if err != nil {
					t.Fatal(err)
				}
				_, token, err := teams.Join(invite, "legacy-worker", "fixture", "a-secure-passphrase")
				if err != nil {
					t.Fatal(err)
				}
				repo := repository.New(db)
				svc := app.NewLocal(repo, t.TempDir())
				t.Cleanup(func() { _ = svc.Close() })
				protocol := map[string]string{"image": "openai-image", "audio": "openai-audio", "video": "newapi-channel-2"}[kind]
				config, _ := json.Marshal(map[string]any{kind + "Model": "fixture::model", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture", "models": []string{"model"}, "modelProfiles": []any{map[string]any{"model": "model", "capability": kind, "protocol": protocol}}}}})
				if err := svc.SaveLocalModelConfig(config); err != nil {
					t.Fatal(err)
				}
				meta := map[string]any{"model": "fixture::model", "prompt": "fixture"}
				pricing := points.New(db)
				switch kind {
				case "image":
					meta["size"], meta["quality"], meta["count"] = "1024x1024", "standard", "1"
					if _, err := pricing.SaveImageRates(0, []points.ImageRate{{ModelKey: "fixture::model", Size: "1024x1024", Quality: "standard", PointsPerImage: 8, APICostMicros: 400000}}, "owner"); err != nil {
						t.Fatal(err)
					}
				case "audio":
					meta["audioVoice"], meta["audioFormat"] = "alloy", "wav"
					if _, err := pricing.SaveAudioRates(0, []points.AudioRate{{ModelKey: "fixture::model", Voice: "alloy", Format: "wav", PointsPerThousand: 1000, APICostMicrosPerThousand: 200000}}, "owner"); err != nil {
						t.Fatal(err)
					}
				case "video":
					meta["size"], meta["seconds"], meta["vquality"], meta["generateAudio"] = "16:9", "15", "720p", false
					if _, err := pricing.Save(0, []points.Rate{{ModelKey: "fixture::model", Resolution: "720p", PointsPerSecond: 2, APICostMicros: 550000}}, "owner"); err != nil {
						t.Fatal(err)
					}
				}
				if _, _, err := teams.GrantPoints(group.ID, owner, "fund", 500, ""); err != nil {
					t.Fatal(err)
				}
				workspace := NewCanvasWorkspace(db, svc.CanvasService(), svc.ResourceService(), svc)
				document, _ := json.Marshal(map[string]any{"id": "canvas", "revision": 0, "title": "fixture", "nodes": []any{map[string]any{"id": "node", "type": kind, "metadata": meta}, map[string]any{"id": "unsent", "type": kind, "metadata": meta}}, "connections": []any{}})
				if _, err := workspace.CreateCanvas(token, document); err != nil {
					t.Fatal(err)
				}
				generation := NewGeneration(db, svc, svc.TaskService())
				quote, err := generation.Quote(token, "canvas", "node")
				if err != nil {
					t.Fatal(err)
				}
				charge, _, err := generation.Submit(token, GenerationRequest{OperationID: "submit", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision})
				if err != nil {
					t.Fatal(err)
				}
				unsentQuote, err := generation.Quote(token, "canvas", "unsent")
				if err != nil {
					t.Fatal(err)
				}
				unsent, _, err := generation.Submit(token, GenerationRequest{OperationID: "unsent", CanvasID: unsentQuote.CanvasID, NodeID: unsentQuote.NodeID, CanvasRevision: unsentQuote.CanvasRevision, ConfigRevision: unsentQuote.ConfigRevision, RateRevision: unsentQuote.Pricing.RateRevision})
				if err != nil {
					t.Fatal(err)
				}
				now := time.Now()
				if err := db.Model(&model.Task{}).Where("id = ?", charge.TaskID).Updates(map[string]any{"status": model.TaskStatusRunning, "started_at": now, "lease_owner": "legacy-worker", "lease_expires_at": now.Add(time.Minute)}).Error; err != nil {
					t.Fatal(err)
				}
				attempt := &model.RouteAttempt{ID: "legacy-attempt", TaskID: charge.TaskID, RouteRun: charge.RouteRun, AttemptNumber: 1, ChannelID: "fixture", Status: "selected", DispatchState: "not_sent", StartedAt: now}
				if err := repo.CreateRouteAttempt(attempt); err != nil {
					t.Fatal(err)
				}
				if err := modelcatalog.MarkRouteAttemptDispatching(repo, attempt); err != nil {
					t.Fatal(err)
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
				path := map[string]string{"image": "/v1/images/generations", "audio": "/v1/audio/speech", "video": "/v1/video/generations"}[kind]
				ctx, cancel := context.WithCancel(context.Background())
				req, err := http.NewRequestWithContext(ctx, http.MethodPost, upstream.URL+path, bytes.NewBufferString(`{"fixture":true}`))
				if err != nil {
					t.Fatal(err)
				}
				done := make(chan error, 1)
				go func() {
					response, err := upstream.Client().Do(req)
					if response != nil {
						_ = response.Body.Close()
					}
					done <- err
				}()
				select {
				case <-entered:
				case <-time.After(5 * time.Second):
					cancel()
					t.Fatal("fake upstream did not receive the legacy POST")
				}
				cancel()
				if err := <-done; err == nil {
					t.Fatal("legacy local wait should end while fake upstream continues")
				}
				if history == "route_missing" {
					for _, sql := range []string{"DROP TABLE route_attempts", "DROP TABLE api_call_logs"} {
						if err := db.Exec(sql).Error; err != nil {
							t.Fatal(err)
						}
					}
					if err := db.Exec("UPDATE tasks SET route_run = NULL WHERE id = ?", charge.TaskID).Error; err != nil {
						t.Fatal(err)
					}
				}
				if err := database.MigrateLocalSchema(db); err != nil {
					t.Fatal(err)
				}
				var marker model.ImageSubmission
				markerID := attempt.ID
				if history == "route_missing" {
					markerID = "legacy-team-" + charge.ID
				}
				if err := db.First(&marker, "attempt_id = ?", markerID).Error; err != nil || marker.TeamSendState != model.TeamSendUncertain || marker.RequestCipher != "" {
					t.Fatalf("legacy send marker: state=%s cipher=%t err=%v", marker.TeamSendState, marker.RequestCipher != "", err)
				}
				cancelled, err := generation.Cancel(context.Background(), token, charge.TaskID)
				if err != nil {
					t.Fatal(err)
				}
				_, refundErr := teams.ResolveGeneration(group.ID, charge.ID, owner, "refunded", "legacy fixture review")
				var stored model.TeamGenerationCharge
				if err := db.First(&stored, "id = ?", charge.ID).Error; err != nil {
					t.Fatal(err)
				}
				if cancelled.Task != model.TaskStatusCancelled || cancelled.Charge.Status != "reserved" || !errors.Is(refundErr, ErrGenerationReview) || stored.Status != "reserved" {
					t.Fatalf("legacy %s refund escaped: cancelled=%s cancel_charge=%s refund=%v stored=%s", kind, cancelled.Task, cancelled.Charge.Status, refundErr, stored.Status)
				}
				unsentResult, err := generation.Cancel(context.Background(), token, unsent.TaskID)
				if err != nil || unsentResult.Task != model.TaskStatusCancelled || unsentResult.Charge.Status != "refunded" {
					t.Fatalf("unsent %s was not automatically refunded: result=%+v err=%v", kind, unsentResult, err)
				}
				var unsentMarkers int64
				if err := db.Model(&model.ImageSubmission{}).Where("task_id = ?", unsent.TaskID).Count(&unsentMarkers).Error; err != nil || unsentMarkers != 0 {
					t.Fatalf("unstarted %s acquired a send marker: count=%d err=%v", kind, unsentMarkers, err)
				}
			})
		}
	}
}
