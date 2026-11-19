package handler

import (
	"bytes"
	"context"
	"encoding/binary"
	"encoding/json"
	"errors"
	"io"
	"mime/multipart"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/outbound"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
	localtask "infinite-canvas/backend/internal/task"
	"infinite-canvas/backend/internal/team"
	"infinite-canvas/backend/internal/transcription"
	"infinite-canvas/backend/internal/workspace"

	"github.com/gin-gonic/gin"
	"gorm.io/gorm"
)

type cloudTestMedia struct {
	app            *app.Service
	teamID         string
	mutateOnSecond *atomic.Int32
}

func (m cloudTestMedia) Open(_ context.Context, id string) (transcription.Media, io.ReadCloser, error) {
	resource, body, err := m.app.OpenResource(m.teamID, id)
	if err != nil {
		return transcription.Media{}, nil, err
	}
	if m.mutateOnSecond != nil && m.mutateOnSecond.Add(1) > 1 {
		data, readErr := io.ReadAll(body)
		_ = body.Close()
		if readErr != nil {
			return transcription.Media{}, nil, readErr
		}
		data[len(data)-1]++
		body = io.NopCloser(bytes.NewReader(data))
	}
	return transcription.Media{MimeType: resource.MimeType}, body, nil
}

func cloudVideoFixture(t *testing.T) ([]byte, int64, string) {
	t.Helper()
	dir := t.TempDir()
	webDir, err := filepath.Abs(filepath.Join("..", "..", "..", "web"))
	if err != nil {
		t.Fatal(err)
	}
	generate := exec.Command("node", "test/fixtures/team-transcription-ffmpeg-wasm.mjs", dir)
	generate.Dir = webDir
	if output, err := generate.CombinedOutput(); err != nil {
		t.Fatalf("generate isolated video fixture: %v\n%s", err, output)
	}
	manifest, err := os.ReadFile(filepath.Join(dir, "manifest.json"))
	if err != nil {
		t.Fatal(err)
	}
	var items []struct {
		Name    string `json:"name"`
		Samples int64  `json:"samples"`
	}
	if err := json.Unmarshal(manifest, &items); err != nil {
		t.Fatal(err)
	}
	var samples int64
	for _, item := range items {
		if item.Name == "scene.mp4" {
			samples = item.Samples
		}
	}
	if samples < 1 {
		t.Fatal("missing video fixture samples")
	}
	video, err := os.ReadFile(filepath.Join(dir, "scene.mp4"))
	if err != nil {
		t.Fatal(err)
	}
	binary, goName := filepath.Join(dir, "fake_decoder"), "go"
	if runtime.GOOS == "windows" {
		binary += ".exe"
		goName += ".exe"
	}
	build := exec.Command(filepath.Join(runtime.GOROOT(), "bin", goName), "build", "-o", binary, filepath.Join(dir, "fake_decoder.go"))
	build.Dir = dir
	build.Env = append(os.Environ(), "GOTOOLCHAIN=local", "GOWORK=off", "GOENV=off", "GOPROXY=off", "CGO_ENABLED=0")
	if output, err := build.CombinedOutput(); err != nil {
		t.Fatalf("build isolated decoder: %v\n%s", err, output)
	}
	return video, samples, binary
}

