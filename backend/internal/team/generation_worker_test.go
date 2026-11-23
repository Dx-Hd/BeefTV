package team

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/referencestorage"
	"infinite-canvas/backend/internal/repository"
)

func TestTeamGenerationWorkerSendsPricedAudio(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	wav := make([]byte, 44+16000)
	copy(wav, "RIFF")
	binary.LittleEndian.PutUint32(wav[4:], uint32(len(wav)-8))
	copy(wav[8:], "WAVEfmt ")
	binary.LittleEndian.PutUint32(wav[16:], 16)
	binary.LittleEndian.PutUint16(wav[20:], 1)
	binary.LittleEndian.PutUint16(wav[22:], 1)
	binary.LittleEndian.PutUint32(wav[24:], 8000)
	binary.LittleEndian.PutUint32(wav[28:], 16000)
	binary.LittleEndian.PutUint16(wav[32:], 2)
	binary.LittleEndian.PutUint16(wav[34:], 16)
	copy(wav[36:], "data")
	binary.LittleEndian.PutUint32(wav[40:], 16000)
	requests := make(chan map[string]any, 1)
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost || r.URL.Path != "/v1/audio/speech" {
			http.NotFound(w, r)
			return
		}
		var request map[string]any
		if err := json.NewDecoder(r.Body).Decode(&request); err != nil {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		requests <- request
		w.Header().Set("Content-Type", "audio/wav")
		_, _ = w.Write(wav)
	}))
	t.Cleanup(upstream.Close)
	s, db, group, owner := fixture(t)
	_, invite, err := s.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := s.Join(invite, "audio-worker", "编辑", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	appService := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = appService.Close() })
	config, _ := json.Marshal(map[string]any{"audioModel": "fixture::speech", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture", "models": []string{"speech"}, "modelProfiles": []any{map[string]any{"model": "speech", "capability": "audio", "protocol": "openai-audio"}}}}})
	if err := appService.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	workspace := NewCanvasWorkspace(db, appService.CanvasService(), appService.ResourceService(), appService)
	if _, err := workspace.CreateCanvas(token, json.RawMessage(`{"id":"audio-canvas","revision":0,"title":"配音","nodes":[{"id":"audio","type":"audio","metadata":{"model":"fixture::speech","prompt":"你好🙂","audioVoice":"alloy","audioFormat":"wav","audioSpeed":"1.5"}}],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(db).SaveAudioRates(0, []points.AudioRate{{ModelKey: "fixture::speech", Voice: "alloy", Format: "wav", PointsPerThousand: 1000, APICostMicrosPerThousand: 200000, AdvancedRates: []points.AudioAdvancedRate{{AudioSpeed: "1.5", AudioPitch: "0", AudioVolume: "1", PointsPerThousand: 2000, APICostMicrosPerThousand: 400000}}}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := s.GrantPoints(group.ID, owner, "audio-fund", 20, ""); err != nil {
		t.Fatal(err)
	}
	generation := NewGeneration(db, appService, appService.TaskService())
	quote, err := generation.Quote(token, "audio-canvas", "audio")
	if err != nil || quote.Pricing.Points != 6 || quote.Pricing.TextCharacters != 3 || quote.Pricing.AudioSpeed != "1.5" {
		t.Fatalf("audio quote: %+v %v", quote, err)
	}
	charge, _, err := generation.Submit(token, GenerationRequest{OperationID: "audio-submit", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision})
	if err != nil {
		t.Fatal(err)
	}
	appService.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = appService.StopWorker(ctx)
	})
	select {
	case request := <-requests:
		if request["model"] != "speech" || request["input"] != "你好🙂" || request["voice"] != "alloy" || request["response_format"] != "wav" || request["speed"] != 1.5 {
			t.Fatalf("audio request differs from quote: %+v", request)
		}
	case <-time.After(12 * time.Second):
		var task model.Task
		_ = db.First(&task, "id = ?", charge.TaskID).Error
		t.Fatalf("worker did not submit audio: status=%s stage=%s error=%s", task.Status, task.Stage, task.Error)
	}
	ticker := time.NewTicker(100 * time.Millisecond)
	defer ticker.Stop()
	deadline := time.After(12 * time.Second)
	for {
		status, err := generation.Status(token, charge.ID)
		if err != nil {
			t.Fatal(err)
		}
		if status.Task == model.TaskStatusSucceeded {
			if status.Charge.Status != "settled" {
				t.Fatalf("audio charge not settled: %+v", status)
			}
			document, err := workspace.Canvas(token, "audio-canvas")
			if err != nil {
				t.Fatal(err)
			}
			if status.Outcome != nil && status.Outcome.Phase == "ready" && strings.Contains(string(document), `"storageKey":"resource:`) {
				break
			}
		}
		if status.Task == model.TaskStatusFailed || status.Task == model.TaskStatusCancelled {
			t.Fatalf("audio failed: %+v", status)
		}
		select {
		case <-ticker.C:
		case <-deadline:
			t.Fatalf("audio did not complete: %+v", status)
		}
	}
}

