package app

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"image/color"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"reflect"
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

	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

func TestTeamCharacterVideoQuoteSubmitAndWorker(t *testing.T) {
	testTeamCharacterQuoteSubmitAndWorker(t, "video", false, "")
}

func TestTeamCharacterImageQuoteSubmitAndWorker(t *testing.T) {
	testTeamCharacterQuoteSubmitAndWorker(t, "image", false, "")
}

func TestTeamCharacterVideoWorkerOriginalRecovery(t *testing.T) {
	testTeamCharacterQuoteSubmitAndWorker(t, "video", true, "")
}

func TestTeamCharacterImageWorkerOriginalRecovery(t *testing.T) {
	testTeamCharacterQuoteSubmitAndWorker(t, "image", true, "")
}

func TestTeamCharacterOrderedVideoQuoteSubmitAndWorker(t *testing.T) {
	testTeamCharacterQuoteSubmitAndWorker(t, "video", false, "partial")
}

func TestTeamCharacterOrderedVideoWorkerOriginalRecovery(t *testing.T) {
	testTeamCharacterQuoteSubmitAndWorker(t, "video", true, "partial")
}

func TestTeamCharacterExplicitVideoQuoteSubmitAndWorker(t *testing.T) {
	testTeamCharacterQuoteSubmitAndWorker(t, "video", false, "operation")
}

func TestTeamCharacterFullyOrderedVideoQuoteSubmitAndWorker(t *testing.T) {
	testTeamCharacterQuoteSubmitAndWorker(t, "video", false, "full")
}

func TestTeamCharacterKeyframeVideoQuoteSubmitAndWorker(t *testing.T) {
	testTeamCharacterQuoteSubmitAndWorker(t, "video", false, "frames")
}

func TestTeamCharacterKeyframeVideoWorkerOriginalRecovery(t *testing.T) {
	testTeamCharacterQuoteSubmitAndWorker(t, "video", true, "frames")
}

