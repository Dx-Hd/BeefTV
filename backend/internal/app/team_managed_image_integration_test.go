package app

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"image"
	"image/color"
	"image/png"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/team"
	"infinite-canvas/backend/internal/workspace"
)

func teamManagedImagePNG(t *testing.T, pixel color.NRGBA) []byte {
	t.Helper()
	img := image.NewNRGBA(image.Rect(0, 0, 2, 2))
	for y := 0; y < 2; y++ {
		for x := 0; x < 2; x++ {
			img.SetNRGBA(x, y, pixel)
		}
	}
	var encoded bytes.Buffer
	if err := png.Encode(&encoded, img); err != nil {
		t.Fatal(err)
	}
	return encoded.Bytes()
}

func TestTeamManagedImageEditAdmissionDeliveryAndRecovery(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	source := teamManagedImagePNG(t, color.NRGBA{R: 220, A: 255})
	mask := teamManagedImagePNG(t, color.NRGBA{G: 70, A: 100})
	resultImage := teamManagedImagePNG(t, color.NRGBA{B: 200, A: 120})
	imageCaps := json.RawMessage(`{"references":{"promptMaxChars":8000,"maxImages":2,"maxImageBytes":0,"maskSupported":true},"size":{"parameter":"size","values":["1024x1024"],"default":"1024x1024","allowCustom":true},"quality":{"supported":true,"values":["medium"],"default":"medium"},"transparentBackground":{"supported":true,"default":false},"responseFormat":{"supported":false},"outputFormat":{"supported":true},"maxOutputs":1}`)
	var mu sync.Mutex
	uploads := map[string]beeftv.UploadRequest{}
	objects := map[string][]byte{}
	var submitted beeftv.MediaRequest
	var posts, queries, tickets int
	var queryPaths []string
	var upstream *httptest.Server
	upstream = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		origin := upstream.URL
		switch {
		case r.URL.Path == "/api/oauth/device/code":
			_ = json.NewEncoder(w).Encode(map[string]any{"device_code": "fixture", "user_code": "ABCD-EFGH", "verification_uri": origin + "/desktop-auth", "expires_in": 60, "interval": 1})
		case r.URL.Path == "/api/oauth/device/token":
			_ = json.NewEncoder(w).Encode(map[string]any{"api_key": "synthetic-key", "base_url": origin + "/v1", "key_name": "fixture", "token_id": 101, "market": "enterprise", "group": "enterprise", "account": map[string]any{"id": 7, "username": "fixture"}})
		case r.URL.Path == "/api/oauth/device/complete":
			_ = json.NewEncoder(w).Encode(map[string]any{"success": true})
		case r.URL.Path == "/v1/beeftv/connection":
			_ = json.NewEncoder(w).Encode(map[string]any{"market": "enterprise", "token_id": 101, "account": map[string]any{"id": 7, "username": "fixture"}})
		case r.URL.Path == "/v1/models":
			w.Header().Set(beeftv.MediaProtocolHeader, beeftv.MediaProtocolVersion)
			_ = json.NewEncoder(w).Encode(map[string]any{"media_protocol": beeftv.MediaDiscovery{Version: beeftv.MediaProtocolVersion, SupportedMediaTypes: []string{"image"}, TaskSubmitURL: "/v1/media/tasks", TaskQueryURLTemplate: "/v1/media/tasks/{task_ref}", UploadsURL: "/v1/media/uploads"}, "data": []any{map[string]any{"id": "fixture-image", "supported_endpoint_types": []string{"image-generation"}, "image_capabilities": imageCaps, "image_capabilities_version": "fixture-v1"}}})
		case r.URL.Path == "/v1/media/uploads" && r.Method == http.MethodPost:
			var input beeftv.UploadRequest
			if err := json.NewDecoder(r.Body).Decode(&input); err != nil {
				t.Error(err)
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			mu.Lock()
			tickets++
			ticket := fmt.Sprintf("ticket-%d", tickets)
			uploads[ticket] = input
			mu.Unlock()
			_ = json.NewEncoder(w).Encode(beeftv.UploadSession{Ticket: ticket, UploadURL: origin + "/upload/" + ticket, UploadMethod: "PUT"})
		case strings.HasPrefix(r.URL.Path, "/upload/") && r.Method == http.MethodPut:
			data, err := io.ReadAll(r.Body)
			if err != nil {
				t.Error(err)
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			mu.Lock()
			objects[strings.TrimPrefix(r.URL.Path, "/upload/")] = data
			mu.Unlock()
			w.WriteHeader(http.StatusOK)
		case r.URL.Path == "/v1/media/uploads/complete" && r.Method == http.MethodPost:
			var body struct {
				Ticket string `json:"ticket"`
			}
			if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
				t.Error(err)
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			mu.Lock()
			input, exists := uploads[body.Ticket]
			data := objects[body.Ticket]
			mu.Unlock()
			digest := sha256.Sum256(data)
			if !exists || int64(len(data)) != input.Bytes || hex.EncodeToString(digest[:]) != input.SHA256 {
				t.Error("upload bytes do not match the ticket")
			}
			_ = json.NewEncoder(w).Encode(beeftv.UploadedMedia{URL: origin + "/reference/" + body.Ticket, Kind: input.Kind, Mime: input.Mime, Bytes: input.Bytes, SHA256: input.SHA256})
		case r.URL.Path == "/v1/media/tasks" && r.Method == http.MethodPost:
			var request beeftv.MediaRequest
			if err := json.NewDecoder(r.Body).Decode(&request); err != nil {
				t.Error(err)
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			if request.TaskRef == "" || request.TaskRef != r.Header.Get("Idempotency-Key") {
				t.Error("submission identity mismatch")
			}
			mu.Lock()
			posts++
			submitted = request
			mu.Unlock()
			_ = json.NewEncoder(w).Encode(map[string]any{"task_ref": request.TaskRef, "media_type": "image", "status": "completed", "outputs": []any{map[string]any{"kind": "image", "url": origin + "/result.png"}}, "billing_state": "settled", "usage_state": "completed"})
		case strings.HasPrefix(r.URL.Path, "/v1/media/tasks/") && r.Method == http.MethodGet:
			mu.Lock()
			queries++
			queryPaths = append(queryPaths, r.URL.Path)
			ref := submitted.TaskRef
			mu.Unlock()
			_ = json.NewEncoder(w).Encode(map[string]any{"task_ref": ref, "media_type": "image", "status": "completed", "outputs": []any{map[string]any{"kind": "image", "url": origin + "/result.png"}}, "billing_state": "settled", "usage_state": "completed"})
		case r.URL.Path == "/result.png" && r.Method == http.MethodGet:
			w.Header().Set("Content-Type", "image/png")
			_, _ = w.Write(resultImage)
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
		return []beeftv.CatalogModel{{ID: "fixture-image", SupportedEndpointTypes: []string{"image-generation"}, ImageCapabilities: imageCaps, ImageCapabilitiesVersion: "fixture-v1"}}, nil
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
	group, err := teams.Create("owner", "图片团队")
	if err != nil {
		t.Fatal(err)
	}
	owner := team.Principal{WorkspaceID: "owner"}
	if _, _, err := teams.GrantPoints(group.ID, owner, "fund", 100, ""); err != nil {
		t.Fatal(err)
	}
	_, invitation, err := teams.Invite(group.ID, owner, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := teams.Join(invitation, "image-editor", "编辑", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	workbench := team.NewCanvasWorkspace(db, svc.CanvasService(), svc.ResourceService(), svc)
	for _, item := range []struct {
		id   string
		data []byte
	}{{"source", source}, {"mask", mask}} {
		key := "users/" + group.ID + "/image/" + item.id + ".png"
		path := filepath.Join(dir, "resources", filepath.FromSlash(key))
		if err := os.MkdirAll(filepath.Dir(path), 0700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, item.data, 0600); err != nil {
			t.Fatal(err)
		}
		resource := model.Resource{ID: item.id, UserID: group.ID, Kind: "image", Provider: "local", ObjectKey: key, MimeType: "image/png", Status: model.ResourceStatusReady, Size: int64(len(item.data)), Width: 2, Height: 2}
		if err := db.Create(&resource).Error; err != nil {
			t.Fatal(err)
		}
		asset, _ := json.Marshal(map[string]any{"id": "asset-" + item.id, "kind": "image", "title": item.id, "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + item.id, "mimeType": "image/png", "bytes": len(item.data), "width": 2, "height": 2}})
		if _, err := workbench.CreateAsset(token, asset); err != nil {
			t.Fatal(err)
		}
	}
	canvas := json.RawMessage(`{"id":"image-canvas","revision":0,"title":"图片","nodes":[{"id":"source-node","type":"image","metadata":{"status":"success","assetId":"asset-source","storageKey":"resource:source"}},{"id":"mask-node","type":"image","metadata":{"status":"success","assetId":"asset-mask","storageKey":"resource:mask"}},{"id":"target","type":"image","metadata":{"model":"beeftv::fixture-image","prompt":"fixture scene","size":"1024x1024","quality":"medium","count":"1","imageMaskNodeId":"mask-node","transparentBackground":"true"}}],"connections":[{"id":"source-edge","fromNodeId":"source-node","toNodeId":"target"}]}`)
	if _, err := workbench.CreateCanvas(token, canvas); err != nil {
		t.Fatal(err)
	}
	pricing := points.New(db)
	rate := points.ImageRate{ModelKey: "beeftv::fixture-image", Size: "1024x1024", Quality: "medium", PointsPerImage: 8, APICostMicros: 400000, AllowReferenceImage: true}
	if _, err := pricing.SaveImageRates(0, []points.ImageRate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	service := team.NewGeneration(db, svc, svc.TaskService())
	if _, err := service.Quote(token, "image-canvas", "target"); !errors.Is(err, team.ErrGenerationPricing) {
		t.Fatalf("unpriced mask and transparency accepted: %v", err)
	}
	rate.AdvancedRates = []points.ImageAdvancedRate{{ReferenceImages: 1, HasMask: true, TransparentBackground: true, PointsPerImage: 20, APICostMicros: 1100000}}
	if _, err := pricing.SaveImageRates(1, []points.ImageRate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	quote, err := service.Quote(token, "image-canvas", "target")
	if err != nil || quote.Pricing.Points != 20 || quote.Pricing.ReferenceImages != 1 || !quote.Pricing.HasMask || !quote.Pricing.TransparentBackground || quote.MaskNodeID != "mask-node" {
		t.Fatalf("image quote: %+v %v", quote, err)
	}
	before, err := teams.PointAccount(group.ID, owner)
	if err != nil || before.Account.Balance != 100 {
		t.Fatalf("quote changed balance: %v", err)
	}
	request := team.GenerationRequest{OperationID: "image-operation", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision}
	charge, replayed, err := service.Submit(token, request)
	refs := model.TeamMediaReferences{Images: []model.TeamMediaReference{{StorageKey: "resource:source"}}, Mask: &model.TeamMediaReference{StorageKey: "resource:mask"}}
	if err != nil || replayed || charge.Points != 20 || !charge.HasMask || !charge.TransparentBackground || charge.MediaReferenceSnapshot != refs.Snapshot() || charge.ImageReferenceSnapshot != model.TeamImageReferenceSnapshot([]string{"resource:source"}) {
		t.Fatalf("image admission failed: replayed=%t err=%v", replayed, err)
	}
	reserved, err := teams.PointAccount(group.ID, owner)
	if err != nil || reserved.Account.Balance != 80 {
		t.Fatalf("reservation balance: %v", err)
	}
	if old, replayed, err := service.Submit(token, request); err != nil || !replayed || old.ID != charge.ID || old.TaskID != charge.TaskID {
		t.Fatalf("image replay failed: replayed=%t err=%v", replayed, err)
	}
	again, err := teams.PointAccount(group.ID, owner)
	if err != nil || again.Account.Balance != 80 {
		t.Fatalf("replay changed balance: %v", err)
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
	attempt := &model.RouteAttempt{ID: "image-attempt", TaskID: task.ID, ChannelID: beeftv.ChannelID, Status: "dispatching", DispatchState: "not_sent", StartedAt: time.Now()}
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
	for name, mutate := range map[string]func(*generation.Input){
		"prompt":     func(value *generation.Input) { value.Prompt = "unconfirmed prompt" },
		"background": func(value *generation.Input) { value.Config.TransparentBackground = "false" },
		"mask identity": func(value *generation.Input) {
			value.Mask = &generation.Media{StorageKey: "resource:source", MimeType: "image/png"}
		},
		"source identity": func(value *generation.Input) {
			value.ReferenceImages = []generation.Media{{StorageKey: "resource:mask", MimeType: "image/png"}}
		},
	} {
		changed := input
		mutate(&changed)
		if _, err := generation.Execute(ctx, changed); err == nil {
			t.Fatalf("changed %s reached managed submission", name)
		}
		mu.Lock()
		if tickets != 0 || posts != 0 {
			t.Errorf("changed %s reached upload or generation", name)
		}
		mu.Unlock()
	}
	result, err := generation.Execute(ctx, input)
	if err != nil || result["mode"] != "image" {
		t.Fatalf("managed image request failed: %v", err)
	}
	mu.Lock()
	actual, postCount, uploadCount := submitted, posts, tickets
	firstUpload, secondUpload := uploads["ticket-1"], uploads["ticket-2"]
	firstBytes, secondBytes := append([]byte(nil), objects["ticket-1"]...), append([]byte(nil), objects["ticket-2"]...)
	mu.Unlock()
	if postCount != 1 || uploadCount != 2 || actual.Model != "fixture-image" || actual.MediaType != "image" || actual.Operation != "edit" || actual.Input.Prompt != "fixture scene" || len(actual.Input.References) != 2 {
		t.Fatalf("wrong managed image request: posts=%d uploads=%d", postCount, uploadCount)
	}
	if actual.Options["size"] != "1024x1024" || actual.Options["quality"] != "medium" || actual.Options["n"] != float64(1) || actual.Options["background"] != "transparent" || actual.Options["output_format"] != "png" || len(actual.Options) != 5 {
		t.Fatalf("wrong image request options: %v", actual.Options)
	}
	for index, expected := range []struct {
		role, ticket string
		upload       beeftv.UploadRequest
		data, want   []byte
	}{{"reference", "ticket-1", firstUpload, firstBytes, source}, {"mask", "ticket-2", secondUpload, secondBytes, mask}} {
		ref := actual.Input.References[index]
		digest := sha256.Sum256(expected.want)
		if ref.Kind != "image" || ref.Role != expected.role || ref.URL != upstream.URL+"/reference/"+expected.ticket || expected.upload.Kind != "image" || expected.upload.Mime != "image/png" || expected.upload.SHA256 != hex.EncodeToString(digest[:]) || !bytes.Equal(expected.data, expected.want) {
			t.Fatalf("reference %d did not preserve resource identity", index)
		}
	}
	recoveryInput := input
	recoveryInput.ReferenceImages = nil
	recoveryInput.Mask = nil
	if _, err := generation.Execute(ctx, recoveryInput); err != nil {
		t.Fatalf("original image recovery failed: %v", err)
	}
	mu.Lock()
	recoveredPosts, recoveredUploads, recoveredQueries := posts, tickets, queries
	recoveredPaths := append([]string(nil), queryPaths...)
	mu.Unlock()
	if recoveredPosts != 1 || recoveredUploads != 2 || recoveredQueries == 0 {
		t.Fatalf("recovery repeated upload or generation: posts=%d uploads=%d queries=%d", recoveredPosts, recoveredUploads, recoveredQueries)
	}
	for _, path := range recoveredPaths {
		if path != "/v1/media/tasks/"+actual.TaskRef {
			t.Fatalf("recovery queried a different task: %s", path)
		}
	}
	stored, err := svc.persistTaskGeneratedMediaResult(task, result)
	if err != nil {
		t.Fatal(err)
	}
	storedJSON, err := json.Marshal(stored)
	if err != nil {
		t.Fatal(err)
	}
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
		t.Fatalf("image settlement failed: %+v %v", status, err)
	}
	balance, err := teams.PointAccount(group.ID, owner)
	if err != nil || balance.Account.Balance != 80 {
		t.Fatalf("settled balance failed: %v", err)
	}
	view, err := svc.Task(group.ID, task.ID)
	if err != nil || len(view.Outputs) != 1 || view.Outputs[0].ResourceID == "" {
		t.Fatalf("delivered output missing: %v", err)
	}
	output, err := svc.Resource(group.ID, view.Outputs[0].ResourceID)
	if err != nil || output.UserID != group.ID || output.Kind != "image" || output.MimeType != "image/png" {
		t.Fatalf("delivered resource mismatch: %v", err)
	}
	data, err := os.ReadFile(filepath.Join(dir, "resources", filepath.FromSlash(output.ObjectKey)))
	if err != nil || !bytes.Equal(data, resultImage) {
		t.Fatalf("delivered image content mismatch: %v", err)
	}
}