func TestTeamGenerationWorkerSendsPricedImage(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	requests := make(chan map[string]any, 1)
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost || r.URL.Path != "/v1/images/generations" {
			http.NotFound(w, r)
			return
		}
		var request map[string]any
		if err := json.NewDecoder(r.Body).Decode(&request); err != nil {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		requests <- request
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"data":[{"b64_json":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII="}]}`))
	}))
	t.Cleanup(upstream.Close)
	s, db, group, owner := fixture(t)
	_, invite, err := s.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := s.Join(invite, "image-worker", "编辑", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	appService := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = appService.Close() })
	config, _ := json.Marshal(map[string]any{"imageModel": "fixture::image", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture", "models": []string{"image"}, "modelProfiles": []any{map[string]any{"model": "image", "capability": "image", "protocol": "openai-image"}}}}})
	if err := appService.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	workspace := NewCanvasWorkspace(db, appService.CanvasService(), appService.ResourceService(), appService)
	if _, err := workspace.CreateCanvas(token, json.RawMessage(`{"id":"image-canvas","revision":0,"title":"图片","nodes":[{"id":"image","type":"image","metadata":{"model":"fixture::image","prompt":"fixture scene","size":"1024x1024","quality":"standard","count":"1"}}],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(db).SaveImageRates(0, []points.ImageRate{{ModelKey: "fixture::image", Size: "1024x1024", Quality: "standard", PointsPerImage: 8, APICostMicros: 400000}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := s.GrantPoints(group.ID, owner, "image-fund", 20, ""); err != nil {
		t.Fatal(err)
	}
	generation := NewGeneration(db, appService, appService.TaskService())
	quote, err := generation.Quote(token, "image-canvas", "image")
	if err != nil || quote.Pricing.Points != 8 {
		t.Fatalf("image quote: %+v %v", quote, err)
	}
	charge, _, err := generation.Submit(token, GenerationRequest{OperationID: "image-submit", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision})
	if err != nil {
		t.Fatal(err)
	}
	appService.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = appService.StopWorker(ctx)
	})
	select {
	case request := <-requests:
		if request["model"] != "image" || request["size"] != "1024x1024" || request["quality"] != "standard" || request["n"] != float64(1) {
			t.Fatalf("image request differs from quote: %+v", request)
		}
	case <-time.After(12 * time.Second):
		var task model.Task
		_ = db.First(&task, "id = ?", charge.TaskID).Error
		t.Fatalf("worker did not submit image: status=%s stage=%s error=%s", task.Status, task.Stage, task.Error)
	}
	ticker := time.NewTicker(100 * time.Millisecond)
	defer ticker.Stop()
	deadline := time.After(12 * time.Second)
	for {
		status, err := generation.Status(token, charge.ID)
		if err != nil {
			t.Fatal(err)
		}
		if status.Task == model.TaskStatusSucceeded {
			if status.Charge.Status != "settled" {
				t.Fatalf("image charge not settled: %+v", status)
			}
			document, err := workspace.Canvas(token, "image-canvas")
			if err != nil || !strings.Contains(string(document), `"storageKey":"resource:`) {
				t.Fatalf("image was not delivered to canvas: %s %v", document, err)
			}
			break
		}
		if status.Task == model.TaskStatusFailed || status.Task == model.TaskStatusCancelled {
			t.Fatalf("image failed: %+v", status)
		}
		select {
		case <-ticker.C:
		case <-deadline:
			t.Fatalf("image did not complete: %+v", status)
		}
	}
}

