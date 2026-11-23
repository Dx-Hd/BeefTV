package app

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/team"
)

func TestTeamDirectAudioVideoCancelledRequestFencesRefund(t *testing.T) {
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	for _, tc := range []struct{ kind, protocol, path, modelName string }{
		{"audio", "openai-audio", "/v1/audio/speech", "model"},
		{"video", "newapi-channel-2", "/v1/video/generations", "model"},
		{"video", "newapi", "/v1/videos", "seedance-2.0-gz"},
		{"video", "newapi", "/v1/videos", "seedance-2.5-gz"},
	} {
		t.Run(tc.protocol+"/"+tc.modelName, func(t *testing.T) {
			kind, protocol, modelName := tc.kind, tc.protocol, tc.modelName
			modelKey := "fixture::" + modelName
			entered, disconnected, release, finished := make(chan struct{}), make(chan struct{}), make(chan struct{}), make(chan struct{})
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.Method != http.MethodPost || r.URL.Path != tc.path {
					http.NotFound(w, r)
					return
				}
				if protocol == "newapi" {
					if err := r.ParseMultipartForm(1 << 20); err != nil || r.FormValue("model") != modelName || r.FormValue("seconds") != "15" || r.FormValue("resolution_name") != "720p" || r.FormValue("aspect_ratio") != "16:9" || r.FormValue("generate_audio") != "false" {
						t.Error("unexpected NewAPI video request")
					}
				} else {
					_, _ = io.Copy(io.Discard, r.Body)
				}
				close(entered)
				go func() { <-r.Context().Done(); close(disconnected) }()
				<-release
				close(finished)
			}))
			t.Cleanup(server.Close)
			released := false
			defer func() {
				if !released {
					close(release)
				}
			}()
			dir := t.TempDir()
			svc, db := newManagedImageDirectService(t, filepath.Join(dir, "fixture.db"), dir)
			pool, err := db.DB()
			if err != nil {
				t.Fatal(err)
			}
			pool.SetMaxOpenConns(1)
			t.Cleanup(func() { closeDB(t, db) })
			t.Cleanup(func() { _ = svc.Close() })
			if err := db.Create(&model.Workspace{ID: "owner", Name: "fixture"}).Error; err != nil {
				t.Fatal(err)
			}
			teams := team.New(db)
			group, err := teams.Create("owner", "fixture")
			if err != nil {
				t.Fatal(err)
			}
			owner := team.Principal{WorkspaceID: "owner"}
			_, invitation, err := teams.Invite(group.ID, owner, team.RoleEditor, time.Now().Add(time.Hour))
			if err != nil {
				t.Fatal(err)
			}
			_, token, err := teams.Join(invitation, "fixture", "fixture", "fixture-password")
			if err != nil {
				t.Fatal(err)
			}
			config, _ := json.Marshal(map[string]any{kind + "Model": modelKey, "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": server.URL + "/v1", "apiKey": "fixture", "models": []string{modelName}, "modelProfiles": []any{map[string]any{"model": modelName, "capability": kind, "protocol": protocol}}}}})
			if err := svc.SaveLocalModelConfig(config); err != nil {
				t.Fatal(err)
			}
			meta := map[string]any{"model": modelKey, "prompt": "fixture"}
			pricing := points.New(db)
			if kind == "audio" {
				meta["audioVoice"], meta["audioFormat"] = "alloy", "wav"
				if _, err := pricing.SaveAudioRates(0, []points.AudioRate{{ModelKey: modelKey, Voice: "alloy", Format: "wav", PointsPerThousand: 1000, APICostMicrosPerThousand: 200000}}, "owner"); err != nil {
					t.Fatal(err)
				}
			} else {
				meta["size"], meta["seconds"], meta["vquality"], meta["generateAudio"] = "16:9", "15", "720p", false
				if _, err := pricing.Save(0, []points.Rate{{ModelKey: modelKey, Resolution: "720p", PointsPerSecond: 2, APICostMicros: 550000}}, "owner"); err != nil {
					t.Fatal(err)
				}
			}
			if _, _, err := teams.GrantPoints(group.ID, owner, "fixture-fund", 500, ""); err != nil {
				t.Fatal(err)
			}
			workspace := team.NewCanvasWorkspace(db, svc.CanvasService(), svc.ResourceService(), svc)
			document, _ := json.Marshal(map[string]any{"id": "canvas", "revision": 0, "title": "fixture", "nodes": []any{map[string]any{"id": "node", "type": kind, "metadata": meta}}, "connections": []any{}})
			if _, err := workspace.CreateCanvas(token, document); err != nil {
				t.Fatal(err)
			}
			generation := team.NewGeneration(db, svc, svc.TaskService())
			if protocol == "newapi" {
				catalog, err := generation.ModelCatalog(token, group.ID)
				if err != nil || len(catalog.Models) != 1 || catalog.Models[0].ModelKey != modelKey || string(catalog.Models[0].Protocol) != protocol {
					t.Fatalf("NewAPI model missing from team catalog: %v", err)
				}
				refs := catalog.Models[0].CapabilityConfig.Video.References
				if refs.MaxImages != 1 || refs.MaxVideos != 0 || refs.MaxAudios != 0 {
					t.Fatalf("catalog advertises references unsupported by the saved adapter: %+v", refs)
				}
			}
			quote, err := generation.Quote(token, "canvas", "node")
			if err != nil {
				t.Fatalf("quote: %v", err)
			}
			charge, replayed, err := generation.Submit(token, team.GenerationRequest{OperationID: "fixture-operation", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision})
			if err != nil || replayed || charge.Points <= 0 {
				t.Fatalf("submit: replayed=%t points=%d err=%v", replayed, charge.Points, err)
			}
			svc.StartWorker()
			t.Cleanup(func() {
				ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
				defer cancel()
				if err := svc.StopWorker(ctx); err != nil {
					t.Errorf("stop isolated worker: %v", err)
				}
			})
			select {
			case <-entered:
			case <-time.After(20 * time.Second):
				var current model.Task
				_ = db.Select("status", "stage", "error_code").First(&current, "id = ?", charge.TaskID).Error
				t.Fatalf("fake upstream did not receive create: status=%s stage=%s code=%s", current.Status, current.Stage, current.ErrorCode)
			}
			cancelled, err := generation.Cancel(context.Background(), token, charge.TaskID)
			if err != nil {
				t.Fatalf("team cancel: %v", err)
			}
			select {
			case <-disconnected:
			case <-time.After(5 * time.Second):
				t.Fatal("local create request did not disconnect after team cancellation")
			}
			select {
			case <-finished:
				t.Fatal("fake upstream completed before refund")
			default:
			}
			_, refundErr := teams.ResolveGeneration(group.ID, charge.ID, owner, "refunded", "synthetic review")
			var stored model.TeamGenerationCharge
			var account model.TeamPointAccount
			var task model.Task
			for _, query := range []struct {
				value  any
				clause string
				arg    any
			}{{&stored, "id = ?", charge.ID}, {&account, "team_id = ?", group.ID}, {&task, "id = ?", charge.TaskID}} {
				if err := db.First(query.value, query.clause, query.arg).Error; err != nil {
					t.Fatal(err)
				}
			}
			t.Logf("protocol=%s cancel_task=%s cancel_charge=%s task=%s charge=%s points=%d balance=%d refund_blocked=%t", protocol, cancelled.Task, cancelled.Charge.Status, task.Status, stored.Status, charge.Points, account.Balance, errors.Is(refundErr, team.ErrGenerationReview))
			close(release)
			released = true
			select {
			case <-finished:
				t.Log("fake upstream finished simulated generation after refund attempt")
			case <-time.After(5 * time.Second):
				t.Fatal("fake upstream did not finish")
			}
			if task.Status != model.TaskStatusCancelled {
				t.Fatalf("task was not cancelled: %s", task.Status)
			}
			if !errors.Is(refundErr, team.ErrGenerationReview) || stored.Status != "reserved" || account.Balance != 500-charge.Points {
				t.Errorf("refund allowed while fake upstream was still processing: err=%v charge=%s balance=%d", refundErr, stored.Status, account.Balance)
			}
		})
	}
}
