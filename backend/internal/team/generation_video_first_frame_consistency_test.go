package team

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
)

func TestTeamVideoNewAPIPlainReferenceConsistencyAndFirstFrameRejection(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	imageBytes, err := base64.StdEncoding.DecodeString("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=")
	if err != nil {
		t.Fatal(err)
	}
	videoBytes, err := os.ReadFile(filepath.Join("..", "app", "testdata", "reference-fragmented-30fps.mp4"))
	if err != nil {
		t.Fatal(err)
	}

	var mu sync.Mutex
	var capturedBody []byte
	var capturedContentType string
	var creates atomic.Int32
	var upstream *httptest.Server
	upstream = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.Method == http.MethodPost && r.URL.Path == "/v1/videos":
			body, err := io.ReadAll(r.Body)
			if err != nil {
				t.Error(err)
			}
			mu.Lock()
			capturedBody = body
			capturedContentType = r.Header.Get("Content-Type")
			mu.Unlock()
			creates.Add(1)
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{"id": "newapi-ref-task", "status": "completed", "video_url": upstream.URL + "/video.mp4"})
		case r.Method == http.MethodGet && r.URL.Path == "/v1/videos/newapi-ref-task":
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{"id": "newapi-ref-task", "status": "completed", "video_url": upstream.URL + "/video.mp4"})
		case r.Method == http.MethodGet && (r.URL.Path == "/video.mp4" || r.URL.Path == "/v1/videos/newapi-ref-task/content"):
			w.Header().Set("Content-Type", "video/mp4")
			_, _ = w.Write(videoBytes)
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(upstream.Close)

	s, db, group, owner := fixture(t)
	_, inviteA, err := s.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	memberA, tokenA, err := s.Join(inviteA, "member-a", "成员A", "a-secure-passphrase-1")
	if err != nil {
		t.Fatal(err)
	}
	_, inviteB, err := s.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, tokenB, err := s.Join(inviteB, "member-b", "成员B", "a-secure-passphrase-2")
	if err != nil {
		t.Fatal(err)
	}

	dataDir := t.TempDir()
	appService := app.NewLocal(repository.New(db), dataDir)
	t.Cleanup(func() { _ = appService.Close() })
	profile := modelcatalog.DefaultModelCapabilityConfigForModel("newapi", "veo-ref")
	profile.Video.References.MaxImages, profile.Video.References.MaxVideos, profile.Video.References.MaxAudios, profile.Video.References.TotalReferences = 9, 3, 3, 12
	cfgJSON, _ := json.Marshal(map[string]any{
		"videoModel": "newapi-ch::veo-ref",
		"channels": []any{map[string]any{
			"id":      "newapi-ch",
			"enabled": true,
			"baseUrl": upstream.URL + "/v1",
			"apiKey":  "fixture-key",
			"models":  []string{"veo-ref"},
			"modelProfiles": []any{map[string]any{
				"model":            "veo-ref",
				"capability":       "video",
				"protocol":         "newapi",
				"capabilityConfig": profile,
			}},
		}},
	})
	if err := appService.SaveLocalModelConfig(cfgJSON); err != nil {
		t.Fatal(err)
	}
	rate := points.Rate{
		ModelKey:             "newapi-ch::veo-ref",
		Resolution:           "720p",
		PointsPerSecond:      12,
		APICostMicros:        120000,
		AllowImageReferences: true,
		ReferenceRates: []points.VideoReferenceRate{{
			ReferenceImages: 1,
			GenerateAudio:   false,
			PointsPerSecond: 12,
			APICostMicros:   120000,
		}},
	}
	if _, err := points.New(db).Save(0, []points.Rate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := s.GrantPoints(group.ID, owner, "fund", 500, ""); err != nil {
		t.Fatal(err)
	}

	generation := NewGeneration(db, appService, appService.TaskService())
	catalog, err := generation.ModelCatalog(tokenA, group.ID)
	if err != nil || len(catalog.Models) != 1 {
		t.Fatalf("catalog = %+v err = %v", catalog, err)
	}
	projected := catalog.Models[0]
	if projected.SupportsFirstFrame == nil || *projected.SupportsFirstFrame {
		t.Fatalf("newapi model must project supportsFirstFrame=false, got %v", projected.SupportsFirstFrame)
	}
	if projected.CapabilityConfig == nil || projected.CapabilityConfig.Video == nil || projected.CapabilityConfig.Video.OperationFrameRoles != nil {
		t.Fatalf("newapi model must clear operationFrameRoles: %+v", projected.CapabilityConfig)
	}
	if projected.CapabilityConfig.Video.References.MaxImages != 1 {
		t.Fatalf("newapi model must retain maxImages=1 for plain ref, got %+v", projected.CapabilityConfig.Video.References)
	}

	if limits := projected.CanvasReferenceLimits; limits == nil || *limits != (CanvasReferenceLimits{MaxImages: 9, MaxVideos: 3, MaxAudios: 3, TotalReferences: 12}) {
		t.Fatalf("configured canvas reference limits = %+v", limits)
	}

	workspace := NewCanvasWorkspace(db, appService.CanvasService(), appService.ResourceService(), appService)
	for _, resourceID := range []string{"ref-img-1", "ref-img-2"} {
		objectKey := "users/" + group.ID + "/image/" + resourceID
		imgPath := filepath.Join(dataDir, "resources", filepath.FromSlash(objectKey))
		if err := os.MkdirAll(filepath.Dir(imgPath), 0700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(imgPath, imageBytes, 0600); err != nil {
			t.Fatal(err)
		}
		if err := db.Create(&model.Resource{ID: resourceID, UserID: group.ID, Kind: "image", Provider: "local", ObjectKey: objectKey, MimeType: "image/png", Status: model.ResourceStatusReady, Size: int64(len(imageBytes)), Width: 1, Height: 1}).Error; err != nil {
			t.Fatal(err)
		}
		assetRaw, _ := json.Marshal(map[string]any{"id": "asset-" + resourceID, "kind": "image", "title": resourceID, "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + resourceID, "mimeType": "image/png", "bytes": len(imageBytes), "width": 1, "height": 1}})
		if _, err := workspace.CreateAsset(tokenA, assetRaw); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := workspace.CreateCanvas(tokenA, json.RawMessage(`{"id":"newapi-canvas","revision":0,"title":"普通参考图视频","nodes":[{"id":"img-1","type":"image","metadata":{"status":"success","assetId":"asset-ref-img-1","storageKey":"resource:ref-img-1"}},{"id":"video-first","type":"video","metadata":{"model":"newapi-ch::veo-ref","prompt":"指定首帧应被拒绝","size":"16:9","seconds":"5","vquality":"720p","generateAudio":false,"videoEditOperation":"image_to_video","videoStartFrameNodeId":"img-1"}},{"id":"video-plain","type":"video","metadata":{"model":"newapi-ch::veo-ref","prompt":"根据@图片1生成海浪动画","size":"16:9","seconds":"5","vquality":"720p","generateAudio":false}}],"connections":[{"id":"e-first","fromNodeId":"img-1","toNodeId":"video-first"},{"id":"e-plain","fromNodeId":"img-1","toNodeId":"video-plain"}]}`)); err != nil {
		t.Fatal(err)
	}

	if _, err := generation.Quote(tokenA, "newapi-canvas", "video-first"); !errors.Is(err, ErrGenerationMode) {
		t.Fatalf("expected ErrGenerationMode when explicit videoStartFrameNodeId is set on non-first-frame model, got %v", err)
	}

	quote, err := generation.Quote(tokenA, "newapi-canvas", "video-plain")
	if err != nil {
		t.Fatalf("plain ref quote failed: %v", err)
	}
	if quote.Pricing.Points != 60 || quote.Pricing.ReferenceImages != 1 {
		t.Fatalf("expected 60 pts with 1 reference image, got %+v", quote.Pricing)
	}
	t.Run("multiple canvas references fail before billing", func(t *testing.T) {
		raw := json.RawMessage(`{"id":"multi-canvas","revision":0,"title":"双参考连线","nodes":[
			{"id":"img-1","type":"image","metadata":{"status":"success","assetId":"asset-ref-img-1","storageKey":"resource:ref-img-1"}},
			{"id":"img-2","type":"image","metadata":{"status":"success","assetId":"asset-ref-img-2","storageKey":"resource:ref-img-2"}},
			{"id":"vid","type":"video","metadata":{"model":"newapi-ch::veo-ref","prompt":"组合两张图","size":"16:9","seconds":"5","vquality":"720p","generateAudio":false}}],
			"connections":[{"id":"e1","fromNodeId":"img-1","toNodeId":"vid"},{"id":"e2","fromNodeId":"img-2","toNodeId":"vid"}]}`)
		if _, err := workspace.CreateCanvas(tokenA, raw); err != nil {
			t.Fatal(err)
		}
		check := func(err error) {
			t.Helper()
			var problem *operations.Error
			if !errors.As(err, &problem) || problem.Reason != "team_video_references_unsupported" || !strings.Contains(problem.Message, "引用了 2 张图") || !strings.Contains(problem.Message, "最多可发送 1 张图") {
				t.Fatalf("expected a two-image protocol limit error, got %v", err)
			}
		}
		_, err := generation.Quote(tokenA, "multi-canvas", "vid")
		check(err)
		_, _, err = generation.Submit(tokenA, GenerationRequest{OperationID: "multi-op", CanvasID: "multi-canvas", NodeID: "vid", CanvasRevision: 1, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision})
		check(err)
		view, err := s.PointAccount(group.ID, Principal{MemberID: memberA.ID})
		if err != nil || view.Account.Balance != 500 || creates.Load() != 0 {
			t.Fatalf("unsupported request changed balance or reached upstream: balance=%d creates=%d err=%v", view.Account.Balance, creates.Load(), err)
		}
		var charges int64
		if err := db.Model(&model.TeamGenerationCharge{}).Where("team_id = ?", group.ID).Count(&charges).Error; err != nil || charges != 0 {
			t.Fatalf("expected no generation reservations, got %d, err=%v", charges, err)
		}
	})
	charge, _, err := generation.Submit(tokenA, GenerationRequest{
		OperationID:    "newapi-plain-ref-op",
		CanvasID:       quote.CanvasID,
		NodeID:         quote.NodeID,
		CanvasRevision: quote.CanvasRevision,
		ConfigRevision: quote.ConfigRevision,
		RateRevision:   quote.Pricing.RateRevision,
	})
	if err != nil {
		t.Fatalf("plain ref submit failed: %v", err)
	}

	appService.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = appService.StopWorker(ctx)
	})

	deadline := time.Now().Add(20 * time.Second)
	var storageKey string
	for {
		var task model.Task
		if err := db.First(&task, "id = ?", charge.TaskID).Error; err != nil {
			t.Fatal(err)
		}
		if task.Status == model.TaskStatusFailed {
			t.Fatalf("generation failed: stage=%s error=%s", task.Stage, task.Error)
		}
		raw, err := workspace.Canvas(tokenB, "newapi-canvas")
		if err != nil {
			t.Fatal(err)
		}
		var doc struct {
			Nodes []struct {
				ID       string `json:"id"`
				Metadata struct {
					StorageKey string `json:"storageKey"`
				} `json:"metadata"`
			} `json:"nodes"`
		}
		if err := json.Unmarshal(raw, &doc); err != nil {
			t.Fatal(err)
		}
		for _, node := range doc.Nodes {
			if node.ID == "video-plain" {
				storageKey = node.Metadata.StorageKey
			}
		}
		if task.Status == model.TaskStatusSucceeded && strings.HasPrefix(storageKey, "resource:") {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("video not delivered to canvas: status=%s storageKey=%q", task.Status, storageKey)
		}
		time.Sleep(100 * time.Millisecond)
	}

	if creates.Load() != 1 {
		t.Fatalf("expected 1 upstream create call, got %d", creates.Load())
	}
	mu.Lock()
	bodyCopy := append([]byte(nil), capturedBody...)
	ctCopy := capturedContentType
	mu.Unlock()
	if !bytes.Contains(bodyCopy, imageBytes) && !strings.Contains(string(bodyCopy), base64.StdEncoding.EncodeToString(imageBytes)) {
		t.Fatalf("upstream did not receive plain reference image bytes (contentType=%s bodyLen=%d)", ctCopy, len(bodyCopy))
	}

	stream, err := workspace.OpenMedia(tokenB, strings.TrimPrefix(storageKey, "resource:"), "")
	if err != nil {
		t.Fatalf("member B OpenMedia failed: %v", err)
	}
	peerVideo, err := io.ReadAll(stream.Body)
	_ = stream.Body.Close()
	if err != nil || !bytes.Equal(peerVideo, videoBytes) {
		t.Fatalf("member B video mismatch: bytes=%d err=%v", len(peerVideo), err)
	}

	account, err := s.PointAccount(group.ID, Principal{MemberID: memberA.ID})
	if err != nil || account.Account.Balance != 440 {
		t.Fatalf("expected settled balance 440, got %+v err=%v", account, err)
	}
}