func TestTeamCloudTranscriptionQuoteAndSendFence(t *testing.T) {
	var catalogReads, sends atomic.Int32
	var drop, block atomic.Bool
	permits := make(chan struct{}, 4)
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		origin := "http://" + r.Host
		w.Header().Set("Content-Type", "application/json")
		switch r.URL.Path {
		case "/api/oauth/device/code":
			_ = json.NewEncoder(w).Encode(map[string]any{"device_code": "fixture-device", "user_code": "ABCD-EFGH", "verification_uri": origin + "/desktop-auth", "expires_in": 60, "interval": 1})
		case "/api/oauth/device/token":
			_ = json.NewEncoder(w).Encode(map[string]any{"api_key": "fixture-key", "base_url": origin + "/v1", "token_id": 101, "market": "enterprise", "group": "enterprise", "account": map[string]any{"id": 7}})
		case "/api/oauth/device/complete":
			_, _ = io.WriteString(w, `{"success":true}`)
		case "/v1/beeftv/connection":
			_, _ = io.WriteString(w, `{"market":"enterprise","token_id":101,"account":{"id":7}}`)
		case "/v1/audio/transcriptions":
			sends.Add(1)
			if r.Method != http.MethodPost || r.Header.Get("Authorization") != "Bearer fixture-key" || r.ParseMultipartForm(26<<20) != nil || r.FormValue("model") != "fixture-whisper" || r.FormValue("response_format") != "verbose_json" {
				t.Error("unexpected fake upstream request")
				http.Error(w, "invalid", http.StatusBadRequest)
				return
			}
			if block.Load() {
				select {
				case <-permits:
				case <-r.Context().Done():
					return
				}
			}
			if drop.Load() {
				connection, _, err := w.(http.Hijacker).Hijack()
				if err == nil {
					_ = connection.Close()
				}
				return
			}
			_, _ = io.WriteString(w, `{"language":"zh","segments":[{"start":0.1,"end":0.4,"text":"测试"}]}`)
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(upstream.Close)
	dir := t.TempDir()
	provider, err := workspace.NewProviderConfig(filepath.Join(dir, "provider"))
	if err != nil {
		t.Fatal(err)
	}
	connection, err := beeftv.New(beeftv.Options{DataDir: dir, Origin: upstream.URL, Provider: provider, HTTPClient: upstream.Client(), OpenURL: func(string) error { return nil }, Sleep: func(time.Duration) {}, FetchCatalog: func(string, string) ([]beeftv.CatalogModel, error) {
		catalogReads.Add(1)
		return []beeftv.CatalogModel{{ID: "fixture-whisper", DisplayName: "Fixture", SupportedEndpointTypes: []string{"audio.transcriptions"}}}, nil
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
		t.Fatalf("fake connection state: %s", connection.Status().State)
	}

	f := newTranscriptionHTTPFixture(t)
	f.app.SetBeefTV(connection)
	if err := f.db.AutoMigrate(&model.TeamTranscriptionQuote{}, &model.TeamTranscriptionSubmission{}); err != nil {
		t.Fatal(err)
	}
	if err := f.db.Model(&model.TeamPointAccount{}).Where("team_id = ?", f.teamID).Update("balance", 1000).Error; err != nil {
		t.Fatal(err)
	}
	media := transcriptionTestWAV()
	binary.LittleEndian.PutUint32(media[24:28], 16000)
	binary.LittleEndian.PutUint32(media[28:32], 32000)
	mediaKind, mediaName, samples := "audio", "safe.wav", int64(8000)
	if os.Getenv("RUN_TEAM_TRANSCRIPTION_FORMATS") == "1" && (runtime.GOOS == "windows" || runtime.GOOS == "linux") {
		var decoder string
		media, samples, decoder = cloudVideoFixture(t)
		mediaKind, mediaName = "video", "scene.mp4"
		t.Setenv("CANVAS_FFMPEG_PATH", decoder)
	}
	var upload bytes.Buffer
	form := multipart.NewWriter(&upload)
	file, err := form.CreateFormFile("file", mediaName)
	if err != nil {
		t.Fatal(err)
	}
	_, _ = file.Write(media)
	_ = form.WriteField("kind", mediaKind)
	_ = form.Close()
	uploadReq, _ := http.NewRequest(http.MethodPost, f.server.URL+"/api/team/resources", &upload)
	uploadReq.Header.Set("Authorization", "Bearer "+f.editorToken)
	uploadReq.Header.Set("Content-Type", form.FormDataContentType())
	uploadReq.Header.Set("X-Idempotency-Key", "cloud-fixture-upload")
	uploaded, err := http.DefaultClient.Do(uploadReq)
	if err != nil {
		t.Fatal(err)
	}
	var uploadedBody struct {
		Data team.MediaView `json:"data"`
	}
	if uploaded.StatusCode != http.StatusOK || json.NewDecoder(uploaded.Body).Decode(&uploadedBody) != nil || uploadedBody.Data.ID == "" {
		t.Fatalf("fixture upload failed: %d", uploaded.StatusCode)
	}
	_ = uploaded.Body.Close()
	f.resourceID = uploadedBody.Data.ID
	assetData := map[string]any{"storageKey": "resource:" + f.resourceID, "url": "/api/team/resources/" + f.resourceID + "/file", "mimeType": uploadedBody.Data.MimeType, "bytes": len(media), "durationMs": 3600000}
	if mediaKind == "video" {
		assetData["width"], assetData["height"] = 64, 64
	}
	asset, _ := json.Marshal(map[string]any{"id": "cloud-fixture-asset", "kind": mediaKind, "title": "fixture", "coverUrl": "", "tags": []string{}, "data": assetData})
	if _, err := f.workspace.CreateAsset(f.editorToken, asset); err != nil {
		t.Fatal(err)
	}
	canvas, _ := json.Marshal(map[string]any{"id": "cloud-canvas", "revision": 0, "title": "fixture", "nodes": []any{map[string]any{"id": "cloud-node", "type": mediaKind, "metadata": map[string]any{"storageKey": "resource:" + f.resourceID, "assetId": "cloud-fixture-asset"}}}, "connections": []any{}})
	if _, err := f.workspace.CreateCanvas(f.editorToken, canvas); err != nil {
		t.Fatal(err)
	}
	if err := f.db.Model(&model.Resource{}).Where("id = ?", f.resourceID).Update("duration_ms", 3600000).Error; err != nil {
		t.Fatal(err)
	}
	router := TeamMemberHandler(f.members, points.New(f.db), f.workspace, team.NewGeneration(f.db, f.app, f.app.TaskService()), nil, "fixture-owner")
	server := httptest.NewServer(router)
	t.Cleanup(server.Close)
	call := func(method, path, token string, payload any) (int, []byte) {
		t.Helper()
		var body io.Reader
		if payload != nil {
			encoded, _ := json.Marshal(payload)
			body = bytes.NewReader(encoded)
		}
		req, _ := http.NewRequest(method, server.URL+path, body)
		req.Header.Set("Authorization", "Bearer "+token)
		req.Header.Set("Content-Type", "application/json")
		response, callErr := http.DefaultClient.Do(req)
		if callErr != nil {
			t.Fatal(callErr)
		}
		defer response.Body.Close()
		data, _ := io.ReadAll(response.Body)
		return response.StatusCode, data
	}
	pricing := team.NewTeamTranscriptionPricing(f.db, f.app)
	owners := &rateOwners{role: model.UserRoleAdmin}
	ownerRouter := gin.New()
	ownerRouter.Use(RuntimeDependenciesMiddleware(RuntimeDependencies{DesktopTrust: func(req *http.Request) bool { return req.Header.Get("X-Test-Trusted") == "yes" }}))
	RegisterTeamTranscriptionPricingRoutes(ownerRouter.Group("/api"), owners, pricing)
	ownerCall := func(method, path, body string, trusted, external bool) *httptest.ResponseRecorder {
		req := httptest.NewRequest(method, "http://localhost:8080"+path, strings.NewReader(body))
		req.RemoteAddr = "127.0.0.1:4000"
		req.Header.Set("Content-Type", "application/json")
		if trusted {
			req.Header.Set("X-Test-Trusted", "yes")
		}
		if external {
			req = WithExternalBusinessPrincipal(req, false)
		}
		response := httptest.NewRecorder()
		ownerRouter.ServeHTTP(response, req)
		return response
	}
	beforeRefresh := catalogReads.Load()
	if response := ownerCall(http.MethodGet, "/api/settings/transcription-point-rates", "", true, false); response.Code != http.StatusOK || catalogReads.Load() != beforeRefresh {
		t.Fatal("reading owner rates refreshed the fake catalog")
	}
	for _, unauthorized := range []struct{ trusted, external bool }{{false, false}, {true, true}} {
		if response := ownerCall(http.MethodPost, "/api/settings/transcription-models/refresh", "{}", unauthorized.trusted, unauthorized.external); response.Code != http.StatusForbidden || catalogReads.Load() != beforeRefresh {
			t.Fatal("unauthorized catalog refresh was allowed")
		}
	}
	if response := ownerCall(http.MethodPost, "/api/settings/transcription-models/refresh", "{}", true, false); response.Code != http.StatusOK || catalogReads.Load() != beforeRefresh+1 {
		t.Fatalf("explicit owner catalog refresh failed: %d %s", response.Code, response.Body.String())
	}
	baselineCatalog := catalogReads.Load()
	request := team.TeamTranscriptionRequest{OperationID: "cloud-operation", CanvasID: "cloud-canvas", CanvasRevision: 1, NodeID: "cloud-node", ResourceID: f.resourceID, Model: "fixture-whisper", Language: "zh"}
	path := "/api/team/canvases/cloud-canvas/transcription-quotes"
	if status, _ := call(http.MethodPost, path, f.editorToken, request); status != http.StatusBadRequest {
		t.Fatalf("unpriced quote status = %d", status)
	}
	rateBody := `{"revision":0,"items":[{"modelId":"fixture-whisper","pointsPerMinute":120}]}`
	if response := ownerCall(http.MethodPut, "/api/settings/transcription-point-rates", rateBody, false, false); response.Code != http.StatusForbidden {
		t.Fatal("untrusted rate edit was allowed")
	}
	if response := ownerCall(http.MethodPut, "/api/settings/transcription-point-rates", rateBody, true, false); response.Code != http.StatusOK {
		t.Fatalf("owner rate save failed: %d %s", response.Code, response.Body.String())
	}
	if response := ownerCall(http.MethodPut, "/api/settings/transcription-point-rates", rateBody, true, false); response.Code != http.StatusConflict {
		t.Fatal("stale rate version was accepted")
	}
	if status, _ := call(http.MethodPost, path, f.viewerToken, request); status != http.StatusForbidden {
		t.Fatalf("viewer quote status = %d", status)
	}
	if status, _ := call(http.MethodPost, path, f.foreignToken, request); status == http.StatusOK {
		t.Fatal("foreign team obtained quote")
	}
	if err := f.db.Model(&model.Resource{}).Where("id = ?", f.resourceID).Update("provider", "fixture-remote").Error; err != nil {
		t.Fatal(err)
	}
	if status, body := call(http.MethodPost, path, f.editorToken, request); status != http.StatusBadRequest || !bytes.Contains(body, []byte("本地保存")) {
		t.Fatalf("remote fixture was not explicitly rejected: %d %s", status, body)
	}
	if err := f.db.Model(&model.Resource{}).Where("id = ?", f.resourceID).Update("provider", "local").Error; err != nil {
		t.Fatal(err)
	}
	status, raw := call(http.MethodPost, path, f.editorToken, request)
	var envelope struct {
		Data team.TeamCloudTranscriptionQuote `json:"data"`
	}
	expectedPoints := (samples*120 + transcription.TeamCloudSampleRate*60 - 1) / (transcription.TeamCloudSampleRate * 60)
	expectedDuration := (samples*1000 + transcription.TeamCloudSampleRate - 1) / transcription.TeamCloudSampleRate
	if status != http.StatusOK || json.Unmarshal(raw, &envelope) != nil || envelope.Data.Points != expectedPoints || envelope.Data.DurationMs != expectedDuration || sends.Load() != 0 || catalogReads.Load() != baselineCatalog {
		t.Fatalf("invalid quote: status=%d body=%s", status, raw)
	}
	confirm := team.TeamCloudTranscriptionConfirm{OperationID: request.OperationID, CanvasID: request.CanvasID, QuoteID: envelope.Data.QuoteID}
	confirmPath := "/api/team/canvases/cloud-canvas/cloud-transcriptions"
	status, raw = call(http.MethodPost, confirmPath, f.editorToken, confirm)
	var submitted struct {
		Data team.TeamCloudTranscriptionView `json:"data"`
	}
	if status != http.StatusOK || json.Unmarshal(raw, &submitted) != nil || submitted.Data.TaskID == "" || sends.Load() != 0 {
		t.Fatalf("confirmation failed: status=%d body=%s", status, raw)
	}
	status, replay := call(http.MethodPost, confirmPath, f.editorToken, confirm)
	var replayed struct {
		Data team.TeamCloudTranscriptionView `json:"data"`
	}
	if status != http.StatusOK || json.Unmarshal(replay, &replayed) != nil || replayed.Data.TaskID != submitted.Data.TaskID {
		t.Fatalf("replay failed: status=%d body=%s", status, replay)
	}
	if status, _ := call(http.MethodGet, confirmPath+"/"+request.OperationID, f.otherToken, nil); status == http.StatusOK {
		t.Fatal("other member read cloud operation")
	}
	var account model.TeamPointAccount
	if err := f.db.First(&account, "team_id = ?", f.teamID).Error; err != nil || account.Balance != 1000-expectedPoints {
		t.Fatalf("unexpected balance: %d %v", account.Balance, err)
	}
	var task model.Task
	if err := f.db.First(&task, "id = ?", submitted.Data.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	expires := time.Now().Add(time.Minute)
	if err := f.db.Model(&task).Updates(map[string]any{"status": model.TaskStatusRunning, "lease_owner": "fixture-worker", "lease_expires_at": expires, "attempts": 1}).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.db.First(&task, "id = ?", task.ID).Error; err != nil {
		t.Fatal(err)
	}
	credential, err := connection.Resolve()
	if err != nil {
		t.Fatal(err)
	}
	client := transcription.NewClient(credential.BaseURL)
	client.Model, client.APIKey, client.HTTP = request.Model, credential.APIKey, upstream.Client()
	executor := &transcription.Executor{Media: cloudTestMedia{app: f.app, teamID: f.teamID}, Client: client}
	if err := localtask.PrepareTeamCloudTranscriptionExecutor(outbound.WithPersonalEgress(context.Background()), repository.New(f.db), &task, executor, connection, credential); err == nil {
		t.Fatal("personal egress could bypass the team transport fence")
	}
	if err := localtask.PrepareTeamCloudTranscriptionExecutor(context.Background(), repository.New(f.db), &task, executor, connection, credential); err != nil {
		t.Fatal(err)
	}
	result, err := executor.Run(context.Background(), f.resourceID, "zh", nil)
	if err != nil || len(result.Segments) != 1 || sends.Load() != 1 {
		t.Fatalf("fake cloud send failed: %v sends=%d", err, sends.Load())
	}
	cloud, recovered, err := localtask.RecoverTeamCloudTranscription(repository.New(f.db), &task)
	if err != nil || !cloud || recovered == nil || len(recovered.Segments) != 1 || sends.Load() != 1 {
		t.Fatalf("received result recovery failed: %v", err)
	}
	encoded, _ := json.Marshal(result)
	if err := f.db.Model(&task).Updates(map[string]any{"status": model.TaskStatusSucceeded, "result_json": string(encoded)}).Error; err != nil {
		t.Fatal(err)
	}
	var charge model.TeamGenerationCharge
	if err := f.db.First(&charge, "task_id = ?", task.ID).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.db.Transaction(func(tx *gorm.DB) error { _, err := team.ReconcileTeamTranscription(tx, charge); return err }); err != nil {
		t.Fatal(err)
	}
	if err := f.db.First(&charge, "id = ?", charge.ID).Error; err != nil || charge.Status != "settled" {
		t.Fatalf("charge not settled: %s %v", charge.Status, err)
	}
	status, raw = call(http.MethodGet, confirmPath+"/"+request.OperationID, f.editorToken, nil)
	if status != http.StatusOK || !bytes.Contains(raw, []byte("测试")) || catalogReads.Load() != baselineCatalog {
		t.Fatalf("result retrieval failed: status=%d body=%s", status, raw)
	}

	newPending := func(canvasID, nodeID, operationID string, tokens ...string) (model.Task, *transcription.Executor) {
		t.Helper()
		memberToken := f.editorToken
		if len(tokens) > 0 {
			memberToken = tokens[0]
		}
		canvas, _ := json.Marshal(map[string]any{"id": canvasID, "revision": 0, "title": "fixture", "nodes": []any{map[string]any{"id": nodeID, "type": mediaKind, "metadata": map[string]any{"storageKey": "resource:" + f.resourceID, "assetId": "cloud-fixture-asset"}}}, "connections": []any{}})
		if _, err := f.workspace.CreateCanvas(f.editorToken, canvas); err != nil {
			t.Fatal(err)
		}
		request := team.TeamTranscriptionRequest{OperationID: operationID, CanvasID: canvasID, CanvasRevision: 1, NodeID: nodeID, ResourceID: f.resourceID, Model: "fixture-whisper", Language: "zh"}
		code, body := call(http.MethodPost, "/api/team/canvases/"+canvasID+"/transcription-quotes", memberToken, request)
		var quoted struct {
			Data team.TeamCloudTranscriptionQuote `json:"data"`
		}
		if code != http.StatusOK || json.Unmarshal(body, &quoted) != nil || quoted.Data.QuoteID == "" {
			t.Fatalf("quote %s failed: %d %s", operationID, code, body)
		}
		confirm := team.TeamCloudTranscriptionConfirm{OperationID: operationID, CanvasID: canvasID, QuoteID: quoted.Data.QuoteID}
		code, body = call(http.MethodPost, "/api/team/canvases/"+canvasID+"/cloud-transcriptions", memberToken, confirm)
		var submitted struct {
			Data team.TeamCloudTranscriptionView `json:"data"`
		}
		if code != http.StatusOK || json.Unmarshal(body, &submitted) != nil || submitted.Data.TaskID == "" {
			t.Fatalf("confirm %s failed: %d %s", operationID, code, body)
		}
		var next model.Task
		if err := f.db.First(&next, "id = ?", submitted.Data.TaskID).Error; err != nil {
			t.Fatal(err)
		}
		leaseExpiry := time.Now().Add(time.Minute)
		if err := f.db.Model(&next).Updates(map[string]any{"status": model.TaskStatusRunning, "lease_owner": "fixture-worker", "lease_expires_at": leaseExpiry, "attempts": 1}).Error; err != nil {
			t.Fatal(err)
		}
		if err := f.db.First(&next, "id = ?", next.ID).Error; err != nil {
			t.Fatal(err)
		}
		nextClient := transcription.NewClient(credential.BaseURL)
		nextClient.Model, nextClient.APIKey, nextClient.HTTP = request.Model, credential.APIKey, upstream.Client()
		return next, &transcription.Executor{Media: cloudTestMedia{app: f.app, teamID: f.teamID}, Client: nextClient}
	}
	unknownTask, unknownExecutor := newPending("unknown-canvas", "unknown-node", "unknown-operation")
	if err := localtask.PrepareTeamCloudTranscriptionExecutor(context.Background(), repository.New(f.db), &unknownTask, unknownExecutor, connection, credential); err != nil {
		t.Fatal(err)
	}
	drop.Store(true)
	if _, err := unknownExecutor.Run(context.Background(), f.resourceID, "zh", nil); err == nil || sends.Load() != 2 {
		t.Fatal("dropped response did not produce an uncertain send")
	}
	drop.Store(false)
	if _, _, err := localtask.RecoverTeamCloudTranscription(repository.New(f.db), &unknownTask); err == nil || sends.Load() != 2 {
		t.Fatal("uncertain send was eligible for retry")
	}
	if err := f.db.Model(&unknownTask).Update("status", model.TaskStatusFailed).Error; err != nil {
		t.Fatal(err)
	}
	var unknownCharge model.TeamGenerationCharge
	if err := f.db.First(&unknownCharge, "task_id = ?", unknownTask.ID).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.db.Transaction(func(tx *gorm.DB) error {
		blocked, err := team.TeamTranscriptionRefundBlocked(tx, unknownCharge)
		if err != nil || !blocked {
			t.Fatal("uncertain send was refundable", err)
		}
		_, err = team.ReconcileTeamTranscription(tx, unknownCharge)
		return err
	}); err != nil {
		t.Fatal(err)
	}
	if err := f.db.First(&unknownCharge, "id = ?", unknownCharge.ID).Error; err != nil || unknownCharge.Status != "reserved" {
		t.Fatal("uncertain send lost its reservation", err)
	}
	if _, err := f.members.ResolveGeneration(f.teamID, unknownCharge.ID, f.owner, "refunded", "fixture review"); !errors.Is(err, team.ErrGenerationReview) {
		t.Fatalf("manual refund of uncertain request: %v", err)
	}
	generator := team.NewGeneration(f.db, f.app, f.app.TaskService())
	if _, err := generator.Status(f.editorToken, unknownCharge.ID); !errors.Is(err, team.ErrForbidden) {
		t.Fatalf("generic status exposed transcription: %v", err)
	}
	if _, err := generator.StatusByTask(f.otherToken, unknownTask.ID); !errors.Is(err, team.ErrForbidden) {
		t.Fatalf("generic status exposed another member: %v", err)
	}
	if _, err := generator.Cancel(context.Background(), f.editorToken, unknownTask.ID); !errors.Is(err, team.ErrForbidden) {
		t.Fatalf("generic cancel allowed transcription: %v", err)
	}
	if _, err := generator.RecoverDelivery(context.Background(), f.editorToken, unknownTask.ID); !errors.Is(err, team.ErrForbidden) {
		t.Fatalf("generic recovery allowed transcription: %v", err)
	}
	for _, route := range []struct{ method, path string }{
		{http.MethodGet, "/api/team/generation/" + unknownCharge.ID},
		{http.MethodGet, "/api/team/generation/task/" + unknownTask.ID},
		{http.MethodPost, "/api/team/generation/task/" + unknownTask.ID + "/cancel"},
		{http.MethodPost, "/api/team/generation/task/" + unknownTask.ID + "/recover-delivery"},
	} {
		if code, body := call(route.method, route.path, f.editorToken, nil); code != http.StatusForbidden {
			t.Fatalf("generic route %s %s: %d %s", route.method, route.path, code, body)
		}
	}

	changedTask, changedExecutor := newPending("changed-canvas", "changed-node", "changed-operation")
	changedExecutor.Media = cloudTestMedia{app: f.app, teamID: f.teamID, mutateOnSecond: &atomic.Int32{}}
	if err := localtask.PrepareTeamCloudTranscriptionExecutor(context.Background(), repository.New(f.db), &changedTask, changedExecutor, connection, credential); err != nil {
		t.Fatal(err)
	}
	if _, err := changedExecutor.Run(context.Background(), f.resourceID, "zh", nil); err == nil || sends.Load() != 2 {
		t.Fatal("changed source reached the fake upstream")
	}
	var changedCharge model.TeamGenerationCharge
	if err := f.db.First(&changedCharge, "task_id = ?", changedTask.ID).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.db.Model(&changedTask).Update("status", model.TaskStatusFailed).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.db.Transaction(func(tx *gorm.DB) error { _, err := team.ReconcileTeamTranscription(tx, changedCharge); return err }); err != nil {
		t.Fatal(err)
	}
	if err := f.db.First(&changedCharge, "id = ?", changedCharge.ID).Error; err != nil || changedCharge.Status != "refunded" {
		t.Fatal("definitely unsent request was not refunded", err)
	}

	canvasTask, canvasExecutor := newPending("mutated-canvas", "mutated-node", "canvas-operation")
	if err := localtask.PrepareTeamCloudTranscriptionExecutor(context.Background(), repository.New(f.db), &canvasTask, canvasExecutor, connection, credential); err != nil {
		t.Fatal(err)
	}
	if err := f.db.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ?", "mutated-canvas", f.teamID).Update("revision", 2).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := canvasExecutor.Run(context.Background(), f.resourceID, "zh", nil); err == nil || sends.Load() != 2 {
		t.Fatal("changed canvas reached the fake upstream")
	}
	if err := f.db.Model(&canvasTask).Update("status", model.TaskStatusFailed).Error; err != nil {
		t.Fatal(err)
	}

	_, invitation, err := f.members.Invite(f.teamID, f.owner, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	revokedMember, revokedToken, err := f.members.Join(invitation, "revoked-cloud", "revoked-cloud", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	revokedTask, revokedExecutor := newPending("revoked-canvas", "revoked-node", "revoked-operation", revokedToken)
	if err := localtask.PrepareTeamCloudTranscriptionExecutor(context.Background(), repository.New(f.db), &revokedTask, revokedExecutor, connection, credential); err != nil {
		t.Fatal(err)
	}
	inactive := false
	if err := f.members.UpdateMember(f.teamID, revokedMember.ID, f.owner, "", &inactive); err != nil {
		t.Fatal(err)
	}
	if _, err := revokedExecutor.Run(context.Background(), f.resourceID, "zh", nil); err == nil || sends.Load() != 2 {
		t.Fatal("revoked member reached the fake upstream")
	}
	if status, _ := call(http.MethodGet, "/api/team/canvases/revoked-canvas/cloud-transcriptions/revoked-operation", revokedToken, nil); status == http.StatusOK {
		t.Fatal("revoked member read the operation")
	}
	if err := f.db.Model(&revokedTask).Update("status", model.TaskStatusFailed).Error; err != nil {
		t.Fatal(err)
	}

	priceTask, priceExecutor := newPending("price-canvas", "price-node", "price-operation")
	if err := localtask.PrepareTeamCloudTranscriptionExecutor(context.Background(), repository.New(f.db), &priceTask, priceExecutor, connection, credential); err != nil {
		t.Fatal(err)
	}
	if _, err := pricing.Save(1, []team.TeamTranscriptionRate{{ModelID: "fixture-whisper", PointsPerMinute: 240}}, "fixture-owner"); err != nil {
		t.Fatal(err)
	}
	if _, err := priceExecutor.Run(context.Background(), f.resourceID, "zh", nil); err == nil || sends.Load() != 2 {
		t.Fatal("changed price reached the fake upstream")
	}
	var priceSubmission model.TeamTranscriptionSubmission
	if err := f.db.First(&priceSubmission, "task_id = ?", priceTask.ID).Error; err != nil || priceSubmission.State != model.TeamTranscriptionReady {
		t.Fatal("changed price altered send state", err)
	}
	if err := f.db.Model(&priceTask).Update("status", model.TaskStatusFailed).Error; err != nil {
		t.Fatal(err)
	}

	workerTask, _ := newPending("worker-canvas", "worker-node", "worker-operation")
	if err := f.db.Model(&workerTask).Updates(map[string]any{"status": model.TaskStatusQueued, "lease_owner": "", "lease_expires_at": nil, "attempts": 1}).Error; err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	f.app.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = f.app.StopWorker(ctx)
	})
	workerDeadline := time.Now().Add(15 * time.Second)
	for time.Now().Before(workerDeadline) {
		if err := f.db.First(&workerTask, "id = ?", workerTask.ID).Error; err != nil {
			t.Fatal(err)
		}
		if workerTask.Status == model.TaskStatusSucceeded || workerTask.Status == model.TaskStatusFailed {
			break
		}
		time.Sleep(20 * time.Millisecond)
	}
	if workerTask.Status != model.TaskStatusSucceeded || sends.Load() != 3 || workerTask.Attempts < 2 {
		t.Fatalf("actual worker did not recover ready task: status=%s attempts=%d error=%s sends=%d", workerTask.Status, workerTask.Attempts, workerTask.Error, sends.Load())
	}
	if err := f.db.Model(&workerTask).Updates(map[string]any{"status": model.TaskStatusQueued, "lease_owner": "", "lease_expires_at": nil, "completed_at": nil, "result_json": "", "attempts": 2}).Error; err != nil {
		t.Fatal(err)
	}
	workerDeadline = time.Now().Add(15 * time.Second)
	for time.Now().Before(workerDeadline) {
		if err := f.db.First(&workerTask, "id = ?", workerTask.ID).Error; err != nil {
			t.Fatal(err)
		}
		if workerTask.Status == model.TaskStatusSucceeded && workerTask.Attempts >= 3 {
			break
		}
		time.Sleep(20 * time.Millisecond)
	}
	if workerTask.Status != model.TaskStatusSucceeded || workerTask.Attempts < 3 || sends.Load() != 3 {
		t.Fatalf("actual worker repeated a received request: status=%s attempts=%d sends=%d", workerTask.Status, workerTask.Attempts, sends.Load())
	}
	if os.Getenv("RUN_TEAM_TRANSCRIPTION_BROWSER") == "1" {
		other, err := f.members.Authenticate(f.otherToken)
		if err != nil {
			t.Fatal(err)
		}
		viewer, err := f.members.Authenticate(f.viewerToken)
		if err != nil {
			t.Fatal(err)
		}
		foreign, err := f.members.Authenticate(f.foreignToken)
		if err != nil {
			t.Fatal(err)
		}
		webDir, err := filepath.Abs(filepath.Join("..", "..", "..", "web"))
		if err != nil {
			t.Fatal(err)
		}
		browserServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			switch {
			case r.URL.Path == "/__transcription_fixture":
				_ = json.NewEncoder(w).Encode(map[string]any{"canvasId": "cloud-canvas", "nodeId": "cloud-node", "resourceId": f.resourceID, "assetId": "cloud-fixture-asset", "kind": mediaKind, "editor": map[string]any{"member": f.editor, "session": f.editorToken}, "other": map[string]any{"member": other, "session": f.otherToken}, "viewer": map[string]any{"member": viewer, "session": f.viewerToken}, "foreign": map[string]any{"member": foreign, "session": f.foreignToken}})
			case r.URL.Path == "/__control/state":
				_ = json.NewEncoder(w).Encode(map[string]any{"sends": sends.Load()})
			case r.URL.Path == "/__control/block":
				block.Store(true)
				w.WriteHeader(http.StatusNoContent)
			case r.URL.Path == "/__control/release":
				block.Store(false)
				permits <- struct{}{}
				w.WriteHeader(http.StatusNoContent)
			case r.URL.Path == "/__control/drop":
				drop.Store(r.URL.Query().Get("on") == "1")
				w.WriteHeader(http.StatusNoContent)
			case strings.HasPrefix(r.URL.Path, "/api/team/"):
				router.ServeHTTP(w, r)
			case r.URL.Path == "/parent":
				w.Header().Set("Content-Type", "text/html; charset=utf-8")
				_, _ = io.WriteString(w, `<!doctype html><meta charset="utf-8"><iframe title="团队画布" src="/frame?editor=1"></iframe>`)
			case r.URL.Path == "/frame":
				w.Header().Set("Content-Type", "text/html; charset=utf-8")
				_, _ = io.WriteString(w, `<!doctype html><meta charset="utf-8"><div id="root"></div><script type="module" src="/__transcription_bundle.js"></script>`)
			default:
				http.NotFound(w, r)
			}
		}))
		defer browserServer.Close()
		ctx, cancel := context.WithTimeout(context.Background(), 2*time.Minute)
		defer cancel()
		command := exec.CommandContext(ctx, "node", "test/fixtures/team-cloud-transcription-browser-driver.mjs", browserServer.URL, t.TempDir())
		command.Dir = webDir
		if output, err := command.CombinedOutput(); err != nil {
			t.Fatalf("cloud browser fixture: %v\n%s", err, output)
		}
	}
}
