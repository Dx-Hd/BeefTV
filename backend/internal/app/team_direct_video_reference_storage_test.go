package app

import (
	"archive/zip"
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/referencestorage"
	"infinite-canvas/backend/internal/team"
)

func TestTeamDirectVideoUploadsLocalReferencesViaReferenceStorage(t *testing.T) {
	sourceManifest, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages", "newapi-video-generations-v1", "manifest.json"))
	if err != nil {
		t.Fatal(err)
	}
	manifestBytes, err := os.ReadFile(sourceManifest)
	if err != nil {
		t.Fatal(err)
	}
	pluginDir := t.TempDir()
	var archive bytes.Buffer
	zw := zip.NewWriter(&archive)
	entry, err := zw.Create("manifest.json")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := entry.Write(manifestBytes); err != nil {
		t.Fatal(err)
	}
	if err := zw.Close(); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(pluginDir, "newapi-video-generations-v1.beeftv-plugin"), archive.Bytes(), 0600); err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")

	movie, err := os.ReadFile(filepath.Join("testdata", "qa-grok-imagine-720square.mp4"))
	if err != nil {
		t.Fatal(err)
	}
	imgBytes, err := base64.StdEncoding.DecodeString("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=")
	if err != nil {
		t.Fatal(err)
	}
	imgBytes2 := append(append([]byte(nil), imgBytes...), 0)
	wavBytes := make([]byte, 44+32000)
	copy(wavBytes[0:], "RIFF")
	copy(wavBytes[8:], "WAVEfmt ")
	wavBytes[16] = 16
	wavBytes[20] = 1
	wavBytes[22] = 1
	copy(wavBytes[36:], "data")

	var storageMu sync.Mutex
	storedObjects := map[string][]byte{}
	puts, probes := 0, 0
	s3 := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.Method {
		case http.MethodPut:
			data, readErr := io.ReadAll(r.Body)
			if readErr != nil {
				w.WriteHeader(http.StatusInternalServerError)
				return
			}
			key := strings.TrimPrefix(r.URL.Path, "/fixture-bucket/")
			storageMu.Lock()
			puts++
			storedObjects[key] = data
			storageMu.Unlock()
			w.WriteHeader(http.StatusOK)
		case http.MethodGet:
			key := strings.TrimPrefix(r.URL.Path, "/public/")
			storageMu.Lock()
			probes++
			data, ok := storedObjects[key]
			storageMu.Unlock()
			if !ok {
				w.WriteHeader(http.StatusNotFound)
				return
			}
			w.WriteHeader(http.StatusOK)
			_, _ = w.Write(data)
		default:
			w.WriteHeader(http.StatusMethodNotAllowed)
		}
	}))
	t.Cleanup(s3.Close)

	var providerMu sync.Mutex
	var capturedBody map[string]any
	creates := 0
	var upstream *httptest.Server
	upstream = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.Method == http.MethodPost && r.URL.Path == "/v1/video/generations":
			var body map[string]any
			if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			providerMu.Lock()
			creates++
			capturedBody = body
			providerMu.Unlock()
			for _, field := range []string{"image_urls", "audio_urls"} {
				items, _ := body[field].([]any)
				for _, raw := range items {
					link, _ := raw.(string)
					if !strings.HasPrefix(link, s3.URL+"/public/") {
						w.Header().Set("Content-Type", "application/json")
						w.WriteHeader(http.StatusBadRequest)
						_, _ = w.Write([]byte(`{"code":"invalid_media_url","message":"reference image must be a valid public HTTPS URL or asset:// URI","data":null}`))
						return
					}
				}
			}
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"id":"synthetic-ref-task","status":"pending"}`))
		case r.Method == http.MethodGet && r.URL.Path == "/v1/video/generations/synthetic-ref-task":
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"status": "SUCCESS",
					"data":   map[string]any{"metadata": map[string]any{"url": upstream.URL + "/result.mp4"}},
				},
			})
		case r.Method == http.MethodGet && r.URL.Path == "/result.mp4":
			w.Header().Set("Content-Type", "video/mp4")
			_, _ = w.Write(movie)
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(upstream.Close)

	dir := t.TempDir()
	svc, db := newManagedImageDirectService(t, filepath.Join(dir, "fixture.db"), dir)
	pool, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	pool.SetMaxOpenConns(1)
	t.Cleanup(func() { closeDB(t, db) })
	t.Cleanup(func() { _ = svc.Close() })

	if _, err := referencestorage.Save(dir, referencestorage.Config{
		Enabled:         true,
		Endpoint:        s3.URL,
		Bucket:          "fixture-bucket",
		Region:          "auto",
		AccessKeyID:     "synthetic-access-key",
		SecretAccessKey: "synthetic-secret-key",
		PublicBaseURL:   s3.URL + "/public",
	}); err != nil {
		t.Fatalf("save reference storage: %v", err)
	}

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

	modelKey := "fixture::seedance-2.0-gz"
	configJSON, _ := json.Marshal(map[string]any{
		"videoModel": modelKey,
		"channels": []any{map[string]any{
			"id":      "fixture",
			"enabled": true,
			"baseUrl": upstream.URL + "/v1",
			"apiKey":  "synthetic-key",
			"models":  []string{"seedance-2.0-gz"},
			"modelProfiles": []any{map[string]any{
				"model":      "seedance-2.0-gz",
				"capability": "video",
				"protocol":   "newapi-channel-2",
			}},
		}},
	})
	if err := svc.SaveLocalModelConfig(configJSON); err != nil {
		t.Fatal(err)
	}
	pricing := points.New(db)
	if _, err := pricing.Save(0, []points.Rate{{
		ModelKey:             modelKey,
		Resolution:           "720p",
		PointsPerSecond:      27,
		APICostMicros:        550000,
		AllowPortrait:        true,
		AllowImageReferences: true,
		AllowAudioReferences: true,
		AllowGenerateAudio:   true,
	}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := teams.GrantPoints(group.ID, owner, "fixture-fund", 500, ""); err != nil {
		t.Fatal(err)
	}

	workspace := team.NewCanvasWorkspace(db, svc.CanvasService(), svc.ResourceService(), svc)
	uploadTeamResource := func(assetID, name, kind, mime string, data []byte, durationMs int64) string {
		t.Helper()
		res, uploadErr := svc.ResourceService().UploadLocalFile(group.ID, name, int64(len(data)), kind, 1, 1, durationMs, bytes.NewReader(data))
		if uploadErr != nil {
			t.Fatalf("upload %s: %v", name, uploadErr)
		}
		key := "resource:" + res.ID
		assetDoc, _ := json.Marshal(map[string]any{
			"id": assetID, "title": name, "kind": kind, "coverUrl": "", "tags": []string{},
			"data": map[string]any{"storageKey": key, "mimeType": mime, "width": 1, "height": 1, "bytes": len(data), "durationMs": durationMs},
		})
		if _, err := workspace.CreateAsset(token, assetDoc); err != nil {
			t.Fatalf("create asset %s: %v", assetID, err)
		}
		return key
	}
	imgKey1 := uploadTeamResource("asset-img-1", "a.png", "image", "image/png", imgBytes, 0)
	imgKey2 := uploadTeamResource("asset-img-2", "b.png", "image", "image/png", imgBytes2, 0)
	audKey := uploadTeamResource("asset-aud-1", "a.wav", "audio", "audio/wav", wavBytes, 3000)

	document, _ := json.Marshal(map[string]any{
		"id":       "canvas",
		"revision": 0,
		"title":    "fixture",
		"nodes": []any{
			map[string]any{"id": "img-1", "type": "image", "metadata": map[string]any{"storageKey": imgKey1, "assetId": "asset-img-1", "status": "success"}},
			map[string]any{"id": "img-2", "type": "image", "metadata": map[string]any{"storageKey": imgKey2, "assetId": "asset-img-2", "status": "success"}},
			map[string]any{"id": "aud-1", "type": "audio", "metadata": map[string]any{"storageKey": audKey, "assetId": "asset-aud-1", "status": "success"}},
			map[string]any{"id": "video-1", "type": "video", "metadata": map[string]any{
				"model": modelKey, "prompt": "参考 @图片1、@图片2 和 @音频1",
				"size": "9:16", "seconds": "10", "vquality": "720p", "generateAudio": true,
			}},
		},
		"connections": []any{
			map[string]any{"id": "e1", "fromNodeId": "img-1", "toNodeId": "video-1"},
			map[string]any{"id": "e2", "fromNodeId": "img-2", "toNodeId": "video-1"},
			map[string]any{"id": "e3", "fromNodeId": "aud-1", "toNodeId": "video-1"},
		},
	})
	if _, err := workspace.CreateCanvas(token, document); err != nil {
		t.Fatal(err)
	}

	gen := team.NewGeneration(db, svc, svc.TaskService())
	quote, err := gen.Quote(token, "canvas", "video-1")
	if err != nil {
		t.Fatalf("quote: %v", err)
	}
	if quote.Pricing.Points != 270 {
		t.Fatalf("quote points = %d, want 270", quote.Pricing.Points)
	}
	charge, replayed, err := gen.Submit(token, team.GenerationRequest{
		OperationID:    "fixture-op",
		CanvasID:       quote.CanvasID,
		NodeID:         quote.NodeID,
		CanvasRevision: quote.CanvasRevision,
		ConfigRevision: quote.ConfigRevision,
		RateRevision:   quote.Pricing.RateRevision,
	})
	if err != nil || replayed || charge.Points != 270 {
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

	var status team.GenerationStatus
	deadline := time.Now().Add(45 * time.Second)
	for time.Now().Before(deadline) {
		status, err = gen.Status(token, charge.ID)
		if err != nil {
			t.Fatal(err)
		}
		if status.Task == model.TaskStatusSucceeded || status.Task == model.TaskStatusFailed {
			break
		}
		time.Sleep(150 * time.Millisecond)
	}
	if status.Task != model.TaskStatusSucceeded || status.Charge.Status != "settled" {
		t.Fatalf("unexpected final status: task=%s charge=%s err=%s diag=%+v", status.Task, status.Charge.Status, status.Error, status.FailureDiagnostics)
	}
	providerMu.Lock()
	gotCreates, gotBody := creates, capturedBody
	providerMu.Unlock()
	if gotCreates != 1 {
		t.Fatalf("creates = %d, want 1", gotCreates)
	}
	if gotBody["model"] != "seedance-2.0-gz" || gotBody["seconds"] != "10" || gotBody["aspect_ratio"] != "9:16" || gotBody["resolution"] != "720p" || gotBody["generate_audio"] != true {
		t.Fatalf("unexpected wire body: %#v", gotBody)
	}
	imageURLs, _ := gotBody["image_urls"].([]any)
	audioURLs, _ := gotBody["audio_urls"].([]any)
	if len(imageURLs) != 2 || len(audioURLs) != 1 {
		t.Fatalf("unexpected reference urls: images=%#v audios=%#v", imageURLs, audioURLs)
	}
	storageMu.Lock()
	gotPuts, gotProbes := puts, probes
	storageMu.Unlock()
	if gotPuts != 3 || gotProbes != 3 {
		t.Fatalf("expected 3 S3 uploads and 3 readability probes, got puts=%d probes=%d", gotPuts, gotProbes)
	}
	var account model.TeamPointAccount
	if err := db.First(&account, "team_id = ?", group.ID).Error; err != nil {
		t.Fatal(err)
	}
	if account.Balance != 230 {
		t.Fatalf("balance = %d, want 230", account.Balance)
	}
}
