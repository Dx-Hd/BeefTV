package app

import (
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
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/team"
	"infinite-canvas/backend/internal/workspace"
)

func TestTeamManagedVideoFirstFrameCatalogSubmitAndPeerPlayback(t *testing.T) {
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
	videoBytes, err := os.ReadFile("testdata/reference-fragmented-30fps.mp4")
	if err != nil {
		t.Fatal(err)
	}

	videoCaps := json.RawMessage(`{"references":{"promptMaxChars":8000,"minImages":0,"maxImages":2,"maxVideos":0,"maxAudios":0,"maxImageBytes":0,"maxVideoBytes":0,"maxAudioBytes":0,"maxVideoDurationSeconds":0,"maxAudioDurationSeconds":0},"duration":{"selection":"range","min":1,"max":15,"step":1,"default":5},"ratios":["16:9"],"defaultRatio":"16:9","resolutions":["720p"],"defaultResolution":"720p","generateAudio":{"supported":true,"default":false},"watermark":{"supported":false,"default":false},"operations":["text_to_video","image_to_video"],"defaultOperation":"text_to_video","operationFrameRoles":{"image_to_video":["first","first,last"]}}`)
	var posts atomic.Int32
	var submitted beeftv.MediaRequest
	sessions := map[string]beeftv.UploadRequest{}
	var upstream *httptest.Server
	upstream = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		origin := upstream.URL
		switch {
		case r.URL.Path == "/api/oauth/device/code":
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{"device_code": "fixture", "user_code": "ABCD-EFGH", "verification_uri": origin + "/desktop-auth", "expires_in": 60, "interval": 1})
		case r.URL.Path == "/api/oauth/device/token":
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{"api_key": "fixture-key", "base_url": origin + "/v1", "key_name": "fixture", "token_id": 101, "market": "enterprise", "group": "enterprise", "account": map[string]any{"id": 7, "username": "fixture"}})
		case r.URL.Path == "/api/oauth/device/complete":
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{"success": true})
		case r.URL.Path == "/v1/beeftv/connection":
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{"market": "enterprise", "token_id": 101, "account": map[string]any{"id": 7, "username": "fixture"}})
		case r.URL.Path == "/v1/models":
			w.Header().Set("Content-Type", "application/json")
			w.Header().Set(beeftv.MediaProtocolHeader, beeftv.MediaProtocolVersion)
			_ = json.NewEncoder(w).Encode(map[string]any{
				"media_protocol": beeftv.MediaDiscovery{Version: beeftv.MediaProtocolVersion, SupportedMediaTypes: []string{"video"}, TaskSubmitURL: "/v1/media/tasks", TaskQueryURLTemplate: "/v1/media/tasks/{task_ref}", UploadsURL: "/v1/media/uploads"},
				"data":           []any{map[string]any{"id": "first-frame-video", "video_capabilities": videoCaps, "video_capabilities_version": "ff-v1"}},
			})
		case r.URL.Path == "/v1/media/uploads":
			w.Header().Set("Content-Type", "application/json")
			var input beeftv.UploadRequest
			_ = json.NewDecoder(r.Body).Decode(&input)
			sessions[input.SHA256] = input
			_ = json.NewEncoder(w).Encode(beeftv.UploadSession{Ticket: input.SHA256, UploadURL: origin + "/upload/" + input.SHA256, UploadMethod: "PUT"})
		case strings.HasPrefix(r.URL.Path, "/upload/"):
			w.WriteHeader(http.StatusOK)
		case r.URL.Path == "/v1/media/uploads/complete":
			w.Header().Set("Content-Type", "application/json")
			var body struct{ Ticket string `json:"ticket"` }
			_ = json.NewDecoder(r.Body).Decode(&body)
			input := sessions[body.Ticket]
			_ = json.NewEncoder(w).Encode(beeftv.UploadedMedia{URL: origin + "/reference/" + body.Ticket, Kind: input.Kind, Mime: input.Mime, Bytes: input.Bytes, SHA256: input.SHA256})
		case r.URL.Path == "/v1/media/tasks":
			w.Header().Set("Content-Type", "application/json")
			posts.Add(1)
			_ = json.NewDecoder(r.Body).Decode(&submitted)
			_ = json.NewEncoder(w).Encode(map[string]any{"task_ref": submitted.TaskRef, "media_type": "video", "status": "completed", "outputs": []any{map[string]any{"kind": "video", "url": origin + "/result.mp4"}}, "billing_state": "settled", "usage_state": "completed"})
		case strings.HasPrefix(r.URL.Path, "/v1/media/tasks/"):
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{"task_ref": submitted.TaskRef, "media_type": "video", "status": "completed", "outputs": []any{map[string]any{"kind": "video", "url": origin + "/result.mp4"}}, "billing_state": "settled", "usage_state": "completed"})
		case r.URL.Path == "/result.mp4":
			w.Header().Set("Content-Type", "video/mp4")
			_, _ = w.Write(videoBytes)
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(upstream.Close)
	t.Setenv(beeftv.TestOriginEnv, upstream.URL)

	dir := t.TempDir()
	store, err := workspace.NewProviderConfig(dir)
	if err != nil {
		t.Fatal(err)
	}
	connection, err := beeftv.New(beeftv.Options{
		DataDir:    dir,
		Origin:     upstream.URL,
		Provider:   store,
		HTTPClient: upstream.Client(),
		OpenURL:    func(string) error { return nil },
		Sleep:      func(time.Duration) {},
		FetchCatalog: func(string, string) ([]beeftv.CatalogModel, error) {
			return []beeftv.CatalogModel{{ID: "first-frame-video", VideoCapabilities: videoCaps, VideoCapabilitiesVersion: "ff-v1"}}, nil
		},
	})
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
		t.Fatalf("beeftv connection failed: %s", connection.Status().State)
	}

	svc, db := newManagedImageDirectService(t, filepath.Join(dir, "team.db"), dir)
	defer closeDB(t, db)
	t.Cleanup(func() { _ = svc.Close() })
	svc.SetBeefTV(connection)

	if err := db.Create(&model.Workspace{ID: "owner", Name: "owner"}).Error; err != nil {
		t.Fatal(err)
	}
	teams := team.New(db)
	group, err := teams.Create("owner", "首帧团队")
	if err != nil {
		t.Fatal(err)
	}
	owner := team.Principal{WorkspaceID: "owner"}
	if _, _, err := teams.GrantPoints(group.ID, owner, "fund", 500, ""); err != nil {
		t.Fatal(err)
	}
	_, inviteA, _ := teams.Invite(group.ID, owner, team.RoleEditor, time.Now().Add(time.Hour))
	memberA, tokenA, err := teams.Join(inviteA, "member-a", "成员A", "fixture-password-1")
	if err != nil {
		t.Fatal(err)
	}
	_, inviteB, _ := teams.Invite(group.ID, owner, team.RoleEditor, time.Now().Add(time.Hour))
	_, tokenB, err := teams.Join(inviteB, "member-b", "成员B", "fixture-password-2")
	if err != nil {
		t.Fatal(err)
	}

	key := "users/" + group.ID + "/image/first-frame-img"
	imgPath := filepath.Join(dir, "resources", filepath.FromSlash(key))
	if err := os.MkdirAll(filepath.Dir(imgPath), 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(imgPath, imageBytes, 0600); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Resource{ID: "first-frame-img", UserID: group.ID, Kind: "image", Provider: "local", ObjectKey: key, MimeType: "image/png", Status: model.ResourceStatusReady, Size: int64(len(imageBytes)), Width: 1, Height: 1}).Error; err != nil {
		t.Fatal(err)
	}

	workbench := team.NewCanvasWorkspace(db, svc.CanvasService(), svc.ResourceService(), svc)
	assetRaw, _ := json.Marshal(map[string]any{"id": "asset-first-frame-img", "kind": "image", "title": "first-frame-img", "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:first-frame-img", "mimeType": "image/png", "bytes": len(imageBytes), "width": 1, "height": 1}})
	if _, err := workbench.CreateAsset(tokenA, assetRaw); err != nil {
		t.Fatal(err)
	}
	if _, err := workbench.CreateCanvas(tokenA, json.RawMessage(`{"id":"ff-canvas","revision":0,"title":"首帧测试画布","nodes":[{"id":"image-node","type":"image","metadata":{"status":"success","assetId":"asset-first-frame-img","storageKey":"resource:first-frame-img"}},{"id":"target","type":"video","metadata":{"model":"beeftv::first-frame-video","prompt":"首帧镜头","size":"16:9","seconds":"5","vquality":"720p","generateAudio":false,"videoEditOperation":"image_to_video","videoStartFrameNodeId":"image-node"}}],"connections":[{"id":"image-edge","fromNodeId":"image-node","toNodeId":"target"}]}`)); err != nil {
		t.Fatal(err)
	}

	rate := points.Rate{
		ModelKey:             "beeftv::first-frame-video",
		Resolution:           "720p",
		PointsPerSecond:      14,
		APICostMicros:        140000,
		AllowImageReferences: true,
		ReferenceRates: []points.VideoReferenceRate{{
			FrameRoles:      "first",
			Operation:       "image_to_video",
			ReferenceImages: 1,
			GenerateAudio:   false,
			PointsPerSecond: 14,
			APICostMicros:   140000,
		}},
	}
	if _, err := points.New(db).Save(0, []points.Rate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}

	service := team.NewGeneration(db, svc, svc.TaskService())
	catalog, err := service.ModelCatalog(tokenA, group.ID)
	if err != nil || len(catalog.Models) != 1 {
		t.Fatalf("catalog = %+v err = %v", catalog, err)
	}
	if catalog.Models[0].SupportsFirstFrame == nil || !*catalog.Models[0].SupportsFirstFrame {
		t.Fatalf("expected beeftv image_to_video model supportsFirstFrame=true, got %v", catalog.Models[0].SupportsFirstFrame)
	}

	quote, err := service.Quote(tokenA, "ff-canvas", "target")
	if err != nil {
		t.Fatalf("first-frame quote failed: %v", err)
	}
	if quote.Pricing.Points != 70 {
		t.Fatalf("expected 70 pts, got %+v", quote.Pricing)
	}
	charge, _, err := service.Submit(tokenA, team.GenerationRequest{
		OperationID:    "ff-submit-op",
		CanvasID:       quote.CanvasID,
		NodeID:         quote.NodeID,
		CanvasRevision: quote.CanvasRevision,
		ConfigRevision: quote.ConfigRevision,
		RateRevision:   quote.Pricing.RateRevision,
	})
	if err != nil {
		t.Fatalf("first-frame submit failed: %v", err)
	}

	svc.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = svc.StopWorker(ctx)
	})

	deadline = time.Now().Add(20 * time.Second)
	var storageKey string
	for {
		var task model.Task
		if err := db.First(&task, "id = ?", charge.TaskID).Error; err != nil {
			t.Fatal(err)
		}
		if task.Status == model.TaskStatusFailed {
			t.Fatalf("first-frame task failed: stage=%s error=%s", task.Stage, task.Error)
		}
		raw, err := workbench.Canvas(tokenB, "ff-canvas")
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
			if node.ID == "target" {
				storageKey = node.Metadata.StorageKey
			}
		}
		if task.Status == model.TaskStatusSucceeded && strings.HasPrefix(storageKey, "resource:") {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("first-frame video not delivered: status=%s storage=%q", task.Status, storageKey)
		}
		time.Sleep(100 * time.Millisecond)
	}

	if posts.Load() != 1 || len(submitted.Input.References) != 1 || submitted.Input.References[0].Role != "first_frame" {
		t.Fatalf("expected upstream to receive role=first_frame, got %+v", submitted.Input.References)
	}
	stream, err := workbench.OpenMedia(tokenB, strings.TrimPrefix(storageKey, "resource:"), "")
	if err != nil {
		t.Fatalf("member B OpenMedia failed: %v", err)
	}
	gotVideo, err := io.ReadAll(stream.Body)
	_ = stream.Body.Close()
	if err != nil || !bytes.Equal(gotVideo, videoBytes) {
		t.Fatalf("member B first-frame video mismatch: bytes=%d err=%v", len(gotVideo), err)
	}
	account, err := teams.PointAccount(group.ID, team.Principal{MemberID: memberA.ID})
	if err != nil || account.Account.Balance != 430 {
		t.Fatalf("expected settled balance 430, got %+v err=%v", account, err)
	}
}