func TestTeamGenerationWorkerSendsPricedReferenceImage(t *testing.T) {
	for _, referenceCount := range []int{1, 2} {
		t.Run(fmt.Sprintf("references-%d", referenceCount), func(t *testing.T) {
			t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
			pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
			if err != nil {
				t.Fatal(err)
			}
			t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
			picture, err := base64.StdEncoding.DecodeString("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=")
			if err != nil {
				t.Fatal(err)
			}
			expectedImages := [][]byte{picture}
			if referenceCount == 2 {
				expectedImages = [][]byte{append(append([]byte(nil), picture...), 0), picture}
			}
			requests := make(chan error, 1)
			upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.Method != http.MethodPost || r.URL.Path != "/v1/images/edits" {
					requests <- fmt.Errorf("unexpected request %s %s", r.Method, r.URL.Path)
					return
				}
				if err := r.ParseMultipartForm(1 << 20); err != nil {
					requests <- err
					return
				}
				files := r.MultipartForm.File["image"]
				if len(files) != len(expectedImages) {
					requests <- fmt.Errorf("reference count %d, expected %d", len(files), len(expectedImages))
					return
				}
				for index, header := range files {
					file, err := header.Open()
					if err != nil {
						requests <- err
						return
					}
					got, err := io.ReadAll(file)
					_ = file.Close()
					if err != nil || !bytes.Equal(got, expectedImages[index]) {
						requests <- fmt.Errorf("reference %d content or order changed", index+1)
						return
					}
				}
				if r.FormValue("model") != "image" || r.FormValue("size") != "1024x1024" || r.FormValue("quality") != "standard" || r.FormValue("n") != "1" {
					requests <- errors.New("multipart parameters differed from quote")
					return
				}
				requests <- nil
				w.Header().Set("Content-Type", "application/json")
				_, _ = w.Write([]byte(`{"data":[{"b64_json":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII="}]}`))
			}))
			t.Cleanup(upstream.Close)
			s, db, group, owner := fixture(t)
			_, invite, err := s.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
			if err != nil {
				t.Fatal(err)
			}
			_, token, err := s.Join(invite, "image-edit-worker", "编辑", "a-secure-passphrase")
			if err != nil {
				t.Fatal(err)
			}
			appService := app.NewLocal(repository.New(db), t.TempDir())
			t.Cleanup(func() { _ = appService.Close() })
			config, _ := json.Marshal(map[string]any{"imageModel": "fixture::image", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture", "models": []string{"image"}, "modelProfiles": []any{map[string]any{"model": "image", "capability": "image", "protocol": "openai-image"}}}}})
			if err := appService.SaveLocalModelConfig(config); err != nil {
				t.Fatal(err)
			}
			workspace := NewCanvasWorkspace(db, appService.CanvasService(), appService.ResourceService(), appService)
			nodes, connections := []any{}, []any{}
			keys := []string{}
			for index := 0; index < referenceCount; index++ {
				data := picture
				if index == 1 {
					data = append(append([]byte(nil), picture...), 0)
				}
				resource, err := appService.ResourceService().UploadLocalFile(group.ID, "source.png", int64(len(data)), "image", 1, 1, 0, bytes.NewReader(data))
				if err != nil {
					t.Fatal(err)
				}
				assetID, nodeID := fmt.Sprintf("source-asset-%d", index), fmt.Sprintf("source-%d", index)
				asset, _ := json.Marshal(map[string]any{"id": assetID, "kind": "image", "title": "参考图", "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + resource.ID, "width": 1, "height": 1, "bytes": len(data), "mimeType": resource.MimeType}})
				if _, err := workspace.CreateAsset(token, asset); err != nil {
					t.Fatal(err)
				}
				nodes = append(nodes, map[string]any{"id": nodeID, "type": "image", "metadata": map[string]any{"status": "success", "assetId": assetID, "storageKey": "resource:" + resource.ID}})
				connections = append([]any{map[string]any{"id": nodeID + "-edge", "fromNodeId": nodeID, "toNodeId": "target"}}, connections...)
				keys = append([]string{"resource:" + resource.ID}, keys...)
			}
			nodes = append(nodes, map[string]any{"id": "target", "type": "image", "metadata": map[string]any{"model": "fixture::image", "prompt": "fixture edit", "size": "1024x1024", "quality": "standard", "count": "1"}})
			document, _ := json.Marshal(map[string]any{"id": "image-edit-canvas", "revision": 0, "title": "参考图", "nodes": nodes, "connections": connections})
			if _, err := workspace.CreateCanvas(token, document); err != nil {
				t.Fatal(err)
			}
			rate := points.ImageRate{ModelKey: "fixture::image", Size: "1024x1024", Quality: "standard", PointsPerImage: 8, APICostMicros: 400000}
			if _, err := points.New(db).SaveImageRates(0, []points.ImageRate{rate}, "owner"); err != nil {
				t.Fatal(err)
			}
			if _, _, err := s.GrantPoints(group.ID, owner, "image-edit-fund", 20, ""); err != nil {
				t.Fatal(err)
			}
			generation := NewGeneration(db, appService, appService.TaskService())
			if _, err := generation.Quote(token, "image-edit-canvas", "target"); !errors.Is(err, ErrGenerationPricing) {
				t.Fatalf("unconfirmed reference rate accepted: %v", err)
			}
			rate.AllowReferenceImage = true
			rate.ReferenceRates = []points.ImageReferenceRate{{ReferenceImages: 2, PointsPerImage: 12, APICostMicros: 700000}}
			wantPoints := int64(8)
			if referenceCount == 2 {
				wantPoints = 12
			}
			if _, err := points.New(db).SaveImageRates(1, []points.ImageRate{rate}, "owner"); err != nil {
				t.Fatal(err)
			}
			quote, err := generation.Quote(token, "image-edit-canvas", "target")
			if err != nil || quote.Pricing.Points != wantPoints || quote.Pricing.ReferenceImages != referenceCount {
				t.Fatalf("image reference quote: %+v %v", quote, err)
			}
			request := GenerationRequest{OperationID: "image-edit-submit", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision}
			charge, replayed, err := generation.Submit(token, request)
			if err != nil || replayed || charge.ImageReferenceSnapshot != model.TeamImageReferenceSnapshot(keys) || charge.Points != wantPoints {
				t.Fatalf("image edit admission: %+v %v", charge, err)
			}
			if again, replayed, err := generation.Submit(token, request); err != nil || !replayed || again.ID != charge.ID {
				t.Fatalf("image edit replay: %+v %v", again, err)
			}
			appService.StartWorker()
			t.Cleanup(func() {
				ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
				defer cancel()
				_ = appService.StopWorker(ctx)
			})
			select {
			case err := <-requests:
				if err != nil {
					t.Fatal(err)
				}
			case <-time.After(12 * time.Second):
				var task model.Task
				_ = db.First(&task, "id = ?", charge.TaskID).Error
				t.Fatalf("worker did not submit image edit: status=%s stage=%s error=%s", task.Status, task.Stage, task.Error)
			}
			deadline := time.After(12 * time.Second)
			ticker := time.NewTicker(100 * time.Millisecond)
			defer ticker.Stop()
			for {
				status, err := generation.Status(token, charge.ID)
				if err != nil {
					t.Fatal(err)
				}
				if status.Task == model.TaskStatusSucceeded {
					if status.Charge.Status != "settled" {
						t.Fatalf("image edit not settled: %+v", status)
					}
					costs, err := s.GenerationCosts(group.ID, owner, 0)
					if err != nil || len(costs) != 1 || !costs[0].ImageReference || costs[0].ReferenceImages != referenceCount {
						t.Fatalf("image reference missing from cost record: %+v %v", costs, err)
					}
					break
				}
				if status.Task == model.TaskStatusFailed || status.Task == model.TaskStatusCancelled {
					t.Fatalf("image edit failed: %+v", status)
				}
				select {
				case <-ticker.C:
				case <-deadline:
					t.Fatalf("image edit did not complete: %+v", status)
				}
			}
		})
	}
}

func TestTeamGenerationWorkerSendsMixedReferences(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	files := map[string][]byte{}
	var filesMu sync.Mutex
	requests := make(chan map[string]any, 1)
	var upstream *httptest.Server
	upstream = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.Method == http.MethodPut && strings.HasPrefix(r.URL.Path, "/fixture/beeftv/references/"):
			body, err := io.ReadAll(r.Body)
			if err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			filesMu.Lock()
			files[strings.TrimPrefix(r.URL.Path, "/fixture")] = body
			filesMu.Unlock()
		case r.Method == http.MethodGet && strings.HasPrefix(r.URL.Path, "/beeftv/references/"):
			filesMu.Lock()
			body, ok := files[r.URL.Path]
			filesMu.Unlock()
			if !ok {
				http.NotFound(w, r)
				return
			}
			_, _ = w.Write(body)
		case r.Method == http.MethodPost && r.URL.Path == "/v1/video/generations":
			var request map[string]any
			if err := json.NewDecoder(r.Body).Decode(&request); err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			requests <- request
			w.Header().Set("Content-Type", "application/json")
			w.WriteHeader(http.StatusBadRequest)
			_, _ = w.Write([]byte(`{"error":{"code":"fixture_rejected","message":"fixture only"}}`))
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(upstream.Close)
	s, db, group, owner := fixture(t)
	_, invitation, err := s.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := s.Join(invitation, "mixed-worker", "编辑", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	dir := t.TempDir()
	if _, err := referencestorage.Save(dir, referencestorage.Config{Enabled: true, Endpoint: upstream.URL, Bucket: "fixture", Region: "auto", AccessKeyID: "fixture", SecretAccessKey: "fixture", PublicBaseURL: upstream.URL}); err != nil {
		t.Fatal(err)
	}
	appService := app.NewLocal(repository.New(db), dir)
	t.Cleanup(func() { _ = appService.Close() })
	config, _ := json.Marshal(map[string]any{"videoModel": "fixture::video", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture", "models": []string{"video"}, "modelProfiles": []any{map[string]any{"model": "video", "capability": "video", "protocol": "newapi-channel-2"}}}}})
	if err := appService.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	picture, err := base64.StdEncoding.DecodeString("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=")
	if err != nil {
		t.Fatal(err)
	}
	video := []byte{0, 0, 0, 24, 'f', 't', 'y', 'p', 'm', 'p', '4', '2', 0, 0, 0, 0, 'm', 'p', '4', '2', 'i', 's', 'o', 'm'}
	audio := append([]byte("RIFF"), make([]byte, 4)...)
	audio = append(audio, []byte("WAVEfmt ")...)
	audio = append(audio, make([]byte, 32)...)
	workspace := NewCanvasWorkspace(db, appService.CanvasService(), appService.ResourceService(), appService)
	nodes := make([]any, 0, 4)
	connections := make([]any, 0, 3)
	for _, item := range []struct {
		id, kind, name string
		body           []byte
	}{
		{"i", "image", "fixture.png", picture},
		{"v", "video", "fixture.mp4", video},
		{"a", "audio", "fixture.wav", audio},
	} {
		resource, err := appService.ResourceService().UploadLocalFile(group.ID, item.name, int64(len(item.body)), item.kind, 1, 1, 2000, bytes.NewReader(item.body))
		if err != nil {
			t.Fatal(err)
		}
		assetID := "asset-" + item.id
		asset, _ := json.Marshal(map[string]any{"id": assetID, "kind": item.kind, "title": item.id, "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + resource.ID, "width": 1, "height": 1, "bytes": len(item.body), "mimeType": resource.MimeType}})
		if _, err := workspace.CreateAsset(token, asset); err != nil {
			t.Fatal(err)
		}
		nodes = append(nodes, map[string]any{"id": item.id, "type": item.kind, "metadata": map[string]any{"status": "success", "assetId": assetID, "storageKey": "resource:" + resource.ID}})
		connections = append(connections, map[string]any{"id": item.id + "-edge", "fromNodeId": item.id, "toNodeId": "target"})
	}
	nodes = append(nodes, map[string]any{"id": "target", "type": "video", "metadata": map[string]any{"model": "fixture::video", "prompt": "fixture scene", "seconds": "15", "vquality": "720p", "generateAudio": false}})
	document, _ := json.Marshal(map[string]any{"id": "mixed-worker-canvas", "revision": 0, "title": "混合参考", "nodes": nodes, "connections": connections})
	if _, err := workspace.CreateCanvas(token, document); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(db).Save(0, []points.Rate{{ModelKey: "fixture::video", Resolution: "720p", PointsPerSecond: 27, APICostMicros: 550000, AllowImageReferences: true, AllowVideoReferences: true, AllowAudioReferences: true}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := s.GrantPoints(group.ID, owner, "mixed-worker-fund", 500, ""); err != nil {
		t.Fatal(err)
	}
	generation := NewGeneration(db, appService, appService.TaskService())
	quote, err := generation.Quote(token, "mixed-worker-canvas", "target")
	if err != nil || quote.Pricing.Points != 405 {
		t.Fatalf("quote: %+v %v", quote, err)
	}
	charge, _, err := generation.Submit(token, GenerationRequest{OperationID: "mixed-worker-submit", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision})
	if err != nil {
		t.Fatal(err)
	}
	appService.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = appService.StopWorker(ctx)
	})
	select {
	case request := <-requests:
		for _, item := range []struct {
			key  string
			body []byte
		}{
			{"image_urls", picture}, {"video_urls", video}, {"audio_urls", audio},
		} {
			digest := sha256.Sum256(item.body)
			path := fmt.Sprintf("/beeftv/references/%x", digest)
			values, ok := request[item.key].([]any)
			if !ok || len(values) != 1 || values[0] != upstream.URL+path {
				t.Fatalf("invalid %s: %v", item.key, request[item.key])
			}
			filesMu.Lock()
			stored := append([]byte(nil), files[path]...)
			filesMu.Unlock()
			if !bytes.Equal(stored, item.body) {
				t.Fatalf("%s uploaded different content", item.key)
			}
		}
		if request["seconds"] != "15" || request["resolution"] != "720p" || request["generate_audio"] != false {
			t.Fatalf("request differs from quote: %+v", request)
		}
	case <-time.After(12 * time.Second):
		var task model.Task
		_ = db.First(&task, "id = ?", charge.TaskID).Error
		t.Fatalf("worker did not submit mixed references: status=%s stage=%s error=%s", task.Status, task.Stage, task.Error)
	}
}

func TestTeamGenerationWorkerSendsQuotedVideoParameters(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	requests := make(chan map[string]any, 1)
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost || r.URL.Path != "/v1/video/generations" {
			http.NotFound(w, r)
			return
		}
		var body map[string]any
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		select {
		case requests <- body:
		default:
		}
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(http.StatusInternalServerError)
		_, _ = w.Write([]byte(`{"error":{"code":"fixture_unavailable","message":"test upstream internal error"}}`))
	}))
	t.Cleanup(upstream.Close)
	s, db, group, owner := fixture(t)
	_, invite, err := s.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := s.Join(invite, "worker", "编辑", "a-secure-passphrase")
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
	if _, err := workspace.CreateCanvas(token, json.RawMessage(`{"id":"worker-canvas","revision":0,"title":"视频","nodes":[{"id":"video","type":"video","metadata":{"model":"test::video","prompt":"quiet scene","size":"9:16","seconds":"15","vquality":"720p","generateAudio":true}}],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	rate := points.Rate{ModelKey: "test::video", Resolution: "720p", PointsPerSecond: 27, APICostMicros: 550000}
	pricing := points.New(db)
	if _, err := pricing.Save(0, []points.Rate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	generation := NewGeneration(db, appService, appService.TaskService())
	if _, err := generation.Quote(token, "worker-canvas", "video"); err != ErrGenerationPricing {
		t.Fatalf("unconfirmed portrait quote: %v", err)
	}
	rate.AllowPortrait = true
	if _, err := pricing.Save(1, []points.Rate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, err := generation.Quote(token, "worker-canvas", "video"); err != ErrGenerationPricing {
		t.Fatalf("unconfirmed sound quote: %v", err)
	}
	rate.AllowGenerateAudio = true
	if _, err := pricing.Save(2, []points.Rate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := s.GrantPoints(group.ID, owner, "fund", 500, ""); err != nil {
		t.Fatal(err)
	}
	quote, err := generation.Quote(token, "worker-canvas", "video")
	if err != nil || quote.Pricing.AspectRatio != "9:16" || !quote.Pricing.GenerateAudio || quote.Pricing.Points != 405 {
		t.Fatalf("portrait quote: %+v %v", quote, err)
	}
	charge, _, err := generation.Submit(token, GenerationRequest{OperationID: "worker-submit", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision})
	if err != nil || charge.AspectRatio != "9:16" || !charge.GenerateAudio {
		t.Fatalf("portrait charge: %+v %v", charge, err)
	}
	appService.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = appService.StopWorker(ctx)
	})
	select {
	case body := <-requests:
		if body["model"] != "video" || body["seconds"] != "15" || body["resolution"] != "720p" || body["aspect_ratio"] != "9:16" || body["generate_audio"] != true {
			t.Fatalf("worker request differs from quoted input: %+v", body)
		}
	case <-time.After(12 * time.Second):
		var task model.Task
		_ = db.First(&task, "id = ?", charge.TaskID).Error
		t.Fatalf("worker did not submit fixture task: status=%s stage=%s error=%s", task.Status, task.Stage, task.Error)
	}
	deadline := time.Now().Add(8 * time.Second)
	for {
		var task model.Task
		if err := db.First(&task, "id = ?", charge.TaskID).Error; err != nil {
			t.Fatal(err)
		}
		if task.Status == model.TaskStatusFailed {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("fixture task did not finish: %s", task.Status)
		}
		time.Sleep(50 * time.Millisecond)
	}
	account, err := s.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 95 {
		t.Fatalf("unconfirmed provider billing released points: %+v %v", account, err)
	}
	var final model.TeamGenerationCharge
	if err := db.First(&final, "id = ?", charge.ID).Error; err != nil || final.Status != "reserved" {
		t.Fatalf("unconfirmed provider billing status: %s %v", final.Status, err)
	}
}
