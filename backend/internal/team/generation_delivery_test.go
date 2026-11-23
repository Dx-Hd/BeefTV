package team

import (
	"bytes"
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
)

func TestTeamVideoGenerationDeliversToCanvasAndSettles(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	video, err := os.ReadFile(filepath.Join("..", "app", "testdata", "reference-fragmented-30fps.mp4"))
	if err != nil {
		t.Fatal(err)
	}
	var upstream *httptest.Server
	var creates atomic.Int32
	upstream = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.Method == http.MethodPost && r.URL.Path == "/v1/video/generations":
			creates.Add(1)
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{"id": "fixture-video", "status": "completed", "video_url": upstream.URL + "/video.mp4"})
		case r.Method == http.MethodGet && r.URL.Path == "/video.mp4":
			w.Header().Set("Content-Type", "video/mp4")
			_, _ = w.Write(video)
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(upstream.Close)
	s, db, group, owner := fixture(t)
	_, invite, err := s.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := s.Join(invite, "delivery", "编辑", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	appService := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = appService.Close() })
	config, _ := json.Marshal(map[string]any{"videoModel": "test::video", "channels": []any{map[string]any{"id": "test", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture", "models": []string{"video"}, "modelProfiles": []any{map[string]any{"model": "video", "capability": "video", "protocol": "newapi-channel-2"}}}}})
	if err := appService.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	workspace := NewCanvasWorkspace(db, appService.CanvasService(), appService.ResourceService(), appService)
	if _, err := workspace.CreateCanvas(token, json.RawMessage(`{"id":"delivery-canvas","revision":0,"title":"视频","nodes":[{"id":"video","type":"video","metadata":{"model":"test::video","prompt":"scene","size":"16:9","seconds":"15","vquality":"720p","generateAudio":false}}],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(db).Save(0, []points.Rate{{ModelKey: "test::video", Resolution: "720p", PointsPerSecond: 27, APICostMicros: 550000}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := s.GrantPoints(group.ID, owner, "fund", 500, ""); err != nil {
		t.Fatal(err)
	}
	generation := NewGeneration(db, appService, appService.TaskService())
	quote, err := generation.Quote(token, "delivery-canvas", "video")
	if err != nil {
		t.Fatal(err)
	}
	charge, _, err := generation.Submit(token, GenerationRequest{OperationID: "delivery-submit", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision})
	if err != nil {
		t.Fatal(err)
	}
	appService.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = appService.StopWorker(ctx)
	})
	deadline := time.Now().Add(20 * time.Second)
	var storage string
	for {
		var task model.Task
		if err := db.First(&task, "id = ?", charge.TaskID).Error; err != nil {
			t.Fatal(err)
		}
		if task.Status == model.TaskStatusFailed {
			t.Fatalf("fixture generation failed: stage=%s error=%s", task.Stage, task.Error)
		}
		raw, err := workspace.Canvas(token, "delivery-canvas")
		if err != nil {
			t.Fatal(err)
		}
		var doc struct {
			Nodes []struct {
				Metadata struct {
					StorageKey string `json:"storageKey"`
				} `json:"metadata"`
			} `json:"nodes"`
		}
		if err := json.Unmarshal(raw, &doc); err != nil {
			t.Fatal(err)
		}
		if len(doc.Nodes) == 1 {
			storage = doc.Nodes[0].Metadata.StorageKey
		}
		if task.Status == model.TaskStatusSucceeded && strings.HasPrefix(storage, "resource:") {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("video not bound to canvas: status=%s stage=%s storage=%q", task.Status, task.Stage, storage)
		}
		time.Sleep(100 * time.Millisecond)
	}
	stream, err := workspace.OpenMedia(token, strings.TrimPrefix(storage, "resource:"), "")
	if err != nil {
		t.Fatal(err)
	}
	delivered, err := io.ReadAll(stream.Body)
	_ = stream.Body.Close()
	if err != nil || !bytes.Equal(delivered, video) {
		t.Fatalf("team media differs from generated video: bytes=%d err=%v", len(delivered), err)
	}
	account, err := s.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 95 {
		t.Fatalf("settled account: %+v %v", account, err)
	}
	status, err := generation.Status(token, charge.ID)
	if err != nil || status.Charge.Status != "settled" || status.Task != model.TaskStatusSucceeded || status.Outcome == nil || status.Outcome.Phase != "ready" {
		t.Fatalf("settled generation: %+v %v", status, err)
	}
	resultJSON, err := json.Marshal(map[string]string{"video": storage})
	if err != nil {
		t.Fatal(err)
	}
	pending := model.Task{ID: "delivery-recovery", UserID: group.ID, ProjectID: "delivery-canvas", Type: "canvas_video", Status: model.TaskStatusSucceeded, Stage: "delivery_timed_out", ResultJSON: string(resultJSON), RouteRun: 1}
	pendingCharge := model.TeamGenerationCharge{ID: "delivery-recovery-charge", TeamID: group.ID, MemberID: charge.MemberID, OperationID: "delivery-recovery-op", RequestHash: "fixture", CanvasID: "delivery-canvas", NodeID: "recovery-node", TaskID: pending.ID, Status: "settled", RouteRun: 1}
	if err := db.Create(&pending).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&pendingCharge).Error; err != nil {
		t.Fatal(err)
	}
	before, err := generation.StatusByTask(token, pending.ID)
	if err != nil || before.Outcome == nil || before.Outcome.Phase != "retrievable" {
		t.Fatalf("paused delivery should require recovery: %+v %v", before, err)
	}
	for attempt := 0; attempt < 2; attempt++ {
		recovered, err := generation.RecoverDelivery(context.Background(), token, pending.ID)
		if err != nil || recovered.Outcome == nil || recovered.Outcome.Phase != "ready" || recovered.Charge.Status != "settled" {
			t.Fatalf("recover delivery %d: %+v %v", attempt, recovered, err)
		}
	}
	account, err = s.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 95 || creates.Load() != 1 {
		t.Fatalf("delivery recovery created a generation or changed points: account=%+v creates=%d err=%v", account.Account, creates.Load(), err)
	}
}
