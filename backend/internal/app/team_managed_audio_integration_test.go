package app

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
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
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/team"
	"infinite-canvas/backend/internal/workspace"
)

func TestTeamManagedAudioAdmissionAndOriginalRecovery(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	audio, err := os.ReadFile("testdata/managed-audio-fixture.mp3")
	if err != nil {
		t.Fatal(err)
	}
	sum := sha256.Sum256(audio)
	var posts, uploads, queries atomic.Int32
	var omitPitch atomic.Bool
	var submitted beeftv.MediaRequest
	var upstream *httptest.Server
	upstream = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		origin := upstream.URL
		switch r.URL.Path {
		case "/api/oauth/device/code":
			_ = json.NewEncoder(w).Encode(map[string]any{"device_code": "fixture", "user_code": "ABCD-EFGH", "verification_uri": origin + "/desktop-auth", "expires_in": 60, "interval": 1})
		case "/api/oauth/device/token":
			_ = json.NewEncoder(w).Encode(map[string]any{"api_key": "fixture-key", "base_url": origin + "/v1", "key_name": "fixture", "token_id": 101, "market": "enterprise", "group": "enterprise", "account": map[string]any{"id": 7, "username": "fixture"}})
		case "/api/oauth/device/complete":
			_ = json.NewEncoder(w).Encode(map[string]any{"success": true})
		case "/v1/beeftv/connection":
			_ = json.NewEncoder(w).Encode(map[string]any{"market": "enterprise", "token_id": 101, "account": map[string]any{"id": 7, "username": "fixture"}})
		case "/v1/models":
			w.Header().Set(beeftv.MediaProtocolHeader, beeftv.MediaProtocolVersion)
			options := []string{"voice", "speed", "pitch", "volume"}
			if omitPitch.Load() {
				options = []string{"voice", "speed", "volume"}
			}
			_ = json.NewEncoder(w).Encode(map[string]any{"media_protocol": beeftv.MediaDiscovery{Version: beeftv.MediaProtocolVersion, SupportedMediaTypes: []string{"audio"}, TaskSubmitURL: "/v1/media/tasks", TaskQueryURLTemplate: "/v1/media/tasks/{task_ref}", UploadsURL: "/v1/media/uploads"}, "data": []any{map[string]any{"id": "fixture-speech", "media_capabilities_version": "fixture-v1", "media_capabilities": map[string]any{"audio": beeftv.MediaCapability{Operations: []string{"synthesize", "generate"}, Options: options, ReferenceKinds: []string{"audio"}, MaxOutputs: 1}}}}})
		case "/v1/media/uploads":
			uploads.Add(1)
			_ = json.NewEncoder(w).Encode(beeftv.UploadSession{Ticket: "fixture-ticket", UploadURL: origin + "/upload", UploadMethod: "PUT"})
		case "/upload":
			if data, _ := io.ReadAll(r.Body); string(data) != string(audio) {
				t.Error("uploaded reference differs from owned source")
			}
			w.WriteHeader(http.StatusOK)
		case "/v1/media/uploads/complete":
			_ = json.NewEncoder(w).Encode(beeftv.UploadedMedia{URL: origin + "/reference.mp3", Kind: "audio", Mime: "audio/mpeg", Bytes: int64(len(audio)), SHA256: hex.EncodeToString(sum[:])})
		case "/v1/media/tasks":
			posts.Add(1)
			if err := json.NewDecoder(r.Body).Decode(&submitted); err != nil {
				t.Error(err)
			}
			_ = json.NewEncoder(w).Encode(map[string]any{"task_ref": submitted.TaskRef, "media_type": "audio", "status": "completed", "outputs": []any{map[string]any{"kind": "audio", "url": origin + "/result.mp3"}}, "billing_state": "settled", "usage_state": "completed"})
		case "/result.mp3":
			w.Header().Set("Content-Type", "audio/mpeg")
			_, _ = w.Write(audio)
		default:
			if strings.HasPrefix(r.URL.Path, "/v1/media/tasks/") {
				queries.Add(1)
				_ = json.NewEncoder(w).Encode(map[string]any{"task_ref": submitted.TaskRef, "media_type": "audio", "status": "completed", "outputs": []any{map[string]any{"kind": "audio", "url": origin + "/result.mp3"}}, "billing_state": "settled", "usage_state": "completed"})
				return
			}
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
	capability := beeftv.MediaCapability{Operations: []string{"synthesize", "generate"}, Options: []string{"voice", "speed", "pitch", "volume"}, ReferenceKinds: []string{"audio"}, MaxOutputs: 1}
	connection, err := beeftv.New(beeftv.Options{DataDir: dir, Origin: upstream.URL, Provider: store, HTTPClient: upstream.Client(), OpenURL: func(string) error { return nil }, Sleep: func(time.Duration) {}, FetchCatalog: func(string, string) ([]beeftv.CatalogModel, error) {
		return []beeftv.CatalogModel{{ID: "fixture-speech", MediaCapabilitiesVersion: "fixture-v1", MediaCapabilities: map[string]beeftv.MediaCapability{"audio": capability}}}, nil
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
	group, err := teams.Create("owner", "音频团队")
	if err != nil {
		t.Fatal(err)
	}
	owner := team.Principal{WorkspaceID: "owner"}
	if _, _, err := teams.GrantPoints(group.ID, owner, "fund", 100, ""); err != nil {
		t.Fatal(err)
	}
	_, invite, err := teams.Invite(group.ID, owner, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := teams.Join(invite, "audio-editor", "编辑", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	key := "users/" + group.ID + "/audio/reference.mp3"
	path := filepath.Join(dir, "resources", filepath.FromSlash(key))
	if err := os.MkdirAll(filepath.Dir(path), 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, audio, 0600); err != nil {
		t.Fatal(err)
	}
	resource := model.Resource{ID: "reference", UserID: group.ID, Kind: "audio", Provider: "local", ObjectKey: key, MimeType: "audio/mpeg", Status: model.ResourceStatusReady, Size: int64(len(audio)), DurationMs: 1000}
	if err := db.Create(&resource).Error; err != nil {
		t.Fatal(err)
	}
	workbench := team.NewCanvasWorkspace(db, svc.CanvasService(), svc.ResourceService(), svc)
	asset, _ := json.Marshal(map[string]any{"id": "reference-asset", "kind": "audio", "title": "参考音频", "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:reference", "mimeType": "audio/mpeg", "bytes": len(audio), "width": 0, "height": 0, "durationMs": 1000}})
	if _, err := workbench.CreateAsset(token, asset); err != nil {
		t.Fatal(err)
	}
	canvas := json.RawMessage(`{"id":"audio-canvas","revision":0,"title":"配音","nodes":[{"id":"reference-node","type":"audio","metadata":{"status":"success","assetId":"reference-asset","storageKey":"resource:reference"}},{"id":"speech","type":"audio","metadata":{"model":"beeftv::fixture-speech","prompt":"你好🙂","audioVoice":"auto","audioFormat":"mp3","audioSpeed":"1.5","audioPitch":"2","audioVolume":"0.8"}}],"connections":[{"id":"reference-edge","fromNodeId":"reference-node","toNodeId":"speech"}]}`)
	if _, err := workbench.CreateCanvas(token, canvas); err != nil {
		t.Fatal(err)
	}
	pricing := points.New(db)
	rate := points.AudioRate{ModelKey: "beeftv::fixture-speech", Voice: "auto", Format: "mp3", PointsPerThousand: 1000, APICostMicrosPerThousand: 200000}
	if _, err := pricing.SaveAudioRates(0, []points.AudioRate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	service := team.NewGeneration(db, svc, svc.TaskService())
	if _, err := service.Quote(token, "audio-canvas", "speech"); !errors.Is(err, team.ErrGenerationPricing) {
		t.Fatalf("unpriced combination was accepted: %v", err)
	}
	rate.AdvancedRates = []points.AudioAdvancedRate{{AudioSpeed: "1.5", AudioPitch: "2", AudioVolume: "0.8", ReferenceAudios: 1, PointsPerThousand: 2000, APICostMicrosPerThousand: 500000}}
	if _, err := pricing.SaveAudioRates(1, []points.AudioRate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.Resource{}).Where("id = ?", "reference").Update("user_id", "other").Error; err != nil {
		t.Fatal(err)
	}
	if _, err := service.Quote(token, "audio-canvas", "speech"); !errors.Is(err, team.ErrGenerationMode) {
		t.Fatalf("foreign reference was accepted: %v", err)
	}
	if err := db.Model(&model.Resource{}).Where("id = ?", "reference").Update("user_id", group.ID).Error; err != nil {
		t.Fatal(err)
	}
	quote, err := service.Quote(token, "audio-canvas", "speech")
	if err != nil || quote.Pricing.Points != 6 || quote.Pricing.ReferenceAudios != 1 {
		t.Fatalf("audio quote: %+v %v", quote, err)
	}
	request := team.GenerationRequest{OperationID: "audio-operation", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision}
	charge, replayed, err := service.Submit(token, request)
	if err != nil || replayed || charge.AudioSpeed != "1.5" || charge.AudioPitch != "2" || charge.AudioVolume != "0.8" || charge.MediaReferenceSnapshot == "" || charge.Points != 6 {
		t.Fatalf("audio admission failed: %+v replayed=%t err=%v", charge, replayed, err)
	}
	if old, replayed, err := service.Submit(token, request); err != nil || !replayed || old.ID != charge.ID {
		t.Fatalf("audio replay failed: replayed=%t err=%v", replayed, err)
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
	attempt := &model.RouteAttempt{ID: "audio-attempt", TaskID: task.ID, ChannelID: beeftv.ChannelID, Status: "dispatching", DispatchState: "not_sent", StartedAt: time.Now()}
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
	omitPitch.Store(true)
	_, err = generation.Execute(ctx, input)
	var unknown generation.SubmissionUnknownError
	if !errors.As(err, &unknown) || posts.Load() != 0 || uploads.Load() != 0 {
		t.Fatalf("frozen audio request reached upload or generation: posts=%d uploads=%d err=%v", posts.Load(), uploads.Load(), err)
	}
	if err := db.Delete(&frozen).Error; err != nil {
		t.Fatal(err)
	}
	omitPitch.Store(true)
	if _, err := generation.Execute(ctx, input); err == nil || posts.Load() != 0 || uploads.Load() != 0 {
		t.Fatalf("unsupported priced pitch reached upload or generation: posts=%d uploads=%d err=%v", posts.Load(), uploads.Load(), err)
	}
	omitPitch.Store(false)
	result, err := generation.Execute(ctx, input)
	if err != nil || result["mode"] != "audio" {
		t.Fatalf("managed audio request failed: %v", err)
	}
	if posts.Load() != 1 || uploads.Load() != 1 || submitted.Operation != "synthesize" || submitted.Input.Prompt != "你好🙂" || len(submitted.Input.References) != 1 || submitted.Input.References[0].Kind != "audio" || submitted.Options["speed"] != 1.5 || submitted.Options["pitch"] != float64(2) || submitted.Options["volume"] != 0.8 {
		t.Fatalf("managed request does not match quote: posts=%d uploads=%d request=%+v", posts.Load(), uploads.Load(), submitted)
	}
	if err := os.Remove(path); err != nil {
		t.Fatal(err)
	}
	if _, err := generation.Execute(ctx, input); err != nil || posts.Load() != 1 || uploads.Load() != 1 || queries.Load() == 0 {
		t.Fatalf("original task recovery failed: posts=%d uploads=%d queries=%d err=%v", posts.Load(), uploads.Load(), queries.Load(), err)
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
		t.Fatalf("audio settlement failed: %+v %v", status, err)
	}
	balance, err := teams.PointAccount(group.ID, owner)
	if err != nil || balance.Account.Balance != 94 {
		t.Fatalf("audio balance failed: %+v %v", balance.Account, err)
	}
}