func testTeamCharacterQuoteSubmitAndWorker(t *testing.T, kind string, lostResponse bool, orderMode string) {
	t.Helper()
	ordered := orderMode != ""
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	video, err := os.ReadFile("testdata/reference-fragmented-30fps.mp4")
	if err != nil {
		t.Fatal(err)
	}
	audio, err := os.ReadFile("testdata/managed-audio-fixture.mp3")
	if err != nil {
		t.Fatal(err)
	}
	image := teamManagedImagePNG(t, syntheticColor(20))
	portrait := teamManagedImagePNG(t, syntheticColor(80))
	side := teamManagedImagePNG(t, syntheticColor(140))
	frameRoles := ""
	if orderMode == "frames" {
		frameRoles = `"operationFrameRoles":{"reference_to_video":["first,last"]},`
	}
	maxImages := "3"
	if orderMode == "frames" {
		maxImages = "5"
	}
	videoCaps := json.RawMessage(`{` + frameRoles + `"references":{"promptMaxChars":8000,"minImages":0,"maxImages":` + maxImages + `,"maxVideos":1,"maxAudios":1,"maxImageBytes":0,"maxVideoBytes":0,"maxAudioBytes":0,"maxVideoDurationSeconds":30,"maxAudioDurationSeconds":30},"duration":{"selection":"range","min":1,"max":15,"step":1,"default":5},"ratios":["16:9"],"defaultRatio":"16:9","resolutions":["720p"],"defaultResolution":"720p","generateAudio":{"supported":true,"default":false},"watermark":{"supported":false,"default":false},"operations":["text_to_video","reference_to_video"],"defaultOperation":"text_to_video"}`)
	imageCaps := json.RawMessage(`{"references":{"promptMaxChars":8000,"maxImages":3,"maxImageBytes":0,"maskSupported":true},"size":{"parameter":"size","values":["1024x1024"],"default":"1024x1024","allowCustom":true},"quality":{"supported":true,"values":["medium"],"default":"medium"},"transparentBackground":{"supported":true,"default":false},"responseFormat":{"supported":false},"outputFormat":{"supported":true},"maxOutputs":1}`)
	var mu sync.Mutex
	uploads := map[string]beeftv.UploadRequest{}
	objects := map[string][]byte{}
	var submitted beeftv.MediaRequest
	var posts int
	var postBodies [][]byte
	var postKeys []string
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
		case r.URL.Path == "/api/enterprise/catalog":
			http.NotFound(w, r)
		case r.URL.Path == "/v1/models":
			w.Header().Set(beeftv.MediaProtocolHeader, beeftv.MediaProtocolVersion)
			_ = json.NewEncoder(w).Encode(map[string]any{"media_protocol": beeftv.MediaDiscovery{Version: beeftv.MediaProtocolVersion, SupportedMediaTypes: []string{"video", "image"}, TaskSubmitURL: "/v1/media/tasks", TaskQueryURLTemplate: "/v1/media/tasks/{task_ref}", UploadsURL: "/v1/media/uploads"}, "data": []any{map[string]any{"id": "fixture-video", "video_capabilities": videoCaps, "video_capabilities_version": "fixture-v1"}, map[string]any{"id": "fixture-image", "supported_endpoint_types": []string{"image-generation"}, "image_capabilities": imageCaps, "image_capabilities_version": "fixture-v1"}}})
		case r.Method == http.MethodPost && r.URL.Path == "/v1/media/uploads":
			var input beeftv.UploadRequest
			if err := json.NewDecoder(r.Body).Decode(&input); err != nil {
				t.Error(err)
			}
			mu.Lock()
			ticket := fmt.Sprintf("ticket-%d", len(uploads)+1)
			uploads[ticket] = input
			mu.Unlock()
			_ = json.NewEncoder(w).Encode(beeftv.UploadSession{Ticket: ticket, UploadURL: origin + "/upload/" + ticket, UploadMethod: "PUT"})
		case r.Method == http.MethodPut && strings.HasPrefix(r.URL.Path, "/upload/"):
			data, _ := io.ReadAll(r.Body)
			mu.Lock()
			objects[strings.TrimPrefix(r.URL.Path, "/upload/")] = data
			mu.Unlock()
		case r.Method == http.MethodPost && r.URL.Path == "/v1/media/uploads/complete":
			var body struct {
				Ticket string `json:"ticket"`
			}
			if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
				t.Error(err)
			}
			mu.Lock()
			input, data := uploads[body.Ticket], objects[body.Ticket]
			mu.Unlock()
			digest := sha256.Sum256(data)
			if int64(len(data)) != input.Bytes || hex.EncodeToString(digest[:]) != input.SHA256 {
				t.Error("synthetic upload differs from its ticket")
			}
			_ = json.NewEncoder(w).Encode(beeftv.UploadedMedia{URL: origin + "/reference/" + body.Ticket, Kind: input.Kind, Mime: input.Mime, Bytes: input.Bytes, SHA256: input.SHA256})
		case r.Method == http.MethodPost && r.URL.Path == "/v1/media/tasks":
			body, err := io.ReadAll(r.Body)
			if err != nil {
				t.Error(err)
			}
			mu.Lock()
			posts++
			postBodies = append(postBodies, body)
			postKeys = append(postKeys, r.Header.Get("Idempotency-Key"))
			if err := json.Unmarshal(body, &submitted); err != nil {
				t.Error(err)
			}
			ref := submitted.TaskRef
			isLost := lostResponse && posts == 1
			mu.Unlock()
			if isLost {
				conn, _, err := w.(http.Hijacker).Hijack()
				if err != nil {
					t.Error(err)
					return
				}
				_ = conn.Close()
				return
			}
			resultPath := "/result.mp4"
			if kind == "image" {
				resultPath = "/result.png"
			}
			_ = json.NewEncoder(w).Encode(map[string]any{"task_ref": ref, "media_type": kind, "status": "completed", "outputs": []any{map[string]any{"kind": kind, "url": origin + resultPath}}, "billing_state": "settled", "usage_state": "completed"})
		case r.Method == http.MethodGet && strings.HasPrefix(r.URL.Path, "/v1/media/tasks/"):
			mu.Lock()
			ref := submitted.TaskRef
			isMissing := lostResponse && posts == 1
			mu.Unlock()
			if isMissing {
				w.WriteHeader(http.StatusNotFound)
				_, _ = w.Write([]byte(`{"error":{"code":"media_task_not_found","category":"unknown","message":"not established"}}`))
				return
			}
			resultPath := "/result.mp4"
			if kind == "image" {
				resultPath = "/result.png"
			}
			_ = json.NewEncoder(w).Encode(map[string]any{"task_ref": ref, "media_type": kind, "status": "completed", "outputs": []any{map[string]any{"kind": kind, "url": origin + resultPath}}, "billing_state": "settled", "usage_state": "completed"})
		case r.Method == http.MethodGet && r.URL.Path == "/result.mp4":
			w.Header().Set("Content-Type", "video/mp4")
			_, _ = w.Write(video)
		case r.Method == http.MethodGet && r.URL.Path == "/result.png":
			w.Header().Set("Content-Type", "image/png")
			_, _ = w.Write(image)
		default:
			t.Errorf("unexpected synthetic request %s %s", r.Method, r.URL.Path)
			http.NotFound(w, r)
		}
	}))
	defer upstream.Close()
	t.Setenv(beeftv.TestOriginEnv, upstream.URL)
	dir := t.TempDir()
	store, err := workspace.NewProviderConfig(dir)
	if err != nil {
		t.Fatal(err)
	}
	connection, err := beeftv.New(beeftv.Options{DataDir: dir, Origin: upstream.URL, Provider: store, HTTPClient: upstream.Client(), OpenURL: func(string) error { return nil }, Sleep: func(time.Duration) {}, FetchCatalog: func(string, string) ([]beeftv.CatalogModel, error) {
		return []beeftv.CatalogModel{{ID: "fixture-video", VideoCapabilities: videoCaps, VideoCapabilitiesVersion: "fixture-v1"}, {ID: "fixture-image", SupportedEndpointTypes: []string{"image-generation"}, ImageCapabilities: imageCaps, ImageCapabilitiesVersion: "fixture-v1"}}, nil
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
		t.Fatal("synthetic connection did not complete")
	}
	svc, db := newManagedImageDirectService(t, filepath.Join(dir, "team.db"), dir)
	db.Logger = logger.Default.LogMode(logger.Silent)
	defer closeDB(t, db)
	t.Cleanup(func() { _ = svc.Close() })
	svc.SetBeefTV(connection)
	if err := db.Create(&model.Workspace{ID: "owner", Name: "owner"}).Error; err != nil {
		t.Fatal(err)
	}
	teams := team.New(db)
	group, err := teams.Create("owner", "合成团队")
	if err != nil {
		t.Fatal(err)
	}
	owner := team.Principal{WorkspaceID: "owner"}
	if _, _, err := teams.GrantPoints(group.ID, owner, "fund", 500, ""); err != nil {
		t.Fatal(err)
	}
	_, invitation, err := teams.Invite(group.ID, owner, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := teams.Join(invitation, "character-video-editor", "编辑", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	storeResource := func(name, kind, suffix string, data []byte) *model.Resource {
		t.Helper()
		resource, err := svc.ResourceService().UploadLocalFile(group.ID, name+suffix, int64(len(data)), kind, 2, 2, 1000, bytes.NewReader(data))
		if err != nil {
			t.Fatal(err)
		}
		return resource
	}
	plain := storeResource("plain", "image", ".png", image)
	character := storeResource("portrait", "image", ".png", portrait)
	characterSide := storeResource("side", "image", ".png", side)
	clip := storeResource("clip", "video", ".mp4", video)
	voice := storeResource("voice", "audio", ".mp3", audio)
	for _, row := range []any{
		&model.Asset{ID: "character", UserID: group.ID, Title: "合成角色", Kind: "entity", Category: model.AssetCategoryCharacter, PrimaryVersionID: "v1"},
		&model.AssetVersion{ID: "v1", AssetID: "character", Version: 1, DefinitionJSON: `{"role":"场景人物"}`},
		&model.AssetRepresentation{ID: "portrait", TaskID: "portrait-task", AssetVersionID: "v1", ResourceID: character.ID, Role: "primary", MediaType: "image"},
		&model.AssetRepresentation{ID: "side", TaskID: "side-task", AssetVersionID: "v1", ResourceID: characterSide.ID, Role: "side", MediaType: "image"},
		&model.VoiceProfile{ID: "voice", UserID: group.ID, Status: "active", SampleResourceID: voice.ID},
		&model.CharacterVoiceBinding{ID: "binding", AssetVersionID: "v1", VoiceProfileID: "voice"},
	} {
		if err := db.Create(row).Error; err != nil {
			t.Fatal(err)
		}
	}
	workbench := team.NewCanvasWorkspace(db, svc.CanvasService(), svc.ResourceService(), svc)
	for name, resource := range map[string]*model.Resource{"plain": plain, "clip": clip, "voice": voice} {
		asset, err := json.Marshal(map[string]any{"id": "asset-" + name, "kind": resource.Kind, "title": name, "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + resource.ID, "mimeType": resource.MimeType, "bytes": resource.Size, "width": resource.Width, "height": resource.Height, "durationMs": resource.DurationMs}})
		if err != nil {
			t.Fatal(err)
		}
		if _, err := workbench.CreateAsset(token, asset); err != nil {
			t.Fatal(err)
		}
	}
	targetMetadata := map[string]any{"model": "beeftv::fixture-video", "prompt": "@[node:role] 看 @图片1 和 @视频1，听 @音频1", "size": "16:9", "seconds": "5", "vquality": "720p", "generateAudio": "false", "count": "1"}
	if ordered {
		targetMetadata["videoEditOperation"] = "reference_to_video"
		switch orderMode {
		case "partial":
			targetMetadata["videoReferenceOrder"] = []string{"clip", "role"}
		case "full":
			targetMetadata["videoReferenceOrder"] = []string{"voice", "plain", "clip", "role"}
		case "frames":
			targetMetadata["videoStartFrameNodeId"] = "plain"
			targetMetadata["videoEndFrameNodeId"] = "plain"
		}
	}
	connections := []any{
		map[string]any{"fromNodeId": "role", "toNodeId": "target"}, map[string]any{"fromNodeId": "plain", "toNodeId": "target"},
		map[string]any{"fromNodeId": "clip", "toNodeId": "target"}, map[string]any{"fromNodeId": "voice", "toNodeId": "target"},
	}
	if kind == "image" {
		targetMetadata = map[string]any{"model": "beeftv::fixture-image", "prompt": "@[node:role] 看 @图片1", "size": "1024x1024", "quality": "medium", "count": "1"}
		connections = connections[:2]
	}
	document := map[string]any{"id": "canvas", "revision": 0, "title": "视频", "nodes": []any{
		map[string]any{"id": "role", "type": "text", "metadata": map[string]any{"workflowKind": "character", "characterAssetId": "character"}},
		map[string]any{"id": "plain", "type": "image", "metadata": map[string]any{"assetId": "asset-plain", "storageKey": "resource:" + plain.ID}},
		map[string]any{"id": "clip", "type": "video", "metadata": map[string]any{"assetId": "asset-clip", "storageKey": "resource:" + clip.ID}},
		map[string]any{"id": "voice", "type": "audio", "metadata": map[string]any{"assetId": "asset-voice", "storageKey": "resource:" + voice.ID}},
		map[string]any{"id": "target", "type": kind, "metadata": targetMetadata},
	}, "connections": connections}
	raw, err := json.Marshal(document)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := workbench.CreateCanvas(token, raw); err != nil {
		t.Fatal(err)
	}
	rate := points.Rate{ModelKey: "beeftv::fixture-video", Resolution: "720p", PointsPerSecond: 27, ReferenceRates: []points.VideoReferenceRate{{ReferenceImages: 3, ReferenceVideos: 1, ReferenceAudios: 1, PointsPerSecond: 27}}}
	if _, err := points.New(db).Save(0, []points.Rate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(db).SaveImageRates(0, []points.ImageRate{{ModelKey: "beeftv::fixture-image", Size: "1024x1024", Quality: "medium", PointsPerImage: 8, AllowReferenceImage: true, ReferenceRates: []points.ImageReferenceRate{{ReferenceImages: 3, PointsPerImage: 8}}}}, "owner"); err != nil {
		t.Fatal(err)
	}
	service := team.NewGeneration(db, svc, svc.TaskService())
	svc.SetTeamMediaSkillSendPort(service)
	if ordered {
		if _, err := service.Quote(token, "canvas", "target"); !errors.Is(err, team.ErrGenerationPricing) {
			t.Fatalf("ordered operation accepted a generic reference price: %v", err)
		}
		rate.ReferenceRates = append(rate.ReferenceRates, points.VideoReferenceRate{Operation: "reference_to_video", ReferenceImages: 3, ReferenceVideos: 1, ReferenceAudios: 1, PointsPerSecond: 41})
		if orderMode == "frames" {
			rate.ReferenceRates = append(rate.ReferenceRates, points.VideoReferenceRate{Operation: "reference_to_video", FrameRoles: "first,last", ReferenceImages: 4, ReferenceVideos: 1, ReferenceAudios: 1, PointsPerSecond: 47}, points.VideoReferenceRate{Operation: "reference_to_video", FrameRoles: "first,last", ReferenceImages: 5, ReferenceVideos: 1, ReferenceAudios: 1, PointsPerSecond: 53})
		}
		if _, err := points.New(db).Save(1, []points.Rate{rate}, "owner"); err != nil {
			t.Fatal(err)
		}
	}
	quote, err := service.Quote(token, "canvas", "target")
	if orderMode == "frames" {
		var roles []string
		for _, ref := range quote.VideoFramePlan.References {
			roles = append(roles, ref.NodeID+":"+ref.Role)
		}
		if err != nil || quote.Pricing.Points != 235 || quote.Pricing.ReferenceImages != 4 || !reflect.DeepEqual(quote.ReferenceNodeIDs, []string{"plain", "role", "clip", "voice"}) || quote.VideoFramePlan.FrameRoles != "first,last" || len(roles) != 6 || roles[0] != "plain:first_frame" || roles[1] != "plain:last_frame" || roles[2] != "role:reference" {
			t.Fatalf("keyframe quote mismatch: err=%v points=%d imgs=%d nodes=%v roles=%v", err, quote.Pricing.Points, quote.Pricing.ReferenceImages, quote.ReferenceNodeIDs, roles)
		}
	}
	wantPoints, wantVideos, wantAudios, wantPrefix := int64(135), 1, 1, "@图片2 看 @图片1 和 @视频1，听 @音频1"
	if kind == "image" {
		wantPoints, wantVideos, wantAudios, wantPrefix = 8, 0, 0, "@图片2 看 @图片1"
	}
	if orderMode == "partial" {
		wantPoints, wantPrefix = 205, "@图片1 看 @图片2 和 @视频1，听 @音频1"
	} else if ordered {
		wantPoints = 205
	}
	wantImages := 3
	if orderMode == "frames" {
		wantPoints, wantImages, wantPrefix = 235, 4, "@图片3 看 @图片1 和 @视频1，听 @音频1"
	}
	if err != nil || quote.Pricing.Points != wantPoints || quote.Pricing.ReferenceImages != wantImages || quote.Pricing.ReferenceVideos != wantVideos || quote.Pricing.ReferenceAudios != wantAudios || (quote.VideoFramePlan != nil) != ordered || !strings.HasPrefix(quote.EffectivePrompt, wantPrefix) {
		t.Fatalf("character quote mismatch: %+v %v", quote, err)
	}
	if ordered && orderMode != "frames" {
		wantNodes := []string{"plain", "role", "clip", "voice"}
		if orderMode == "partial" {
			wantNodes = []string{"clip", "role", "plain", "voice"}
		}
		if orderMode == "full" {
			wantNodes = []string{"voice", "plain", "clip", "role"}
		}
		if !reflect.DeepEqual(quote.ReferenceNodeIDs, wantNodes) || quote.VideoFramePlan.Operation != "reference_to_video" || quote.VideoFramePlan.FrameRoles != "" || len(quote.VideoFramePlan.References) != 5 {
			t.Fatalf("ordered quote projection is incorrect: nodes=%v plan=%+v", quote.ReferenceNodeIDs, quote.VideoFramePlan)
		}
		projected := make([]string, 0, len(wantNodes))
		for _, ref := range quote.VideoFramePlan.References {
			if ref.Role != "reference" {
				t.Fatalf("unexpected frame role: %s", ref.Role)
			}
			for _, id := range wantNodes {
				if ref.NodeID == id {
					projected = append(projected, id)
				}
			}
		}
		if !reflect.DeepEqual(projected, wantNodes) {
			t.Fatalf("ordered plan projection=%v", projected)
		}
	}
	if orderMode == "partial" {
		for _, invalid := range []struct {
			key   string
			value any
		}{
			{"videoStartFrameNodeId", "role"},
			{"videoEndFrameNodeId", "plain"},
			{"videoMiddleFrameNodeId", "plain"},
			{"videoMiddleFrameTime", 2.0},
			{"videoReferenceOrder", []any{"role", "role"}},
			{"videoReferenceOrder", []any{"unknown"}},
			{"videoReferenceOrder", []any{"role", 1}},
			{"videoEditOperation", "image_to_video"},
		} {
			original, exists := targetMetadata[invalid.key]
			targetMetadata[invalid.key] = invalid.value
			changed, err := json.Marshal(document)
			if err != nil {
				t.Fatal(err)
			}
			if err := db.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ?", "canvas", group.ID).Update("payload_json", string(changed)).Error; err != nil {
				t.Fatal(err)
			}
			if _, err := service.Quote(token, "canvas", "target"); !errors.Is(err, team.ErrGenerationMode) {
				t.Fatalf("unsupported %s was not rejected: %v", invalid.key, err)
			}
			if exists {
				targetMetadata[invalid.key] = original
			} else {
				delete(targetMetadata, invalid.key)
			}
		}
		if err := db.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ?", "canvas", group.ID).Update("payload_json", string(raw)).Error; err != nil {
			t.Fatal(err)
		}
	}
	request := team.GenerationRequest{OperationID: "character-video-operation", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision, PromptFingerprint: quote.PromptFingerprint}
	if orderMode == "partial" {
		// Keep the revision constant to verify the proof itself binds the order.
		for _, order := range [][]string{{"role", "clip"}, {"clip", "role", "plain"}} {
			targetMetadata["videoReferenceOrder"] = order
			changed, err := json.Marshal(document)
			if err != nil {
				t.Fatal(err)
			}
			if err := db.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ?", "canvas", group.ID).Update("payload_json", string(changed)).Error; err != nil {
				t.Fatal(err)
			}
			if _, _, err := service.Submit(token, request); !errors.Is(err, team.ErrGenerationChanged) {
				t.Fatalf("changed order retained an earlier quote: %v", err)
			}
		}
		targetMetadata["videoReferenceOrder"] = []string{"clip", "role"}
		if err := db.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ?", "canvas", group.ID).Update("payload_json", string(raw)).Error; err != nil {
			t.Fatal(err)
		}
		changed := append([]byte(nil), portrait...)
		changed[len(changed)-1] ^= 1
		if _, err := svc.ResourceService().WriteObject(character, "", bytes.NewReader(changed)); err != nil {
			t.Fatal(err)
		}
		if _, _, err := service.Submit(token, request); !errors.Is(err, team.ErrGenerationChanged) {
			t.Fatalf("changed character bytes retained an earlier quote: %v", err)
		}
		if _, err := svc.ResourceService().WriteObject(character, "", bytes.NewReader(portrait)); err != nil {
			t.Fatal(err)
		}
	}
	charge, replayed, err := service.Submit(token, request)
	if err != nil || replayed || charge.Points != wantPoints || len(charge.MediaCharacterProofHash) != 64 || charge.MediaReferenceSnapshot == "" {
		t.Fatalf("character submission failed: replayed=%t err=%v", replayed, err)
	}
	if ordered {
		snapshot, err := quote.VideoFramePlan.Snapshot()
		if err != nil || snapshot != quote.Pricing.MediaReferenceSnapshot || snapshot != charge.MediaReferenceSnapshot {
			t.Fatalf("ordered price or charge lost its plan snapshot: %v", err)
		}
	}
	var task model.Task
	if err := db.First(&task, "id = ?", charge.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	var input generation.Input
	if err := json.Unmarshal([]byte(task.InputJSON), &input); err != nil || input.TeamCharacterContext == nil || input.TeamCharacterContext.ProofHash != charge.MediaCharacterProofHash || len(input.ReferenceImages) != 3 || len(input.ReferenceVideos) != wantVideos || len(input.ReferenceAudios) != wantAudios {
		t.Fatalf("task lost the frozen plan: %v", err)
	}
	plainInput, err := svc.decryptTaskInputJSON(task.InputJSON)
	if err != nil || plainInput == task.InputJSON {
		t.Fatal("worker test did not exercise encrypted persisted input")
	}
	if orderMode == "partial" {
		var savedCanvas model.CanvasProject
		if err := db.Where("id = ? AND user_id = ?", "canvas", group.ID).First(&savedCanvas).Error; err != nil {
			t.Fatal(err)
		}
		var current map[string]any
		if err := json.Unmarshal([]byte(savedCanvas.PayloadJSON), &current); err != nil {
			t.Fatal(err)
		}
		for _, rawNode := range current["nodes"].([]any) {
			node := rawNode.(map[string]any)
			if node["id"] == "target" {
				node["metadata"].(map[string]any)["videoReferenceOrder"] = []string{"clip", "role", "plain"}
			}
		}
		changed, err := json.Marshal(current)
		if err != nil {
			t.Fatal(err)
		}
		if err := db.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ?", "canvas", group.ID).Update("payload_json", string(changed)).Error; err != nil {
			t.Fatal(err)
		}
		err = db.Transaction(func(tx *gorm.DB) error {
			return service.ValidateTeamMediaCharacterSendTx(context.Background(), tx, charge, task, input.TeamCharacterContext)
		})
		if !errors.Is(err, team.ErrGenerationChanged) {
			t.Fatalf("equivalent emitted order hid changed controls: %v", err)
		}
		if err := db.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ?", "canvas", group.ID).Update("payload_json", savedCanvas.PayloadJSON).Error; err != nil {
			t.Fatal(err)
		}
	}
	if err := db.Transaction(func(tx *gorm.DB) error {
		return service.ValidateTeamMediaCharacterSendTx(context.Background(), tx, charge, task, input.TeamCharacterContext)
	}); err != nil {
		version := "missing"
		if input.Config.VideoCapabilitiesVersion != nil {
			version = *input.Config.VideoCapabilitiesVersion
		}
		capacity := -1
		if input.TeamCharacterContext.ImageCapacity != nil {
			capacity = *input.TeamCharacterContext.ImageCapacity
		}
		t.Fatalf("freshly admitted task failed its character fence: version=%s capacity=%d voice=%t err=%v", version, capacity, input.TeamCharacterContext.IncludeVoice, err)
	}
	ctx := generation.WithEndpoints(context.Background(), generation.Endpoints{BeefTVVideoBaseURL: upstream.URL})
	workerTimeout := 25 * time.Second
	if lostResponse {
		workerTimeout = 8 * time.Second
	}
	ctx, cancel := context.WithTimeout(ctx, workerTimeout)
	defer cancel()
	outcome := svc.taskWorker().runtime.ProcessOne(ctx)
	if err := db.First(&task, "id = ?", charge.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	if lostResponse {
		status, err := service.StatusByTask(token, task.ID)
		if kind == "image" && err == nil && status.Task == model.TaskStatusRunning {
			// Advance the scheduled poll without changing task or attempt state.
			if err := db.Model(&model.Task{}).Where("id = ?", task.ID).Update("next_poll_at", time.Now().Add(-time.Second)).Error; err != nil {
				t.Fatal(err)
			}
			pollCtx := generation.WithEndpoints(context.Background(), generation.Endpoints{BeefTVVideoBaseURL: upstream.URL})
			pollCtx, stopPoll := context.WithTimeout(pollCtx, 10*time.Second)
			outcome = svc.taskWorker().runtime.ProcessOne(pollCtx)
			stopPoll()
			status, err = service.StatusByTask(token, task.ID)
		}
		if err != nil || status.Outcome == nil || status.Task != model.TaskStatusFailed || status.Outcome.Phase != "retrievable" || status.Outcome.Regenerate != "blocked" || (status.Outcome.Reason != "provider_result_pending" && (kind != "image" || status.Outcome.Reason != "image_recovery_pending")) {
			t.Fatalf("lost submission was not offered for original recovery: status=%s outcome=%+v workerErr=%v err=%v", status.Task, status.Outcome, outcome.Err, err)
		}
		recoveryCtx := generation.WithEndpoints(context.Background(), generation.Endpoints{BeefTVVideoBaseURL: upstream.URL})
		recoveryCtx, stopRecovery := context.WithTimeout(recoveryCtx, 20*time.Second)
		defer stopRecovery()
		if orderMode == "partial" {
			var savedCanvas model.CanvasProject
			if err := db.Where("id = ? AND user_id = ?", "canvas", group.ID).First(&savedCanvas).Error; err != nil {
				t.Fatal(err)
			}
			var current map[string]any
			if err := json.Unmarshal([]byte(savedCanvas.PayloadJSON), &current); err != nil {
				t.Fatal(err)
			}
			for _, rawNode := range current["nodes"].([]any) {
				node := rawNode.(map[string]any)
				if node["id"] == "target" {
					node["metadata"].(map[string]any)["videoReferenceOrder"] = []string{"clip", "role", "plain"}
				}
			}
			changed, err := json.Marshal(current)
			if err != nil {
				t.Fatal(err)
			}
			if err := db.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ?", "canvas", group.ID).Update("payload_json", string(changed)).Error; err != nil {
				t.Fatal(err)
			}
			_, _ = service.RecoverOriginalMedia(recoveryCtx, token, task.ID)
			mu.Lock()
			gotPosts := posts
			mu.Unlock()
			if gotPosts != 1 {
				t.Fatal("changed ordered controls crossed the recovery fence")
			}
			if err := db.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ?", "canvas", group.ID).Update("payload_json", savedCanvas.PayloadJSON).Error; err != nil {
				t.Fatal(err)
			}
			var savedTask model.Task
			if err := db.First(&savedTask, "id = ?", task.ID).Error; err != nil {
				t.Fatal(err)
			}
			attempt, err := svc.repo.LatestRouteAttempt(task.ID)
			if err != nil {
				t.Fatal(err)
			}
			row, err := svc.repo.ImageSubmission(attempt.ID, task.ID, task.UserID)
			if err != nil {
				t.Fatal(err)
			}
			wire, err := svc.imageSubmissionWire(row)
			inputDigest := sha256.Sum256([]byte(savedTask.InputJSON))
			if err != nil || wire.TeamTaskInputHash != hex.EncodeToString(inputDigest[:]) {
				t.Fatal("original wire did not freeze the persisted task")
			}
			originalCipher := row.RequestCipher
			wire.TeamTaskInputHash = ""
			unwitnessed, err := json.Marshal(wire)
			if err != nil {
				t.Fatal(err)
			}
			cipher, err := svc.encryptSettingSecret(string(unwitnessed))
			if err != nil {
				t.Fatal(err)
			}
			if err := db.Model(&model.ImageSubmission{}).Where("attempt_id = ?", row.AttemptID).Update("request_cipher", cipher).Error; err != nil {
				t.Fatal(err)
			}
			_, _ = service.RecoverOriginalMedia(recoveryCtx, token, task.ID)
			mu.Lock()
			gotPosts = posts
			mu.Unlock()
			if gotPosts != 1 {
				t.Fatal("unwitnessed ordered request crossed the recovery fence")
			}
			if err := db.Model(&model.ImageSubmission{}).Where("attempt_id = ?", row.AttemptID).Update("request_cipher", originalCipher).Error; err != nil {
				t.Fatal(err)
			}
			var changedTask map[string]any
			if err := json.Unmarshal([]byte(savedTask.InputJSON), &changedTask); err != nil {
				t.Fatal(err)
			}
			changedTask["metadata"].(map[string]any)["videoReferenceOrder"] = []string{"clip", "role", "plain"}
			changed, err = json.Marshal(changedTask)
			if err != nil {
				t.Fatal(err)
			}
			if err := db.Model(&model.Task{}).Where("id = ?", task.ID).Update("input_json", string(changed)).Error; err != nil {
				t.Fatal(err)
			}
			_, _ = service.RecoverOriginalMedia(recoveryCtx, token, task.ID)
			mu.Lock()
			gotPosts = posts
			mu.Unlock()
			if gotPosts != 1 {
				t.Fatal("changed task controls crossed the recovery fence")
			}
			if err := db.Model(&model.Task{}).Where("id = ?", task.ID).Update("input_json", savedTask.InputJSON).Error; err != nil {
				t.Fatal(err)
			}
			changedTask = nil
			if err := json.Unmarshal([]byte(savedTask.InputJSON), &changedTask); err != nil {
				t.Fatal(err)
			}
			changedTask["config"].(map[string]any)["videoSeconds"] = "6"
			changed, err = json.Marshal(changedTask)
			if err != nil {
				t.Fatal(err)
			}
			if err := db.Model(&model.Task{}).Where("id = ?", task.ID).Update("input_json", string(changed)).Error; err != nil {
				t.Fatal(err)
			}
			_, _ = service.RecoverOriginalMedia(recoveryCtx, token, task.ID)
			mu.Lock()
			gotPosts = posts
			mu.Unlock()
			if gotPosts != 1 {
				t.Fatal("changed task duration crossed the recovery fence")
			}
			if err := db.Model(&model.Task{}).Where("id = ?", task.ID).Update("input_json", savedTask.InputJSON).Error; err != nil {
				t.Fatal(err)
			}
			changed = append([]byte(nil), portrait...)
			changed[len(changed)-1] ^= 1
			if _, err := svc.ResourceService().WriteObject(character, "", bytes.NewReader(changed)); err != nil {
				t.Fatal(err)
			}
			_, _ = service.RecoverOriginalMedia(recoveryCtx, token, task.ID)
			mu.Lock()
			gotPosts = posts
			mu.Unlock()
			if gotPosts != 1 {
				t.Fatal("changed character bytes crossed the recovery fence")
			}
			if _, err := svc.ResourceService().WriteObject(character, "", bytes.NewReader(portrait)); err != nil {
				t.Fatal(err)
			}
		}
		status, err = service.RecoverOriginalMedia(recoveryCtx, token, task.ID)
		if err != nil {
			t.Fatalf("original recovery failed: %v", err)
		}
		if status.Task == model.TaskStatusFailed {
			status, err = service.RecoverOriginalMedia(recoveryCtx, token, task.ID)
			if err != nil {
				t.Fatalf("could not collect the accepted original result: %v", err)
			}
		}
		if status.Task != model.TaskStatusSucceeded || status.Outcome == nil || status.Outcome.Phase != "ready" || status.Charge.ID != charge.ID || status.Charge.Status != "settled" {
			t.Fatalf("original result was not saved and settled: status=%s outcome=%+v charge=%s", status.Task, status.Outcome, status.Charge.Status)
		}
		balance, err := teams.PointAccount(group.ID, owner)
		if err != nil || balance.Account.Balance != 500-wantPoints {
			t.Fatalf("original recovery changed the balance: %+v %v", balance, err)
		}
		mu.Lock()
		defer mu.Unlock()
		if posts != 2 || len(postKeys) != 2 || postKeys[0] == "" || postKeys[0] != postKeys[1] || !bytes.Equal(postBodies[0], postBodies[1]) {
			t.Fatalf("original recovery did not preserve request identity: posts=%d", posts)
		}
		wantUploads := 5
		if kind == "image" {
			wantUploads = 3
		}
		if len(uploads) != wantUploads {
			t.Fatalf("recovery repeated reference uploads: %d", len(uploads))
		}
		return
	}
	if outcome.Err != nil || task.Status != model.TaskStatusSucceeded {
		t.Fatalf("worker did not complete the admitted task: status=%s stage=%s err=%v taskError=%s", task.Status, task.Stage, outcome.Err, task.Error)
	}
	mu.Lock()
	wantUploads, wantOperation := 5, "reference_to_video"
	if kind == "image" {
		wantUploads, wantOperation = 3, "edit"
	}
	wantRefs := wantUploads
	if orderMode == "frames" {
		wantRefs = 6
	}
	if posts != 1 || len(uploads) != wantUploads || submitted.Operation != wantOperation || submitted.Input.Prompt != quote.EffectivePrompt || len(submitted.Input.References) != wantRefs {
		t.Fatalf("worker dispatched different request: posts=%d uploads=%d refs=%d operation=%s promptEqual=%t", posts, len(uploads), len(submitted.Input.References), submitted.Operation, submitted.Input.Prompt == quote.EffectivePrompt)
	}
	if orderMode == "frames" {
		refs := submitted.Input.References
		if refs[0].Role != "first_frame" || refs[1].Role != "last_frame" || refs[0].URL != refs[1].URL || refs[2].Role != "reference" {
			t.Fatalf("keyframe slots were not emitted from one upload: %+v", refs)
		}
		mu.Unlock()
	} else {
		for index, reference := range input.TeamCharacterContext.References {
			ticket := fmt.Sprintf("ticket-%d", index+1)
			actual := uploads[ticket]
			if actual.Kind != reference.Kind || actual.SHA256 != reference.SHA256 || actual.Bytes != reference.Bytes || submitted.Input.References[index].Role != "reference" || submitted.Input.References[index].URL != upstream.URL+"/reference/"+ticket {
				t.Fatalf("worker reference %d differed from frozen proof", index)
			}
		}
		mu.Unlock()
	}
	status, err := service.StatusByTask(token, task.ID)
	if err != nil || status.Charge.Status != "settled" || status.Task != model.TaskStatusSucceeded {
		t.Fatalf("worker completion was not settled: %+v %v", status, err)
	}
	balance, err := teams.PointAccount(group.ID, owner)
	if err != nil || balance.Account.Balance != 500-wantPoints {
		t.Fatalf("unexpected post-settlement balance: %+v %v", balance, err)
	}
}

func syntheticColor(red uint8) color.NRGBA { return color.NRGBA{R: red, A: 255} }
