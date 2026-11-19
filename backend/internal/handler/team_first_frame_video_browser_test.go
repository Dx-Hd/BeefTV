package handler

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"image"
	"image/color"
	"image/png"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"
	"infinite-canvas/backend/internal/workspace"
)

func TestTeamFirstFrameVideoBrowser(t *testing.T) {
	for _, scenario := range []struct {
		name      string
		supported bool
		defaultOn bool
	}{
		{"selectable_silent", true, false},
		{"fixed_silent", false, false},
		{"fixed_sound", false, true},
	} {
		t.Run(scenario.name, func(t *testing.T) {
			testTeamFirstFrameVideoBrowser(t, scenario.supported, scenario.defaultOn)
		})
	}
}

func testTeamFirstFrameVideoBrowser(t *testing.T, audioSupported, audioDefault bool) {
	vite := os.Getenv("TEAM_FIRST_FRAME_UI_VITE")
	if vite == "" {
		t.Skip("isolated browser frontend not configured")
	}
	origin, err := url.Parse(vite)
	if err != nil || origin.Scheme != "http" || origin.Hostname() != "127.0.0.1" || origin.Path != "" || origin.User != nil {
		t.Fatal("browser frontend must use a loopback server")
	}
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	if physical := os.Getenv("FIRST_FRAME_PHYSICAL_TMP"); physical != "" {
		t.Setenv("TEMP", physical)
		t.Setenv("TMP", physical)
		t.Setenv("TMPDIR", physical)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	t.Setenv("CANVAS_WORKER_CONCURRENCY", "4")
	videoCaps := json.RawMessage(`{"references":{"promptMaxChars":8000,"minImages":0,"maxImages":4,"maxVideos":0,"maxAudios":0,"maxImageBytes":0,"maxVideoBytes":0,"maxAudioBytes":0,"maxVideoDurationSeconds":0,"maxAudioDurationSeconds":0},"duration":{"selection":"range","min":1,"max":15,"step":1,"default":6},"ratios":["16:9"],"defaultRatio":"16:9","resolutions":["720p"],"defaultResolution":"720p","generateAudio":{"supported":true,"default":false},"watermark":{"supported":false,"default":false},"operations":["text_to_video","image_to_video","reference_to_video"],"defaultOperation":"text_to_video"}`)
	if !audioSupported {
		videoCaps = json.RawMessage(strings.Replace(string(videoCaps), `"generateAudio":{"supported":true,"default":false}`, `"generateAudio":{"supported":false,"default":false}`, 1))
	}
	if audioDefault {
		videoCaps = json.RawMessage(strings.Replace(string(videoCaps), `"generateAudio":{"supported":false,"default":false}`, `"generateAudio":{"supported":false,"default":true}`, 1))
	}
	requests := make(chan beeftv.MediaRequest, 8)
	var mu sync.Mutex
	sessions := map[string]beeftv.UploadRequest{}
	uploads := map[string][]byte{}
	var failedRetryRef string
	var upstream *httptest.Server
	upstream = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		switch {
		case r.URL.Path == "/api/oauth/device/code":
			_ = json.NewEncoder(w).Encode(map[string]any{"device_code": "fixture", "user_code": "ABCD-EFGH", "verification_uri": upstream.URL + "/desktop-auth", "expires_in": 60, "interval": 1})
		case r.URL.Path == "/api/oauth/device/token":
			_ = json.NewEncoder(w).Encode(map[string]any{"api_key": "fixture-key", "base_url": upstream.URL + "/v1", "key_name": "fixture", "token_id": 101, "market": "enterprise", "group": "enterprise", "account": map[string]any{"id": 7, "username": "fixture"}})
		case r.URL.Path == "/api/oauth/device/complete":
			_ = json.NewEncoder(w).Encode(map[string]any{"success": true})
		case r.URL.Path == "/v1/beeftv/connection":
			_ = json.NewEncoder(w).Encode(map[string]any{"market": "enterprise", "token_id": 101, "account": map[string]any{"id": 7, "username": "fixture"}})
		case r.URL.Path == "/v1/models":
			w.Header().Set(beeftv.MediaProtocolHeader, beeftv.MediaProtocolVersion)
			_ = json.NewEncoder(w).Encode(map[string]any{"media_protocol": beeftv.MediaDiscovery{Version: beeftv.MediaProtocolVersion, SupportedMediaTypes: []string{"video"}, TaskSubmitURL: "/v1/media/tasks", TaskQueryURLTemplate: "/v1/media/tasks/{task_ref}", UploadsURL: "/v1/media/uploads"}, "data": []any{map[string]any{"id": "fixture-video", "video_capabilities": videoCaps, "video_capabilities_version": "fixture-v1"}}})
		case r.URL.Path == "/v1/media/uploads":
			var input beeftv.UploadRequest
			if err := json.NewDecoder(r.Body).Decode(&input); err != nil {
				t.Error(err)
				return
			}
			mu.Lock()
			sessions[input.SHA256] = input
			mu.Unlock()
			_ = json.NewEncoder(w).Encode(beeftv.UploadSession{Ticket: input.SHA256, UploadURL: upstream.URL + "/upload/" + input.SHA256, UploadMethod: "PUT"})
		case strings.HasPrefix(r.URL.Path, "/upload/"):
			body, err := io.ReadAll(r.Body)
			if err != nil {
				t.Error(err)
				return
			}
			digest := sha256.Sum256(body)
			key := strings.TrimPrefix(r.URL.Path, "/upload/")
			if hex.EncodeToString(digest[:]) != key {
				t.Error("fixture upload did not match its digest")
			}
			mu.Lock()
			uploads[key] = body
			mu.Unlock()
			w.WriteHeader(http.StatusOK)
		case r.URL.Path == "/v1/media/uploads/complete":
			var body struct {
				Ticket string `json:"ticket"`
			}
			if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
				t.Error(err)
				return
			}
			mu.Lock()
			input := sessions[body.Ticket]
			mu.Unlock()
			_ = json.NewEncoder(w).Encode(beeftv.UploadedMedia{URL: upstream.URL + "/reference/" + body.Ticket, Kind: input.Kind, Mime: input.Mime, Bytes: input.Bytes, SHA256: input.SHA256})
		case r.URL.Path == "/v1/media/tasks" && r.Method == http.MethodPost:
			var input beeftv.MediaRequest
			if err := json.NewDecoder(r.Body).Decode(&input); err != nil {
				t.Error(err)
				return
			}
			mu.Lock()
			if strings.Contains(input.Input.Prompt, "重试专用镜头") && failedRetryRef == "" {
				failedRetryRef = input.TaskRef
			}
			mu.Unlock()
			requests <- input
			_ = json.NewEncoder(w).Encode(map[string]any{"task_ref": input.TaskRef, "media_type": "video", "status": "running"})
		case strings.HasPrefix(r.URL.Path, "/v1/media/tasks/"):
			ref := strings.TrimPrefix(r.URL.Path, "/v1/media/tasks/")
			mu.Lock()
			shouldFail := ref == failedRetryRef
			mu.Unlock()
			if shouldFail {
				_ = json.NewEncoder(w).Encode(map[string]any{"task_ref": ref, "media_type": "video", "status": "failed", "billing_state": "settled", "outputs": []any{}, "error": map[string]any{"code": "provider_failed", "category": "async_failed", "message": "fixture failure"}})
				return
			}
			_ = json.NewEncoder(w).Encode(map[string]any{"task_ref": ref, "media_type": "video", "status": "running"})
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(upstream.Close)
	t.Setenv(beeftv.TestOriginEnv, upstream.URL)
	dir := t.TempDir()
	providerStore, err := workspace.NewProviderConfig(dir)
	if err != nil {
		t.Fatalf("temporary fixture directory %q: %v", dir, err)
	}
	connection, err := beeftv.New(beeftv.Options{DataDir: dir, Origin: upstream.URL, Provider: providerStore, HTTPClient: upstream.Client(), OpenURL: func(string) error { return nil }, Sleep: func(time.Duration) {}, FetchCatalog: func(string, string) ([]beeftv.CatalogModel, error) {
		return []beeftv.CatalogModel{{ID: "fixture-video", VideoCapabilities: videoCaps, VideoCapabilitiesVersion: "fixture-v1"}}, nil
	}})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(connection.Close)
	if _, err := connection.Start(context.Background()); err != nil {
		t.Fatal(err)
	}
	deadline := time.Now().Add(5 * time.Second)
	for connection.Status().State != beeftv.StateConnected && time.Now().Before(deadline) {
		time.Sleep(10 * time.Millisecond)
	}
	if connection.Status().State != beeftv.StateConnected {
		t.Fatal("fixture connection did not complete")
	}
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(dir, "team.db")})
	if err != nil {
		t.Fatal(err)
	}
	if err := database.ConfigurePool(db); err != nil {
		t.Fatal(err)
	}
	conn, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = conn.Close() })
	if err := database.MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Workspace{ID: "owner", Name: "owner"}).Error; err != nil {
		t.Fatal(err)
	}
	members := team.New(db)
	owner := team.Principal{WorkspaceID: "owner"}
	group, err := members.Create("owner", "first-frame-fixture")
	if err != nil {
		t.Fatal(err)
	}
	join := func(name, role string) string {
		t.Helper()
		_, invitation, err := members.Invite(group.ID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		_, token, err := members.Join(invitation, name, name, "fixture-password")
		if err != nil {
			t.Fatal(err)
		}
		return token
	}
	editorToken := join("editor", team.RoleEditor)
	_ = join("viewer", team.RoleViewer)
	if _, _, err := members.GrantPoints(group.ID, owner, "fund", 300, ""); err != nil {
		t.Fatal(err)
	}
	service := app.NewLocal(repository.New(db), dir)
	service.SetBeefTV(connection)
	t.Cleanup(func() { _ = service.Close() })
	frames := map[string][]byte{}
	for index, id := range []string{"frame-a", "frame-b"} {
		img := image.NewNRGBA(image.Rect(0, 0, 4, 4))
		img.SetNRGBA(0, 0, color.NRGBA{R: uint8(40 + index*100), A: 255})
		var buf bytes.Buffer
		if err := png.Encode(&buf, img); err != nil {
			t.Fatal(err)
		}
		frames[id] = buf.Bytes()
		key := "users/" + group.ID + "/image/" + id + ".png"
		path := filepath.Join(dir, "resources", filepath.FromSlash(key))
		if err := os.MkdirAll(filepath.Dir(path), 0700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, buf.Bytes(), 0600); err != nil {
			t.Fatal(err)
		}
		if err := db.Create(&model.Resource{ID: id, UserID: group.ID, Kind: "image", Provider: "local", ObjectKey: key, MimeType: "image/png", Status: model.ResourceStatusReady, Size: int64(buf.Len()), Width: 4, Height: 4}).Error; err != nil {
			t.Fatal(err)
		}
	}
	canvasWorkspace := team.NewCanvasWorkspace(db, service.CanvasService(), service.ResourceService(), service)
	for _, id := range []string{"frame-a", "frame-b"} {
		asset, _ := json.Marshal(map[string]any{"id": "asset-" + id, "kind": "image", "title": id, "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + id, "mimeType": "image/png", "bytes": len(frames[id]), "width": 4, "height": 4}})
		if _, err := canvasWorkspace.CreateAsset(editorToken, asset); err != nil {
			t.Fatal(err)
		}
	}
	document := map[string]any{"id": "video-canvas", "revision": 0, "title": "首帧视频画布", "chatSessions": []any{map[string]any{"id": "chat", "title": "初始草稿", "messages": []any{}, "createdAt": "2026-01-01T00:00:00Z", "updatedAt": "2026-01-01T00:00:00Z"}}, "activeChatId": "chat", "nodes": []any{
		map[string]any{"id": "script", "type": "script", "title": "分镜", "position": map[string]any{"x": 80, "y": 60}, "width": 1000, "height": 620, "metadata": map[string]any{"storyboardVideoInputMode": "keyframe", "storyboard": map[string]any{"rows": []any{map[string]any{"id": "row-a", "shotNumber": 1, "durationSeconds": 6, "plotDescription": "红色小船", "videoMotionPrompt": "红色小船", "imageNodeId": "frame-a", "characters": []any{}, "assetBindings": []any{}}, map[string]any{"id": "row-b", "shotNumber": 2, "durationSeconds": 6, "plotDescription": "蓝色天空", "videoMotionPrompt": "蓝色天空", "imageNodeId": "frame-b", "characters": []any{}, "assetBindings": []any{}}}, "visibleColumns": []string{"shotNumber", "durationSeconds", "videoMotionPrompt"}, "referenceNodeIds": []any{"frame-a"}}}},
		map[string]any{"id": "frame-a", "type": "image", "title": "首帧 A", "position": map[string]any{"x": 1200, "y": 60}, "width": 320, "height": 180, "metadata": map[string]any{"storageKey": "resource:frame-a", "assetId": "asset-frame-a", "status": "success"}},
		map[string]any{"id": "frame-b", "type": "image", "title": "首帧 B", "position": map[string]any{"x": 1200, "y": 300}, "width": 320, "height": 180, "metadata": map[string]any{"storageKey": "resource:frame-b", "assetId": "asset-frame-b", "status": "success"}},
	}, "connections": []any{}}
	raw, _ := json.Marshal(document)
	if _, err := canvasWorkspace.CreateCanvas(editorToken, raw); err != nil {
		t.Fatal(err)
	}
	var successDocument map[string]any
	if err := json.Unmarshal(raw, &successDocument); err != nil {
		t.Fatal(err)
	}
	successDocument["id"], successDocument["title"] = "video-success-canvas", "首帧视频成功画布"
	successNodes := successDocument["nodes"].([]any)
	successScript := successNodes[0].(map[string]any)["metadata"].(map[string]any)["storyboard"].(map[string]any)
	successScript["rows"] = successScript["rows"].([]any)[:1]
	successScript["rows"].([]any)[0].(map[string]any)["videoMotionPrompt"] = "重试专用镜头"
	successRaw, _ := json.Marshal(successDocument)
	if _, err := canvasWorkspace.CreateCanvas(editorToken, successRaw); err != nil {
		t.Fatal(err)
	}
	var quoteDocument map[string]any
	if err := json.Unmarshal(raw, &quoteDocument); err != nil {
		t.Fatal(err)
	}
	quoteDocument["id"], quoteDocument["title"] = "video-audio-quote", "声音报价画布"
	quoteNodes := quoteDocument["nodes"].([]any)
	quoteScript := quoteNodes[0].(map[string]any)["metadata"].(map[string]any)["storyboard"].(map[string]any)
	quoteRows := quoteScript["rows"].([]any)[:1]
	quoteRows[0].(map[string]any)["videoNodeId"] = "quote-video"
	quoteScript["rows"] = quoteRows
	quoteNodes = append(quoteNodes, map[string]any{"id": "quote-video", "type": "video", "title": "声音报价", "position": map[string]any{"x": 1600, "y": 60}, "width": 720, "height": 405, "metadata": map[string]any{"model": "beeftv::fixture-video", "prompt": "红色小船", "size": "16:9", "seconds": "6", "vquality": "720p", "generateAudio": "false", "videoEditOperation": "image_to_video", "videoStartFrameNodeId": "frame-a"}})
	quoteDocument["nodes"] = quoteNodes
	quoteDocument["connections"] = []any{map[string]any{"id": "quote-script", "fromNodeId": "script", "toNodeId": "quote-video", "fromHandleId": "row:row-a"}, map[string]any{"id": "quote-frame", "fromNodeId": "frame-a", "toNodeId": "quote-video"}}
	quoteRaw, _ := json.Marshal(quoteDocument)
	if _, err := canvasWorkspace.CreateCanvas(editorToken, quoteRaw); err != nil {
		t.Fatal(err)
	}
	ordinary := map[string]any{"id": "ordinary-frame-canvas", "revision": 0, "title": "普通视频生成画布", "nodes": []any{
		map[string]any{"id": "frame-a", "type": "image", "title": "首帧", "position": map[string]any{"x": 40, "y": 60}, "width": 320, "height": 180, "metadata": map[string]any{"storageKey": "resource:frame-a", "assetId": "asset-frame-a", "status": "success"}},
		map[string]any{"id": "ordinary-video", "type": "video", "title": "普通视频", "position": map[string]any{"x": 500, "y": 60}, "width": 720, "height": 405, "metadata": map[string]any{"model": "beeftv::fixture-video", "prompt": "普通节点首帧", "size": "16:9", "seconds": "6", "vquality": "720p", "videoStartFrameNodeId": "frame-a"}},
	}, "connections": []any{map[string]any{"id": "ordinary-frame-edge", "fromNodeId": "frame-a", "toNodeId": "ordinary-video"}}}
	ordinaryRaw, _ := json.Marshal(ordinary)
	if _, err := canvasWorkspace.CreateCanvas(editorToken, ordinaryRaw); err != nil {
		t.Fatal(err)
	}
	advanced := map[string]any{"id": "advanced-frame-canvas", "revision": 0, "title": "多关键帧视频画布", "nodes": []any{
		map[string]any{"id": "frame-a", "type": "image", "title": "共用画面", "position": map[string]any{"x": 40, "y": 60}, "width": 320, "height": 180, "metadata": map[string]any{"storageKey": "resource:frame-a", "assetId": "asset-frame-a", "status": "success"}},
		map[string]any{"id": "advanced-video", "type": "video", "title": "多关键帧视频", "position": map[string]any{"x": 500, "y": 60}, "width": 720, "height": 405, "metadata": map[string]any{"model": "beeftv::fixture-video", "prompt": "普通多关键帧", "size": "16:9", "seconds": "6", "vquality": "720p", "videoStartFrameNodeId": "frame-a", "videoEndFrameNodeId": "frame-a", "videoMiddleFrameNodeId": "frame-a", "videoMiddleFrameTime": 1.5}},
	}, "connections": []any{map[string]any{"id": "advanced-frame-edge", "fromNodeId": "frame-a", "toNodeId": "advanced-video"}}}
	advancedRaw, _ := json.Marshal(advanced)
	if _, err := canvasWorkspace.CreateCanvas(editorToken, advancedRaw); err != nil {
		t.Fatal(err)
	}
	advancedStoryboard := map[string]any{"id": "advanced-storyboard-canvas", "revision": 0, "title": "多关键帧分镜画布", "nodes": []any{
		map[string]any{"id": "script", "type": "script", "title": "分镜", "position": map[string]any{"x": 40, "y": 60}, "width": 860, "height": 480, "metadata": map[string]any{"storyboardVideoInputMode": "keyframe", "storyboard": map[string]any{"rows": []any{map[string]any{"id": "advanced-row", "shotNumber": 1, "plotDescription": "船划过湖面", "durationSeconds": 6, "imageNodeId": "frame-a", "videoNodeId": "advanced-shot", "videoMotionPrompt": "分镜多角色关键帧"}}}}},
		map[string]any{"id": "frame-a", "type": "image", "title": "分镜共用画面", "position": map[string]any{"x": 950, "y": 60}, "width": 320, "height": 180, "metadata": map[string]any{"storageKey": "resource:frame-a", "assetId": "asset-frame-a", "status": "success"}},
		map[string]any{"id": "advanced-shot", "type": "video", "title": "分镜多关键帧", "position": map[string]any{"x": 1350, "y": 60}, "width": 720, "height": 405, "metadata": map[string]any{"videoStartFrameNodeId": "frame-a", "videoEndFrameNodeId": "frame-a", "videoMiddleFrameNodeId": "frame-a", "videoMiddleFrameTime": 1.5}},
	}, "connections": []any{map[string]any{"id": "advanced-row-edge", "fromNodeId": "script", "toNodeId": "advanced-shot", "fromHandleId": "row:advanced-row", "relation": "storyboard-output", "storyboardRowId": "advanced-row"}, map[string]any{"id": "advanced-shot-frame-edge", "fromNodeId": "frame-a", "toNodeId": "advanced-shot"}}}
	advancedStoryboardRaw, _ := json.Marshal(advancedStoryboard)
	if _, err := canvasWorkspace.CreateCanvas(editorToken, advancedStoryboardRaw); err != nil {
		t.Fatal(err)
	}
	ordered := map[string]any{"id": "ordered-reference-canvas", "revision": 0, "title": "参考顺序视频画布", "nodes": []any{
		map[string]any{"id": "frame-a", "type": "image", "title": "红色参考", "position": map[string]any{"x": 40, "y": 60}, "width": 320, "height": 180, "metadata": map[string]any{"storageKey": "resource:frame-a", "assetId": "asset-frame-a", "status": "success"}},
		map[string]any{"id": "frame-b", "type": "image", "title": "蓝色参考", "position": map[string]any{"x": 40, "y": 300}, "width": 320, "height": 180, "metadata": map[string]any{"storageKey": "resource:frame-b", "assetId": "asset-frame-b", "status": "success"}},
		map[string]any{"id": "ordered-video", "type": "video", "title": "参考视频", "position": map[string]any{"x": 500, "y": 60}, "width": 720, "height": 405, "metadata": map[string]any{"model": "beeftv::fixture-video", "prompt": "参考排序 @图片1 与 @图片2", "size": "16:9", "seconds": "6", "vquality": "720p", "videoEditOperation": "reference_to_video", "videoReferenceOrder": []string{"frame-b", "frame-a"}}},
	}, "connections": []any{map[string]any{"id": "ordered-a", "fromNodeId": "frame-a", "toNodeId": "ordered-video"}, map[string]any{"id": "ordered-b", "fromNodeId": "frame-b", "toNodeId": "ordered-video"}}}
	orderedRaw, _ := json.Marshal(ordered)
	if _, err := canvasWorkspace.CreateCanvas(editorToken, orderedRaw); err != nil {
		t.Fatal(err)
	}
	pricing := points.New(db)
	rate := points.Rate{ModelKey: "beeftv::fixture-video", Resolution: "720p", PointsPerSecond: 3, APICostMicros: 100000, AllowImageReferences: true, AllowGenerateAudio: true, ReferenceRates: []points.VideoReferenceRate{
		{ReferenceImages: 1, PointsPerSecond: 3, APICostMicros: 100000},
		{ReferenceImages: 2, PointsPerSecond: 3, APICostMicros: 100000},
		{ReferenceImages: 1, GenerateAudio: true, PointsPerSecond: 5, APICostMicros: 100000},
		{ReferenceImages: 2, GenerateAudio: true, PointsPerSecond: 5, APICostMicros: 100000},
		{FrameRoles: "first,last,middle", Operation: "image_to_video", ReferenceImages: 3, PointsPerSecond: 4, APICostMicros: 100000},
		{FrameRoles: "first,last,middle", Operation: "image_to_video", ReferenceImages: 3, GenerateAudio: true, PointsPerSecond: 6, APICostMicros: 100000},
		{Operation: "reference_to_video", ReferenceImages: 2, PointsPerSecond: 4, APICostMicros: 100000},
		{Operation: "reference_to_video", ReferenceImages: 2, GenerateAudio: true, PointsPerSecond: 6, APICostMicros: 100000},
	}}
	if _, err := pricing.Save(0, []points.Rate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	generation := team.NewGeneration(db, service, service.TaskService())
	quote, quoteErr := generation.QuoteBatch(editorToken, "video-audio-quote", []team.GenerationBatchItem{{NodeID: "quote-video", Count: 1}})
	if audioDefault {
		if !errors.Is(quoteErr, team.ErrGenerationMode) {
			t.Fatalf("fixed sound model accepted a silent first-frame quote: %+v %v", quote, quoteErr)
		}
	} else if quoteErr != nil || quote.TotalPoints != 18 || len(quote.Items) != 1 || quote.Items[0].Quote.FirstFrameNodeID != "frame-a" || quote.Items[0].Quote.Pricing.GenerateAudio {
		t.Fatalf("silent first-frame quote failed: %+v %v", quote, quoteErr)
	}
	var quoteTasks, quoteCharges int64
	if err := db.Model(&model.Task{}).Where("user_id = ? AND project_id = ?", group.ID, "video-audio-quote").Count(&quoteTasks).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.TeamGenerationCharge{}).Where("team_id = ? AND canvas_id = ?", group.ID, "video-audio-quote").Count(&quoteCharges).Error; err != nil || quoteTasks != 0 || quoteCharges != 0 {
		t.Fatalf("quote created a task or charge: tasks=%d charges=%d err=%v", quoteTasks, quoteCharges, err)
	}
	api := TeamMemberHandler(members, pricing, canvasWorkspace, generation, nil, "owner")
	mux := http.NewServeMux()
	mux.Handle("/api/team/", api)
	server := httptest.NewServer(mux)
	t.Cleanup(server.Close)
	service.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = service.StopWorker(ctx)
	})
	_, source, _, _ := runtime.Caller(0)
	driver, err := filepath.Abs(filepath.Join(filepath.Dir(source), "../../../web/test/fixtures/team-first-frame-video-ui-driver.mjs"))
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 240*time.Second)
	defer cancel()
	pointsPerTask := int64(18)
	if audioDefault {
		pointsPerTask = 30
	}
	command := exec.CommandContext(ctx, "node", driver, vite, server.URL, group.ID, strconv.FormatInt(pointsPerTask, 10))
	output, err := command.CombinedOutput()
	if err != nil || !bytes.Contains(output, []byte("real first frame canvas passed")) {
		t.Fatalf("first-frame browser failed: %v\n%s", err, output)
	}
	seen := map[string][]beeftv.MediaReference{}
	taskRefs := map[string]bool{}
	for range 8 {
		select {
		case request := <-requests:
			if (strings.Contains(request.Input.Prompt, "普通多关键帧") || strings.Contains(request.Input.Prompt, "分镜多角色关键帧")) && request.Options["middle_frame_time"] != float64(1.5) {
				t.Fatalf("wrong middle frame time: %+v", request.Options)
			}
			audio, hasAudio := request.Options["generate_audio"]
			operation := "image_to_video"
			if strings.Contains(request.Input.Prompt, "参考排序") {
				operation = "reference_to_video"
				if request.Input.Prompt != "参考排序 @图片2 与 @图片1" {
					t.Fatalf("reference identities changed with order: %s", request.Input.Prompt)
				}
			}
			if request.Operation != operation || request.Options["seconds"] != float64(6) || (audioSupported && (!hasAudio || audio != false)) || (!audioSupported && hasAudio) || request.TaskRef == "" || taskRefs[request.TaskRef] {
				t.Fatalf("fake provider received wrong first-frame request: %+v", request)
			}
			taskRefs[request.TaskRef] = true
			if previous, exists := seen[request.Input.Prompt]; exists {
				if len(previous) != len(request.Input.References) {
					t.Fatalf("same prompt used a different reference count")
				}
				for index := range previous {
					if previous[index] != request.Input.References[index] {
						t.Fatalf("same prompt used different references")
					}
				}
			}
			seen[request.Input.Prompt] = request.Input.References
		case <-time.After(25 * time.Second):
			var states []struct {
				ID        string
				Status    string
				Stage     string
				Error     string
				ErrorCode string
			}
			_ = db.Model(&model.Task{}).Select("id", "status", "stage", "error", "error_code").Where("user_id = ? AND project_id = ?", group.ID, "video-canvas").Find(&states).Error
			var logs []struct {
				TaskID  string
				Level   string
				Message string
				Payload string
			}
			_ = db.Model(&model.TaskLog{}).Select("task_id", "level", "message", "payload").Where("user_id = ?", group.ID).Find(&logs).Error
			var attempts []struct {
				TaskID         string
				Status         string
				DispatchState  string
				FailureCode    string
				FailureMessage string
			}
			_ = db.Model(&model.RouteAttempt{}).Select("task_id", "status", "dispatch_state", "failure_code", "failure_message").Where("task_id IN (?)", db.Model(&model.Task{}).Select("id").Where("user_id = ? AND project_id = ?", group.ID, "video-canvas")).Find(&attempts).Error
			t.Fatalf("missing first-frame fake model request: tasks=%+v logs=%+v attempts=%+v", states, logs, attempts)
		}
	}
	for prompt, expected := range map[string][]struct{ frame, role string }{
		"红色小船":     {{"frame-a", "first_frame"}},
		"普通节点首帧":   {{"frame-a", "first_frame"}},
		"普通多关键帧":   {{"frame-a", "first_frame"}, {"frame-a", "last_frame"}, {"frame-a", "middle_frame"}},
		"分镜多角色关键帧": {{"frame-a", "first_frame"}, {"frame-a", "last_frame"}, {"frame-a", "middle_frame"}},
		"蓝色天空":     {{"frame-a", "reference"}, {"frame-b", "first_frame"}},
		"重试专用镜头":   {{"frame-a", "first_frame"}},
		"参考排序":     {{"frame-b", "reference"}, {"frame-a", "reference"}},
	} {
		var references []beeftv.MediaReference
		for actual, refs := range seen {
			if strings.Contains(actual, prompt) {
				references = refs
			}
		}
		if len(references) != len(expected) {
			t.Fatalf("wrong reference count for %s: %+v", prompt, references)
		}
		for index, item := range expected {
			ref := references[index]
			digest := sha256.Sum256(frames[item.frame])
			key := strings.TrimPrefix(ref.URL, upstream.URL+"/reference/")
			if ref.Kind != "image" || ref.Role != item.role || key != hex.EncodeToString(digest[:]) {
				t.Fatalf("wrong reference %d for %s: %+v", index, prompt, ref)
			}
			mu.Lock()
			actual := uploads[key]
			mu.Unlock()
			if !bytes.Equal(actual, frames[item.frame]) {
				t.Fatalf("wrong uploaded bytes %d for %s", index, prompt)
			}
		}
	}
	var charges []model.TeamGenerationCharge
	if err := db.Where("team_id = ? AND canvas_id = ?", group.ID, "video-canvas").Find(&charges).Error; err != nil || len(charges) != 2 {
		t.Fatalf("wrong charges: %d %v", len(charges), err)
	}
	for _, charge := range charges {
		if charge.Points != pointsPerTask || charge.GenerateAudio != audioDefault || !strings.HasPrefix(charge.MediaReferenceSnapshot, "first-frame-v1:") {
			t.Fatalf("wrong charge: %+v", charge)
		}
	}
	var successCharges []model.TeamGenerationCharge
	if err := db.Where("team_id = ? AND canvas_id = ?", group.ID, "video-success-canvas").Find(&successCharges).Error; err != nil || len(successCharges) != 2 {
		t.Fatalf("wrong retry charges: %+v %v", successCharges, err)
	}
	for _, charge := range successCharges {
		if charge.Points != pointsPerTask || charge.GenerateAudio != audioDefault || !strings.HasPrefix(charge.MediaReferenceSnapshot, "first-frame-v1:") || charge.NodeID != successCharges[0].NodeID {
			t.Fatalf("wrong retry charge: %+v", charge)
		}
	}
	if successCharges[0].TaskID == successCharges[1].TaskID {
		t.Fatal("retry reused the previous task")
	}
	var ordinaryCharges []model.TeamGenerationCharge
	if err := db.Where("team_id = ? AND canvas_id = ?", group.ID, "ordinary-frame-canvas").Find(&ordinaryCharges).Error; err != nil || len(ordinaryCharges) != 1 || ordinaryCharges[0].Points != pointsPerTask || ordinaryCharges[0].NodeID != "ordinary-video" || !strings.HasPrefix(ordinaryCharges[0].MediaReferenceSnapshot, "first-frame-v1:") {
		t.Fatalf("wrong ordinary video charge: %+v %v", ordinaryCharges, err)
	}
	advancedPoints := int64(24)
	if audioDefault {
		advancedPoints = 36
	}
	var advancedCharges []model.TeamGenerationCharge
	if err := db.Where("team_id = ? AND canvas_id = ?", group.ID, "advanced-frame-canvas").Find(&advancedCharges).Error; err != nil || len(advancedCharges) != 1 || advancedCharges[0].Points != advancedPoints || !strings.HasPrefix(advancedCharges[0].MediaReferenceSnapshot, "video-frames-v2:") {
		t.Fatalf("wrong advanced video charge: %+v %v", advancedCharges, err)
	}
	var storyboardFrameCharges []model.TeamGenerationCharge
	if err := db.Where("team_id = ? AND canvas_id = ?", group.ID, "advanced-storyboard-canvas").Find(&storyboardFrameCharges).Error; err != nil || len(storyboardFrameCharges) != 1 || storyboardFrameCharges[0].Points != advancedPoints || !strings.HasPrefix(storyboardFrameCharges[0].MediaReferenceSnapshot, "video-frames-v2:") {
		t.Fatalf("wrong storyboard frame charge: %+v %v", storyboardFrameCharges, err)
	}
	var orderedCharges []model.TeamGenerationCharge
	if err := db.Where("team_id = ? AND canvas_id = ?", group.ID, "ordered-reference-canvas").Find(&orderedCharges).Error; err != nil || len(orderedCharges) != 1 || orderedCharges[0].Points != advancedPoints || !strings.HasPrefix(orderedCharges[0].MediaReferenceSnapshot, "video-frames-v2:") {
		t.Fatalf("wrong ordered reference charge: %+v %v", orderedCharges, err)
	}
	account, err := members.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 300-5*pointsPerTask-3*advancedPoints {
		t.Fatalf("wrong balance: %+v %v", account.Account, err)
	}
	if len(requests) != 0 {
		t.Fatalf("unexpected repeated provider requests: %d", len(requests))
	}
}
