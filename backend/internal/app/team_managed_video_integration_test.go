package app

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/team"
	"infinite-canvas/backend/internal/workspace"
)

func TestTeamManagedVideoMixedReferencesAndRecovery(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	image, err := base64.StdEncoding.DecodeString("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=")
	if err != nil {
		t.Fatal(err)
	}
	video, err := os.ReadFile("testdata/reference-fragmented-30fps.mp4")
	if err != nil {
		t.Fatal(err)
	}
	audio, err := os.ReadFile("testdata/managed-audio-fixture.mp3")
	if err != nil {
		t.Fatal(err)
	}
	videoCaps := json.RawMessage(`{"references":{"promptMaxChars":8000,"minImages":0,"maxImages":3,"maxVideos":1,"maxAudios":1,"maxImageBytes":0,"maxVideoBytes":0,"maxAudioBytes":0,"maxVideoDurationSeconds":30,"maxAudioDurationSeconds":30},"duration":{"selection":"range","min":1,"max":15,"step":1,"default":5},"ratios":["16:9"],"defaultRatio":"16:9","resolutions":["720p"],"defaultResolution":"720p","generateAudio":{"supported":true,"default":false},"watermark":{"supported":false,"default":false},"operations":["text_to_video","reference_to_video"],"defaultOperation":"text_to_video"}`)
	var posts, uploads, queries atomic.Int32
	var submitted beeftv.MediaRequest
	var mu sync.Mutex
	sessions := map[string]beeftv.UploadRequest{}
	var upstream *httptest.Server
	upstream = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		origin := upstream.URL
		switch {
		case r.URL.Path == "/api/oauth/device/code":
			_ = json.NewEncoder(w).Encode(map[string]any{"device_code": "fixture", "user_code": "ABCD-EFGH", "verification_uri": origin + "/desktop-auth", "expires_in": 60, "interval": 1})
		case r.URL.Path == "/api/oauth/device/token":
			_ = json.NewEncoder(w).Encode(map[string]any{"api_key": "fixture-key", "base_url": origin + "/v1", "key_name": "fixture", "token_id": 101, "market": "enterprise", "group": "enterprise", "account": map[string]any{"id": 7, "username": "fixture"}})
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
			}
			ticket := input.SHA256
			mu.Lock()
			sessions[ticket] = input
			mu.Unlock()
			uploads.Add(1)
			_ = json.NewEncoder(w).Encode(beeftv.UploadSession{Ticket: ticket, UploadURL: origin + "/upload/" + ticket, UploadMethod: "PUT"})
		case strings.HasPrefix(r.URL.Path, "/upload/"):
			w.WriteHeader(http.StatusOK)
		case r.URL.Path == "/v1/media/uploads/complete":
			var body struct {
				Ticket string `json:"ticket"`
			}
			if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
				t.Error(err)
			}
			mu.Lock()
			input := sessions[body.Ticket]
			mu.Unlock()
			_ = json.NewEncoder(w).Encode(beeftv.UploadedMedia{URL: origin + "/reference/" + body.Ticket, Kind: input.Kind, Mime: input.Mime, Bytes: input.Bytes, SHA256: input.SHA256})
		case r.URL.Path == "/v1/media/tasks":
			posts.Add(1)
			if err := json.NewDecoder(r.Body).Decode(&submitted); err != nil {
				t.Error(err)
			}
			_ = json.NewEncoder(w).Encode(map[string]any{"task_ref": submitted.TaskRef, "media_type": "video", "status": "completed", "outputs": []any{map[string]any{"kind": "video", "url": origin + "/result.mp4"}}, "billing_state": "settled", "usage_state": "completed"})
		case strings.HasPrefix(r.URL.Path, "/v1/media/tasks/"):
			queries.Add(1)
			_ = json.NewEncoder(w).Encode(map[string]any{"task_ref": submitted.TaskRef, "media_type": "video", "status": "completed", "outputs": []any{map[string]any{"kind": "video", "url": origin + "/result.mp4"}}, "billing_state": "settled", "usage_state": "completed"})
		case r.URL.Path == "/result.mp4":
			w.Header().Set("Content-Type", "video/mp4")
			_, _ = w.Write(video)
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
	connection, err := beeftv.New(beeftv.Options{DataDir: dir, Origin: upstream.URL, Provider: store, HTTPClient: upstream.Client(), OpenURL: func(string) error { return nil }, Sleep: func(time.Duration) {}, FetchCatalog: func(string, string) ([]beeftv.CatalogModel, error) {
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
		t.Fatalf("fixture connection did not complete: %s", connection.Status().State)
	}
	svc, db := newManagedImageDirectService(t, filepath.Join(dir, "team.db"), dir)
	defer closeDB(t, db)
	t.Cleanup(func() { _ = svc.Close() })
	svc.SetBeefTV(connection)
	if err := db.Create(&model.Workspace{ID: "owner", Name: "owner"}).Error; err != nil {
		t.Fatal(err)
	}
	teams := team.New(db)
	group, err := teams.Create("owner", "视频团队")
	if err != nil {
		t.Fatal(err)
	}
	owner := team.Principal{WorkspaceID: "owner"}
	if _, _, err := teams.GrantPoints(group.ID, owner, "fund", 300, ""); err != nil {
		t.Fatal(err)
	}
	_, invite, err := teams.Invite(group.ID, owner, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := teams.Join(invite, "video-editor", "编辑", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	workbench := team.NewCanvasWorkspace(db, svc.CanvasService(), svc.ResourceService(), svc)
	for _, item := range []struct {
		id, kind, mime string
		data           []byte
	}{{"image", "image", "image/png", image}, {"video", "video", "video/mp4", video}, {"audio", "audio", "audio/mpeg", audio}} {
		key := "users/" + group.ID + "/" + item.kind + "/" + item.id
		path := filepath.Join(dir, "resources", filepath.FromSlash(key))
		if err := os.MkdirAll(filepath.Dir(path), 0700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, item.data, 0600); err != nil {
			t.Fatal(err)
		}
		resource := model.Resource{ID: item.id, UserID: group.ID, Kind: item.kind, Provider: "local", ObjectKey: key, MimeType: item.mime, Status: model.ResourceStatusReady, Size: int64(len(item.data)), Width: 1, Height: 1, DurationMs: 1000}
		if err := db.Create(&resource).Error; err != nil {
			t.Fatal(err)
		}
		asset, _ := json.Marshal(map[string]any{"id": "asset-" + item.id, "kind": item.kind, "title": item.id, "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + item.id, "mimeType": item.mime, "bytes": len(item.data), "width": 1, "height": 1, "durationMs": 1000}})
		if _, err := workbench.CreateAsset(token, asset); err != nil {
			t.Fatal(err)
		}
	}
	canvas := json.RawMessage(`{"id":"video-canvas","revision":0,"title":"视频","nodes":[{"id":"image-node","type":"image","metadata":{"status":"success","assetId":"asset-image","storageKey":"resource:image"}},{"id":"video-node","type":"video","metadata":{"status":"success","assetId":"asset-video","storageKey":"resource:video"}},{"id":"audio-node","type":"audio","metadata":{"status":"success","assetId":"asset-audio","storageKey":"resource:audio"}},{"id":"target","type":"video","metadata":{"model":"beeftv::fixture-video","prompt":"场景","size":"16:9","seconds":"5","vquality":"720p","generateAudio":true}}],"connections":[{"id":"image-edge","fromNodeId":"image-node","toNodeId":"target"},{"id":"video-edge","fromNodeId":"video-node","toNodeId":"target"},{"id":"audio-edge","fromNodeId":"audio-node","toNodeId":"target"}]}`)
	if _, err := workbench.CreateCanvas(token, canvas); err != nil {
		t.Fatal(err)
	}
	pricing := points.New(db)
	rate := points.Rate{ModelKey: "beeftv::fixture-video", Resolution: "720p", PointsPerSecond: 27, APICostMicros: 550000}
	if _, err := pricing.Save(0, []points.Rate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	service := team.NewGeneration(db, svc, svc.TaskService())
	if _, err := service.Quote(token, "video-canvas", "target"); !errors.Is(err, team.ErrGenerationPricing) {
		t.Fatalf("unpriced mixed references were accepted: %v", err)
	}
	rate.ReferenceRates = []points.VideoReferenceRate{{ReferenceImages: 1, ReferenceVideos: 1, ReferenceAudios: 1, GenerateAudio: true, PointsPerSecond: 41, APICostMicros: 830000}}
	if _, err := pricing.Save(1, []points.Rate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	quote, err := service.Quote(token, "video-canvas", "target")
	if err != nil || quote.Pricing.Points != 205 || !quote.Pricing.GenerateAudio {
		t.Fatalf("video quote: %+v %v", quote, err)
	}
	request := team.GenerationRequest{OperationID: "video-operation", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision}
	charge, replayed, err := service.Submit(token, request)
	if err != nil || replayed || charge.Points != 205 || charge.MediaReferenceSnapshot == "" {
		t.Fatalf("video admission: %+v replayed=%t err=%v", charge, replayed, err)
	}
	if old, replayed, err := service.Submit(token, request); err != nil || !replayed || old.ID != charge.ID {
		t.Fatalf("video operation replay failed: replayed=%t err=%v", replayed, err)
	}
	var task model.Task
	if err := db.First(&task, "id = ?", charge.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	expires := time.Now().Add(time.Hour)
	if err := db.Model(&task).Updates(map[string]any{"status": model.TaskStatusRunning, "lease_owner": "worker", "lease_expires_at": &expires}).Error; err != nil {
		t.Fatal(err)
	}
	task.Status, task.LeaseOwner, task.LeaseExpiresAt = model.TaskStatusRunning, "worker", &expires
	attempt := &model.RouteAttempt{ID: "video-attempt", TaskID: task.ID, ChannelID: beeftv.ChannelID, Status: "dispatching", DispatchState: "not_sent", StartedAt: time.Now()}
	if err := db.Create(attempt).Error; err != nil {
		t.Fatal(err)
	}
	decoded, err := svc.decryptTaskInputJSON(task.InputJSON)
	if err != nil {
		t.Fatal(err)
	}
	var input generation.Input
	if err := json.Unmarshal([]byte(decoded), &input); err != nil {
		t.Fatal(err)
	}
	ctx := generation.WithEndpoints(context.Background(), generation.Endpoints{BeefTVVideoBaseURL: upstream.URL})
	ctx = svc.bindGenerationRuntime(ctx, generation.CallMeta{UserID: task.UserID, TaskID: task.ID, TaskType: task.Type, RequestKind: "create"})
	ctx = context.WithValue(withProviderSubmissionKey(ctx, attempt), imageTaskContext{}, task)
	frozen := model.ImageSubmission{AttemptID: attempt.ID, TaskID: task.ID, UserID: task.UserID, RequestCipher: "fixture-opaque"}
	if err := db.Create(&frozen).Error; err != nil {
		t.Fatal(err)
	}
	changed := input
	changed.Prompt = "unconfirmed prompt"
	_, err = generation.Execute(ctx, changed)
	var unknown generation.SubmissionUnknownError
	if !errors.As(err, &unknown) || posts.Load() != 0 || uploads.Load() != 0 {
		t.Fatalf("frozen video request reached upload or generation: posts=%d uploads=%d err=%v", posts.Load(), uploads.Load(), err)
	}
	if err := db.Delete(&frozen).Error; err != nil {
		t.Fatal(err)
	}
	result, err := generation.Execute(ctx, input)
	if err != nil || result["mode"] != "video" {
		t.Fatalf("managed video request failed: %v; mode=%s metadata=%v model=%s size=%s seconds=%s quality=%s audio=%s watermark=%s count=%s refs=%d/%d/%d", err, input.Mode, input.Metadata, input.Config.Model, input.Config.Size, input.Config.VideoSeconds, input.Config.VQuality, input.Config.VideoGenerateAudio, input.Config.VideoWatermark, input.Config.Count, len(input.ReferenceImages), len(input.ReferenceVideos), len(input.ReferenceAudios))
	}
	if posts.Load() != 1 || uploads.Load() != 3 || submitted.Operation != "reference_to_video" || submitted.Input.Prompt != "场景" || len(submitted.Input.References) != 3 || submitted.Options["seconds"] != float64(5) || submitted.Options["resolution"] != "720p" || submitted.Options["aspect_ratio"] != "16:9" || submitted.Options["generate_audio"] != true {
		t.Fatalf("managed video differs from quote: posts=%d uploads=%d request=%+v", posts.Load(), uploads.Load(), submitted)
	}
	row, err := svc.repo.ImageSubmission(attempt.ID, task.ID, task.UserID)
	if err != nil {
		t.Fatal(err)
	}
	wire, err := svc.imageSubmissionWire(row)
	if err != nil || wire.TeamChargeFingerprint != model.TeamGenerationChargeFingerprint(charge) {
		t.Fatalf("frozen request lost its confirmed price binding: %v", err)
	}
	for index, kind := range []string{"image", "video", "audio"} {
		if submitted.Input.References[index].Kind != kind || submitted.Input.References[index].Role != "reference" {
			t.Fatalf("reference %d differs: %+v", index, submitted.Input.References[index])
		}
	}
	if _, err := generation.Execute(ctx, input); err != nil || posts.Load() != 1 || uploads.Load() != 3 || queries.Load() == 0 {
		t.Fatalf("original video recovery failed: posts=%d uploads=%d queries=%d err=%v", posts.Load(), uploads.Load(), queries.Load(), err)
	}
	stored, err := svc.persistTaskGeneratedMediaResult(task, result)
	if err != nil {
		t.Fatal(err)
	}
	storedJSON, _ := json.Marshal(stored)
	if err := svc.saveTaskCompletionWithinStorageQuota(&task, storedJSON, nil, false); err != nil {
		t.Fatal(err)
	}
	completed, err := svc.repo.Task(task.ID)
	if err != nil {
		t.Fatal(err)
	}
	if err := svc.DeliverSucceededTask(*completed); err != nil {
		t.Fatal(err)
	}
	status, err := service.Status(token, charge.ID)
	if err != nil || status.Charge.Status != "settled" || status.Task != model.TaskStatusSucceeded {
		t.Fatalf("video settlement: %+v %v", status, err)
	}
	balance, err := teams.PointAccount(group.ID, owner)
	if err != nil || balance.Account.Balance != 95 {
		t.Fatalf("video balance: %+v %v", balance.Account, err)
	}

	frames := []byte(`{"id":"frames-canvas","revision":0,"title":"关键帧测试","nodes":[{"id":"image-node","type":"image","metadata":{"status":"success","assetId":"asset-image","storageKey":"resource:image"}},{"id":"video-node","type":"video","metadata":{"status":"success","assetId":"asset-video","storageKey":"resource:video"}},{"id":"audio-node","type":"audio","metadata":{"status":"success","assetId":"asset-audio","storageKey":"resource:audio"}},{"id":"frames-target","type":"video","metadata":{"model":"beeftv::fixture-video","prompt":"关键帧场景","size":"16:9","seconds":"5","vquality":"720p","generateAudio":true,"videoEditOperation":"reference_to_video","videoStartFrameNodeId":"image-node","videoEndFrameNodeId":"image-node","videoMiddleFrameNodeId":"image-node","videoMiddleFrameTime":1.5,"videoReferenceOrder":["video-node","image-node","audio-node"]}}],"connections":[{"id":"image-frame-edge","fromNodeId":"image-node","toNodeId":"frames-target"},{"id":"video-frame-edge","fromNodeId":"video-node","toNodeId":"frames-target"},{"id":"audio-frame-edge","fromNodeId":"audio-node","toNodeId":"frames-target"}]}`)
	if _, err := workbench.CreateCanvas(token, frames); err != nil {
		t.Fatal(err)
	}
	if _, err := service.Quote(token, "frames-canvas", "frames-target"); !errors.Is(err, team.ErrGenerationPricing) {
		t.Fatalf("unpriced frames were accepted: %v", err)
	}
	rate.ReferenceRates = append(rate.ReferenceRates, points.VideoReferenceRate{FrameRoles: "first,last,middle", Operation: "reference_to_video", ReferenceImages: 3, ReferenceVideos: 1, ReferenceAudios: 1, GenerateAudio: true, PointsPerSecond: 9, APICostMicros: 180000})
	if _, err := pricing.Save(2, []points.Rate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	frameQuote, err := service.Quote(token, "frames-canvas", "frames-target")
	if err != nil || frameQuote.Pricing.Points != 45 || frameQuote.Pricing.ReferenceImages != 3 || frameQuote.VideoFramePlan == nil || len(frameQuote.VideoFramePlan.References) != 5 {
		t.Fatalf("frame quote: %+v %v", frameQuote, err)
	}
	frameRequest := team.GenerationRequest{OperationID: "frames-operation", CanvasID: frameQuote.CanvasID, NodeID: frameQuote.NodeID, CanvasRevision: frameQuote.CanvasRevision, ConfigRevision: frameQuote.ConfigRevision, RateRevision: frameQuote.Pricing.RateRevision}
	frameCharge, replayed, err := service.Submit(token, frameRequest)
	if err != nil || replayed || frameCharge.Points != 45 || !strings.HasPrefix(frameCharge.MediaReferenceSnapshot, "video-frames-v2:") {
		t.Fatalf("frame admission: %+v replayed=%t err=%v", frameCharge, replayed, err)
	}
	if old, replayed, err := service.Submit(token, frameRequest); err != nil || !replayed || old.ID != frameCharge.ID {
		t.Fatalf("frame replay: replayed=%t err=%v", replayed, err)
	}
	var frameTask model.Task
	if err := db.First(&frameTask, "id = ?", frameCharge.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	frameExpiry := time.Now().Add(time.Hour)
	if err := db.Model(&frameTask).Updates(map[string]any{"status": model.TaskStatusRunning, "lease_owner": "frame-worker", "lease_expires_at": &frameExpiry}).Error; err != nil {
		t.Fatal(err)
	}
	frameTask.Status, frameTask.LeaseOwner, frameTask.LeaseExpiresAt = model.TaskStatusRunning, "frame-worker", &frameExpiry
	frameAttempt := &model.RouteAttempt{ID: "frames-attempt", TaskID: frameTask.ID, ChannelID: beeftv.ChannelID, Status: "dispatching", DispatchState: "not_sent", StartedAt: time.Now()}
	if err := db.Create(frameAttempt).Error; err != nil {
		t.Fatal(err)
	}
	frameJSON, err := svc.decryptTaskInputJSON(frameTask.InputJSON)
	if err != nil {
		t.Fatal(err)
	}
	var frameInput generation.Input
	if err := json.Unmarshal([]byte(frameJSON), &frameInput); err != nil {
		t.Fatal(err)
	}
	frameCtx := generation.WithEndpoints(context.Background(), generation.Endpoints{BeefTVVideoBaseURL: upstream.URL})
	frameCtx = svc.bindGenerationRuntime(frameCtx, generation.CallMeta{UserID: frameTask.UserID, TaskID: frameTask.ID, TaskType: frameTask.Type, RequestKind: "create"})
	frameCtx = context.WithValue(withProviderSubmissionKey(frameCtx, frameAttempt), imageTaskContext{}, frameTask)
	if _, err := generation.Execute(frameCtx, frameInput); err != nil {
		t.Fatalf("frame request: %v", err)
	}
	if posts.Load() != 2 || submitted.Operation != "reference_to_video" || submitted.Input.Prompt != "关键帧场景" || submitted.Options["middle_frame_time"] != float64(1.5) || len(submitted.Input.References) != 5 {
		t.Fatalf("frame request differs from quote: posts=%d request=%+v", posts.Load(), submitted)
	}
	for index, expected := range []struct{ kind, role string }{{"video", "reference"}, {"image", "first_frame"}, {"image", "last_frame"}, {"image", "middle_frame"}, {"audio", "reference"}} {
		if ref := submitted.Input.References[index]; ref.Kind != expected.kind || ref.Role != expected.role {
			t.Fatalf("frame reference %d differs: %+v", index, ref)
		}
	}

	ordered := []byte(`{"id":"ordered-canvas","revision":0,"title":"参考顺序测试","nodes":[{"id":"image-node","type":"image","metadata":{"status":"success","assetId":"asset-image","storageKey":"resource:image"}},{"id":"video-node","type":"video","metadata":{"status":"success","assetId":"asset-video","storageKey":"resource:video"}},{"id":"audio-node","type":"audio","metadata":{"status":"success","assetId":"asset-audio","storageKey":"resource:audio"}},{"id":"ordered-target","type":"video","metadata":{"model":"beeftv::fixture-video","prompt":"参考素材","size":"16:9","seconds":"5","vquality":"720p","generateAudio":true,"videoEditOperation":"reference_to_video","videoReferenceOrder":["video-node","image-node","audio-node"]}}],"connections":[{"id":"image-order-edge","fromNodeId":"image-node","toNodeId":"ordered-target"},{"id":"video-order-edge","fromNodeId":"video-node","toNodeId":"ordered-target"},{"id":"audio-order-edge","fromNodeId":"audio-node","toNodeId":"ordered-target"}]}`)
	if _, err := workbench.CreateCanvas(token, ordered); err != nil {
		t.Fatal(err)
	}
	if _, err := service.Quote(token, "ordered-canvas", "ordered-target"); !errors.Is(err, team.ErrGenerationPricing) {
		t.Fatalf("ordered reference operation fell back to generic pricing: %v", err)
	}
	rate.ReferenceRates = append(rate.ReferenceRates, points.VideoReferenceRate{Operation: "reference_to_video", ReferenceImages: 1, ReferenceVideos: 1, ReferenceAudios: 1, GenerateAudio: true, PointsPerSecond: 7, APICostMicros: 140000})
	if _, err := pricing.Save(3, []points.Rate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	orderedQuote, err := service.Quote(token, "ordered-canvas", "ordered-target")
	if err != nil || orderedQuote.Pricing.Points != 35 || orderedQuote.VideoFramePlan == nil || orderedQuote.VideoFramePlan.FrameRoles != "" || len(orderedQuote.VideoFramePlan.References) != 3 || orderedQuote.VideoFramePlan.References[0].NodeID != "video-node" {
		t.Fatalf("ordered quote: %+v %v", orderedQuote, err)
	}
	orderedRequest := team.GenerationRequest{OperationID: "ordered-operation", CanvasID: orderedQuote.CanvasID, NodeID: orderedQuote.NodeID, CanvasRevision: orderedQuote.CanvasRevision, ConfigRevision: orderedQuote.ConfigRevision, RateRevision: orderedQuote.Pricing.RateRevision}
	orderedCharge, replayed, err := service.Submit(token, orderedRequest)
	if err != nil || replayed || orderedCharge.Points != 35 {
		t.Fatalf("ordered admission: %+v replayed=%t err=%v", orderedCharge, replayed, err)
	}
	if old, replayed, err := service.Submit(token, orderedRequest); err != nil || !replayed || old.ID != orderedCharge.ID {
		t.Fatalf("ordered replay failed: replayed=%t err=%v", replayed, err)
	}
	var orderedTask model.Task
	if err := db.First(&orderedTask, "id = ?", orderedCharge.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&orderedTask).Updates(map[string]any{"status": model.TaskStatusRunning, "lease_owner": "worker", "lease_expires_at": &expires}).Error; err != nil {
		t.Fatal(err)
	}
	orderedTask.Status, orderedTask.LeaseOwner, orderedTask.LeaseExpiresAt = model.TaskStatusRunning, "worker", &expires
	orderedAttempt := &model.RouteAttempt{ID: "ordered-attempt", TaskID: orderedTask.ID, ChannelID: beeftv.ChannelID, Status: "dispatching", DispatchState: "not_sent", StartedAt: time.Now()}
	if err := db.Create(orderedAttempt).Error; err != nil {
		t.Fatal(err)
	}
	decodedOrder, err := svc.decryptTaskInputJSON(orderedTask.InputJSON)
	if err != nil {
		t.Fatal(err)
	}
	var orderedInput generation.Input
	if err := json.Unmarshal([]byte(decodedOrder), &orderedInput); err != nil {
		t.Fatal(err)
	}
	orderedCtx := generation.WithEndpoints(context.Background(), generation.Endpoints{BeefTVVideoBaseURL: upstream.URL})
	orderedCtx = svc.bindGenerationRuntime(orderedCtx, generation.CallMeta{UserID: orderedTask.UserID, TaskID: orderedTask.ID, TaskType: orderedTask.Type, RequestKind: "create"})
	orderedCtx = context.WithValue(withProviderSubmissionKey(orderedCtx, orderedAttempt), imageTaskContext{}, orderedTask)
	beforeUploads := uploads.Load()
	changedOrder := orderedInput
	changedOrder.Metadata = make(map[string]any, len(orderedInput.Metadata))
	for key, value := range orderedInput.Metadata {
		changedOrder.Metadata[key] = value
	}
	changedOrder.Metadata["videoReferenceOrder"] = []any{"image-node", "video-node", "audio-node"}
	if _, err := generation.Execute(orderedCtx, changedOrder); err == nil || posts.Load() != 2 || uploads.Load() != beforeUploads {
		t.Fatalf("changed reference order reached upstream: posts=%d uploads=%d err=%v", posts.Load(), uploads.Load(), err)
	}
	if _, err := generation.Execute(orderedCtx, orderedInput); err != nil {
		t.Fatalf("ordered request: %v", err)
	}
	if posts.Load() != 3 || submitted.Operation != "reference_to_video" || submitted.Input.Prompt != "参考素材" || len(submitted.Input.References) != 3 {
		t.Fatalf("ordered request differs from quote: posts=%d request=%+v", posts.Load(), submitted)
	}
	for index, kind := range []string{"video", "image", "audio"} {
		if ref := submitted.Input.References[index]; ref.Kind != kind || ref.Role != "reference" {
			t.Fatalf("ordered reference %d differs: %+v", index, ref)
		}
	}
	if _, err := generation.Execute(orderedCtx, orderedInput); err != nil || posts.Load() != 3 {
		t.Fatalf("ordered original operation recovery failed: posts=%d err=%v", posts.Load(), err)
	}
}
