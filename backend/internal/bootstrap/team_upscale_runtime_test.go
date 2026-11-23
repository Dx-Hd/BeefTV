package bootstrap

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
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/asset"
	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/team"
	"infinite-canvas/backend/internal/topaz"
	"infinite-canvas/backend/internal/workspace"

	"github.com/gin-gonic/gin"
	"gorm.io/gorm"
)

func TestTeamUpscaleProductionRoutesAndWorker(t *testing.T) {
	gin.SetMode(gin.TestMode)
	for _, scenario := range []struct {
		name     string
		role     string
		unknown  bool
		video    bool
		personal bool
		browser  bool
	}{
		{name: "admin-completed", role: team.RoleAdmin},
		{name: "editor-unknown", role: team.RoleEditor, unknown: true},
		{name: "video-completed", role: team.RoleEditor, video: true},
		{name: "video-unknown", role: team.RoleAdmin, video: true, unknown: true},
		{name: "personal-image", personal: true},
		{name: "personal-image-browser", personal: true, browser: true},
	} {
		t.Run(scenario.name, func(t *testing.T) {
			if scenario.browser && os.Getenv("BEEFTV_PERSONAL_UPSCALE_BROWSER") != "1" {
				t.Skip("set BEEFTV_PERSONAL_UPSCALE_BROWSER=1 to run Chromium against the owner router")
			}
			var original bytes.Buffer
			imageData := image.NewNRGBA(image.Rect(0, 0, 3, 2))
			imageData.Set(1, 1, color.NRGBA{R: 230, A: 255})
			if err := png.Encode(&original, imageData); err != nil {
				t.Fatal(err)
			}
			source := original.Bytes()
			kind, mime, fileName, modelID, modelName, outputFormat := "image", "image/png", "source.png", "topaz-standard-v2", "Standard V2", "png"
			width, height, duration, maxPixels := 3, 2, 0, 6
			options := []string{"upscale_factor", "output_format", "face_enhancement"}
			makeVideo := func(duration string) []byte {
				ffmpeg, ffprobe := os.Getenv("BEEFTV_IMPORT_SYNTHETIC_FFMPEG"), os.Getenv("BEEFTV_IMPORT_SYNTHETIC_FFPROBE")
				if ffmpeg == "" || ffprobe == "" {
					t.Skip("synthetic media tools are not configured")
				}
				t.Setenv("CANVAS_FFMPEG_PATH", ffmpeg)
				t.Setenv("CANVAS_FFPROBE_PATH", ffprobe)
				path := filepath.Join(t.TempDir(), "source.mp4")
				cmd := exec.Command(ffmpeg, "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=64x64:rate=5:duration="+duration, "-c:v", "libx264", "-pix_fmt", "yuv420p", path)
				if output, err := cmd.CombinedOutput(); err != nil {
					t.Fatalf("generate synthetic video: %v: %s", err, output)
				}
				data, err := os.ReadFile(path)
				if err != nil {
					t.Fatal(err)
				}
				return data
			}
			if scenario.video {
				kind, mime, fileName, modelID, modelName, outputFormat = "video", "video/mp4", "source.mp4", "topaz-proteus", "Proteus", "mp4"
				width, height, duration, maxPixels = 64, 64, 1000, 4096
				options = []string{"upscale_factor", "H264_output"}
				source = makeVideo("1")
			}
			result := source
			if scenario.personal {
				var encoded bytes.Buffer
				output := image.NewNRGBA(image.Rect(0, 0, 2*width, 2*height))
				output.Set(2, 2, color.NRGBA{G: 230, A: 255})
				if err := png.Encode(&encoded, output); err != nil {
					t.Fatal(err)
				}
				result = encoded.Bytes()
			}
			digest := sha256.Sum256(source)
			var uploads, estimates, posts, queries atomic.Int32
			var releaseUnknown atomic.Bool
			var received []byte
			var submittedRef string
			var queriedRefs []string
			var receivedMu sync.Mutex
			var upstream *httptest.Server
			upstream = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				w.Header().Set("Content-Type", "application/json")
				switch {
				case r.URL.Path == "/api/oauth/device/code":
					_ = json.NewEncoder(w).Encode(map[string]any{"device_code": "fixture", "user_code": "ABCD-EFGH", "verification_uri": upstream.URL + "/desktop-auth", "expires_in": 60, "interval": 1})
				case r.URL.Path == "/api/oauth/device/token":
					_ = json.NewEncoder(w).Encode(map[string]any{"api_key": "synthetic-key", "base_url": upstream.URL + "/v1", "key_name": "fixture", "token_id": 101, "market": "enterprise", "group": "enterprise", "account": map[string]any{"id": 7, "username": "fixture"}})
				case r.URL.Path == "/api/oauth/device/complete":
					_ = json.NewEncoder(w).Encode(map[string]any{"success": true})
				case r.URL.Path == "/v1/beeftv/connection":
					_ = json.NewEncoder(w).Encode(map[string]any{"market": "enterprise", "token_id": 101, "account": map[string]any{"id": 7, "username": "fixture"}})
				case r.Method == http.MethodGet && r.URL.Path == "/api/enterprise/catalog":
					if r.Header.Get("Authorization") != "" {
						t.Error("public synthetic catalog received a credential")
					}
					w.WriteHeader(http.StatusNotFound)
				case r.Method == http.MethodGet && r.URL.Path == "/v1/models":
					w.Header().Set(beeftv.MediaProtocolHeader, beeftv.MediaProtocolVersion)
					_ = json.NewEncoder(w).Encode(map[string]any{"media_protocol": beeftv.MediaDiscovery{Version: beeftv.MediaProtocolVersion, SupportedMediaTypes: []string{"upscale"}, TaskSubmitURL: "/v1/media/tasks", TaskQueryURLTemplate: "/v1/media/tasks/{task_ref}", UploadsURL: "/v1/media/uploads"}, "data": []any{map[string]any{"id": modelID, "media_capabilities_version": "fixture", "media_capabilities": map[string]any{"upscale": beeftv.MediaCapability{Operations: []string{"upscale"}, Options: options, ReferenceKinds: []string{kind}, MaxOutputs: 1}}}}})
				case scenario.personal && r.Method == http.MethodPost && r.URL.Path == "/v1/media-upscale/estimate":
					estimates.Add(1)
					var request map[string]any
					if err := json.NewDecoder(r.Body).Decode(&request); err != nil || request["model"] != modelID || request["image_url"] != upstream.URL+"/source" || request["upscale_factor"] != float64(2) || request["output_format"] != outputFormat || request["face_enhancement"] != false || r.Header.Get("Idempotency-Key") != "" {
						t.Errorf("unexpected synthetic upscale estimate: %v %v", request, err)
					}
					_ = json.NewEncoder(w).Encode(beeftv.UpscaleEstimate{Model: modelID, Currency: "CNY", Reservation: 1.25})
				case r.Method == http.MethodPost && r.URL.Path == "/v1/media/uploads":
					uploads.Add(1)
					_ = json.NewEncoder(w).Encode(beeftv.UploadSession{Ticket: "fixture", UploadURL: upstream.URL + "/put", UploadMethod: "PUT"})
				case r.Method == http.MethodPut && r.URL.Path == "/put":
					body, err := io.ReadAll(r.Body)
					if err != nil {
						t.Error(err)
					}
					if scenario.personal && !bytes.Equal(body, source) {
						t.Error("upstream upload did not contain the owned source bytes")
					}
					receivedMu.Lock()
					received = body
					receivedMu.Unlock()
				case r.Method == http.MethodPost && r.URL.Path == "/v1/media/uploads/complete":
					_ = json.NewEncoder(w).Encode(beeftv.UploadedMedia{URL: upstream.URL + "/source", Kind: kind, Mime: mime, Bytes: int64(len(source)), SHA256: hex.EncodeToString(digest[:])})
				case r.Method == http.MethodPost && r.URL.Path == "/v1/media/tasks":
					posts.Add(1)
					var request beeftv.MediaRequest
					if err := json.NewDecoder(r.Body).Decode(&request); err != nil || request.TaskRef == "" || request.TaskRef != r.Header.Get("Idempotency-Key") || request.MediaType != "upscale" || request.Operation != "upscale" || request.Model != modelID || request.Options["upscale_factor"] != float64(2) || len(request.Input.References) != 1 || request.Input.References[0].Kind != kind || (scenario.video && request.Options["H264_output"] != true) {
						t.Errorf("unexpected synthetic upscale submission: %v", err)
					}
					receivedMu.Lock()
					submittedRef = request.TaskRef
					receivedMu.Unlock()
					if scenario.unknown {
						connection, _, err := w.(http.Hijacker).Hijack()
						if err != nil {
							t.Error(err)
							return
						}
						_ = connection.Close()
						return
					}
					_ = json.NewEncoder(w).Encode(beeftv.MediaTask{TaskRef: request.TaskRef, MediaType: "upscale", Status: "completed", Outputs: []beeftv.MediaOutput{{Kind: kind, URL: upstream.URL + "/result"}}})
				case r.Method == http.MethodGet && strings.HasPrefix(r.URL.Path, "/v1/media/tasks/"):
					queries.Add(1)
					receivedMu.Lock()
					queriedRefs = append(queriedRefs, strings.TrimPrefix(r.URL.Path, "/v1/media/tasks/"))
					receivedMu.Unlock()
					if scenario.unknown && releaseUnknown.Load() {
						_ = json.NewEncoder(w).Encode(beeftv.MediaTask{TaskRef: strings.TrimPrefix(r.URL.Path, "/v1/media/tasks/"), MediaType: "upscale", Status: "completed", Outputs: []beeftv.MediaOutput{{Kind: kind, URL: upstream.URL + "/result"}}})
					} else {
						w.WriteHeader(http.StatusNotFound)
					}
				case r.Method == http.MethodGet && r.URL.Path == "/result":
					w.Header().Set("Content-Type", mime)
					_, _ = w.Write(result)
				default:
					t.Errorf("unexpected synthetic upstream request: %s %s", r.Method, r.URL.Path)
					w.WriteHeader(http.StatusNotFound)
				}
			}))
			t.Cleanup(upstream.Close)
			t.Setenv(beeftv.TestOriginEnv, upstream.URL)
			t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
			pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
			if err != nil {
				t.Fatal(err)
			}
			t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
			dataDir := t.TempDir()
			rt, err := Open(context.Background(), Config{Profile: ProfileServer, DataDir: dataDir, ListenAddr: "127.0.0.1:0", TeamListenAddr: "127.0.0.1:0", AutoMigrate: true, ShutdownTimeout: 5 * time.Second})
			if err != nil {
				t.Fatal(err)
			}
			rt.personalChild = true
			var connection *beeftv.Service
			t.Cleanup(func() {
				releaseUnknown.Store(true)
				ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
				defer cancel()
				if err := rt.Close(ctx); err != nil {
					t.Errorf("close synthetic runtime: %v", err)
				}
				if connection != nil {
					connection.Close()
				}
			})
			provider, err := workspace.NewProviderConfig(dataDir)
			if err != nil {
				t.Fatal(err)
			}
			connection, err = beeftv.New(beeftv.Options{DataDir: dataDir, Origin: upstream.URL, Provider: provider, HTTPClient: upstream.Client(), OpenURL: func(string) error { return nil }, Sleep: func(time.Duration) {}, FetchCatalog: func(string, string) ([]beeftv.CatalogModel, error) {
				return []beeftv.CatalogModel{{ID: modelID}}, nil
			}})
			if err != nil {
				t.Fatal(err)
			}
			if _, err := connection.Start(context.Background()); err != nil {
				t.Fatal(err)
			}
			connectionDeadline := time.Now().Add(5 * time.Second)
			for connection.Status().State != beeftv.StateConnected && time.Now().Before(connectionDeadline) {
				time.Sleep(10 * time.Millisecond)
			}
			if connection.Status().State != beeftv.StateConnected {
				t.Fatalf("synthetic account did not connect: %s", connection.Status().State)
			}
			rt.service.SetBeefTV(connection)
			owner, err := rt.service.LocalWorkspaceOwner()
			if err != nil {
				t.Fatal(err)
			}
			ownerServer := httptest.NewServer(rt.handler)
			defer ownerServer.Close()
			client := &http.Client{Timeout: 15 * time.Second, Transport: &http.Transport{Proxy: nil}}
			defer client.CloseIdleConnections()
			call := func(server, method, path, token string, value any) (int, []byte) {
				t.Helper()
				var body io.Reader
				if value != nil {
					raw, err := json.Marshal(value)
					if err != nil {
						t.Fatal(err)
					}
					body = bytes.NewReader(raw)
				}
				request, err := http.NewRequest(method, server+path, body)
				if err != nil {
					t.Fatal(err)
				}
				request.Header.Set("Content-Type", "application/json")
				if token != "" {
					request.Header.Set("Authorization", "Bearer "+token)
				}
				response, err := client.Do(request)
				if err != nil {
					t.Fatal(err)
				}
				defer response.Body.Close()
				raw, err := io.ReadAll(response.Body)
				if err != nil {
					t.Fatal(err)
				}
				if bytes.Contains(raw, []byte("synthetic-key")) {
					t.Fatal("synthetic credential appeared in HTTP response")
				}
				return response.StatusCode, raw
			}
			if scenario.personal {
				resource, err := rt.service.UploadLocalResourceFile(owner.ID, fileName, int64(len(source)), kind, width, height, 0, bytes.NewReader(source))
				if err != nil {
					t.Fatal(err)
				}
				verifyPersonalUpscale(t, rt, ownerServer.URL, resource, result, scenario.browser, &estimates, &uploads, &posts, func(method, path string, value any) (int, []byte) {
					return call(ownerServer.URL, method, path, "", value)
				})
				return
			}
			members := team.New(rt.db)
			group, err := members.Create(owner.ID, "synthetic upscale team")
			if err != nil {
				t.Fatal(err)
			}
			principal := team.Principal{WorkspaceID: owner.ID}
			if _, _, err := members.GrantPoints(group.ID, principal, "fund", 100, ""); err != nil {
				t.Fatal(err)
			}
			tokens := map[string]string{}
			for _, role := range []string{team.RoleAdmin, team.RoleEditor, team.RoleViewer} {
				_, invite, err := members.Invite(group.ID, principal, role, time.Now().Add(time.Hour))
				if err != nil {
					t.Fatal(err)
				}
				_, tokens[role], err = members.Join(invite, "upscale-"+role, "fixture", "synthetic-password")
				if err != nil {
					t.Fatal(err)
				}
			}
			otherTeam, err := members.Create(owner.ID, "other synthetic team")
			if err != nil {
				t.Fatal(err)
			}
			_, otherInvite, err := members.Invite(otherTeam.ID, principal, team.RoleEditor, time.Now().Add(time.Hour))
			if err != nil {
				t.Fatal(err)
			}
			_, otherToken, err := members.Join(otherInvite, "other-editor", "fixture", "synthetic-password")
			if err != nil {
				t.Fatal(err)
			}
			resource, err := rt.service.UploadLocalResourceFile(group.ID, fileName, int64(len(source)), kind, width, height, int64(duration), bytes.NewReader(source))
			if err != nil {
				t.Fatal(err)
			}
			workspace := team.NewCanvasWorkspace(rt.db, rt.service.CanvasService(), rt.service.ResourceService(), rt.service)
			assetDocument, _ := json.Marshal(map[string]any{"id": "source-asset", "kind": kind, "title": "fixture", "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + resource.ID, "mimeType": mime, "bytes": len(source), "width": width, "height": height, "durationMs": duration}})
			if _, err := workspace.CreateAsset(tokens[team.RoleEditor], assetDocument); err != nil {
				t.Fatal(err)
			}
			canvas, _ := json.Marshal(map[string]any{"id": "upscale-canvas", "title": "fixture", "revision": 0, "nodes": []any{
				map[string]any{"id": "source-node", "type": kind, "metadata": map[string]any{"status": "success", "assetId": "source-asset", "storageKey": "resource:" + resource.ID}},
				map[string]any{"id": "processor", "type": "upscale", "metadata": map[string]any{"upscale": map[string]any{"channelId": "beeftv", "scale": 2, kind: map[string]any{"mode": "precision", "model": modelName, "outputFormat": outputFormat}}}},
				map[string]any{"id": "output", "type": kind, "metadata": map[string]any{}},
			}, "connections": []any{map[string]any{"id": "input-edge", "fromNodeId": "source-node", "toNodeId": "processor"}, map[string]any{"id": "output-edge", "fromNodeId": "processor", "toNodeId": "output"}}})
			if _, err := workspace.CreateCanvas(tokens[team.RoleEditor], canvas); err != nil {
				t.Fatal(err)
			}
			memberServer := httptest.NewServer(rt.teamHandler)
			defer memberServer.Close()
			rate := map[string]any{"revision": 0, "items": []any{map[string]any{"mediaType": kind, "mode": "precision", "model": modelName, "scale": 2, "outputFormat": outputFormat, "maxSourcePixels": maxPixels, "pointsPerUnit": 8, "apiCostMicros": 400000}}}
			if status, raw := call(ownerServer.URL, http.MethodPut, "/api/settings/upscale-point-rates", "", rate); status != http.StatusOK {
				t.Fatalf("owner pricing route: %d %s", status, raw)
			}
			target := team.UpscaleTarget{CanvasID: "upscale-canvas", ProcessorNodeID: "processor", SourceNodeID: "source-node", OutputNodeID: "output"}
			if status, _ := call(memberServer.URL, http.MethodPost, "/api/team/upscale/quote", tokens[team.RoleViewer], target); status != http.StatusForbidden {
				t.Fatalf("viewer quote status %d", status)
			}
			if status, _ := call(memberServer.URL, http.MethodPost, "/api/team/upscale/quote", "", target); status != http.StatusUnauthorized {
				t.Fatalf("anonymous quote status %d", status)
			}
			if status, _ := call(memberServer.URL, http.MethodPost, "/api/team/upscale/quote", otherToken, target); status != http.StatusNotFound && status != http.StatusForbidden {
				t.Fatalf("another team accessed the canvas: %d", status)
			}
			status, raw := call(memberServer.URL, http.MethodPost, "/api/team/upscale/quote", tokens[scenario.role], target)
			var quote struct {
				Data team.UpscaleQuote `json:"data"`
			}
			if status != http.StatusOK || json.Unmarshal(raw, &quote) != nil || quote.Data.Pricing.Points != 8 || quote.Data.Pricing.SourceWidth != int64(width) || quote.Data.Pricing.SourceHeight != int64(height) || quote.Data.Pricing.DurationMs != int64(duration) {
				t.Fatalf("production quote: %d %s", status, raw)
			}
			request := team.UpscaleRequest{UpscaleTarget: target, OperationID: "original-operation", CanvasRevision: quote.Data.CanvasRevision, RateRevision: quote.Data.Pricing.RateRevision, QuoteHash: quote.Data.QuoteHash}
			if status, _ := call(memberServer.URL, http.MethodPost, "/api/team/upscale/submit", tokens[team.RoleViewer], request); status != http.StatusForbidden {
				t.Fatalf("viewer submit status %d", status)
			}
			changed := image.NewNRGBA(image.Rect(0, 0, 3, 2))
			changed.Set(1, 1, color.NRGBA{B: 230, A: 255})
			var changedBytes bytes.Buffer
			if err := png.Encode(&changedBytes, changed); err != nil {
				t.Fatal(err)
			}
			if scenario.video {
				changedBytes.Reset()
				changedBytes.Write(makeVideo("1.2"))
			}
			blobs := asset.NewFileStore(dataDir)
			if err := blobs.Write(resource.ObjectKey, &changedBytes); err != nil {
				t.Fatal(err)
			}
			if status, _ := call(memberServer.URL, http.MethodPost, "/api/team/upscale/submit", tokens[scenario.role], request); status != http.StatusConflict {
				t.Fatalf("changed source accepted with original quote: %d", status)
			}
			if err := blobs.Write(resource.ObjectKey, bytes.NewReader(source)); err != nil {
				t.Fatal(err)
			}
			injected := errors.New("synthetic binding failure")
			var bindingFailureObserved atomic.Bool
			if err := rt.db.Callback().Create().Before("gorm:create").Register("test_upscale_rollback", func(tx *gorm.DB) {
				if tx.Statement.Table == "dxtv_team_upscale_submissions" {
					bindingFailureObserved.Store(true)
					tx.AddError(injected)
				}
			}); err != nil {
				t.Fatal(err)
			}
			status, _ = call(memberServer.URL, http.MethodPost, "/api/team/upscale/submit", tokens[scenario.role], request)
			if err := rt.db.Callback().Create().Remove("test_upscale_rollback"); err != nil {
				t.Fatal(err)
			}
			if status < 400 || !bindingFailureObserved.Load() {
				t.Fatal("injected binding failure was not reached or was accepted")
			}
			var taskCount, chargeCount, bindingCount, reserveCount int64
			rt.db.Model(&model.Task{}).Where("user_id = ?", group.ID).Count(&taskCount)
			rt.db.Model(&model.TeamGenerationCharge{}).Where("team_id = ?", group.ID).Count(&chargeCount)
			rt.db.Model(&model.TeamUpscaleSubmission{}).Where("team_id = ?", group.ID).Count(&bindingCount)
			rt.db.Model(&model.TeamPointEvent{}).Where("team_id = ? AND kind = ?", group.ID, "reserve").Count(&reserveCount)
			var account model.TeamPointAccount
			if err := rt.db.First(&account, "team_id = ?", group.ID).Error; err != nil {
				t.Fatal(err)
			}
			revision, err := workspace.CanvasRevision(tokens[scenario.role], "upscale-canvas")
			rolledBackCanvas, canvasErr := workspace.Canvas(tokens[scenario.role], "upscale-canvas")
			if err != nil || canvasErr != nil || taskCount != 0 || chargeCount != 0 || bindingCount != 0 || reserveCount != 0 || account.Balance != 100 || revision != quote.Data.CanvasRevision || bytes.Contains(rolledBackCanvas, []byte(`"taskId"`)) {
				t.Fatalf("rollback leaked state: tasks=%d charges=%d bindings=%d reserves=%d balance=%d revision=%d err=%v canvasErr=%v", taskCount, chargeCount, bindingCount, reserveCount, account.Balance, revision, err, canvasErr)
			}
			if !scenario.unknown {
				policy, err := rt.service.RuntimePolicy()
				if err != nil {
					t.Fatal(err)
				}
				active := make([]model.Task, policy.Task.ActiveTaskLimit)
				for index := range active {
					active[index] = model.Task{ID: fmt.Sprintf("fixture-quota-%04d", index), UserID: group.ID, ProjectID: target.CanvasID, Type: "canvas_image", Status: model.TaskStatusQueued, InputJSON: "{}"}
				}
				if err := rt.db.CreateInBatches(active, 100).Error; err != nil {
					t.Fatal(err)
				}
				if status, _ := call(memberServer.URL, http.MethodPost, "/api/team/upscale/submit", tokens[scenario.role], request); status < 400 {
					t.Fatal("active-task quota did not reject admission")
				}
				if err := rt.db.First(&account, "team_id = ?", group.ID).Error; err != nil || account.Balance != 100 {
					t.Fatalf("quota failure changed balance: %d %v", account.Balance, err)
				}
				if err := rt.db.Where("user_id = ? AND id LIKE ?", group.ID, "fixture-quota-%").Delete(&model.Task{}).Error; err != nil {
					t.Fatal(err)
				}
			}
			status, raw = call(memberServer.URL, http.MethodPost, "/api/team/upscale/submit", tokens[scenario.role], request)
			var admitted struct {
				Data struct {
					Charge   model.TeamGenerationCharge `json:"charge"`
					Replayed bool                       `json:"replayed"`
				} `json:"data"`
			}
			if status != http.StatusOK || json.Unmarshal(raw, &admitted) != nil || admitted.Data.Replayed || admitted.Data.Charge.TaskID == "" || admitted.Data.Charge.Points != 8 {
				t.Fatalf("production submit: %d %s", status, raw)
			}
			taskID := admitted.Data.Charge.TaskID
			if status, _ := call(memberServer.URL, http.MethodPost, "/api/team/upscale/task/"+taskID+"/recover", otherToken, map[string]any{}); status != http.StatusNotFound && status != http.StatusForbidden {
				t.Fatalf("another team accessed the task: %d", status)
			}
			status, raw = call(memberServer.URL, http.MethodPost, "/api/team/upscale/submit", tokens[scenario.role], request)
			var replay struct {
				Data struct {
					Charge   model.TeamGenerationCharge `json:"charge"`
					Replayed bool                       `json:"replayed"`
				} `json:"data"`
			}
			if status != http.StatusOK || json.Unmarshal(raw, &replay) != nil || !replay.Data.Replayed || replay.Data.Charge.TaskID != taskID {
				t.Fatalf("original operation replay: %d %s", status, raw)
			}
			if status, _ := call(memberServer.URL, http.MethodGet, "/api/team/upscale/by-operation/original-operation", tokens[team.RoleAdmin], nil); status != http.StatusOK {
				t.Fatalf("admin operation lookup: %d", status)
			}
			if scenario.role == team.RoleAdmin {
				if status, _ := call(memberServer.URL, http.MethodGet, "/api/team/upscale/by-operation/original-operation", tokens[team.RoleEditor], nil); status != http.StatusForbidden {
					t.Fatalf("other editor operation lookup: %d", status)
				}
			}
			var task model.Task
			var binding model.TeamUpscaleSubmission
			if err := rt.db.First(&task, "id = ?", taskID).Error; err != nil {
				t.Fatal(err)
			}
			if err := rt.db.First(&binding, "task_id = ?", taskID).Error; err != nil {
				t.Fatal(err)
			}
			if task.Type != "canvas_"+kind || task.Operation != "media.upscale.topaz" || strings.Contains(task.InputJSON, "synthetic-key") || binding.SourceSHA256 != hex.EncodeToString(digest[:]) || binding.SourceSize != int64(len(source)) || binding.MediaType != kind || binding.SourceDurationMs != int64(duration) {
				t.Fatal("task admission did not retain the encrypted input and frozen source")
			}
			rt.service.StartWorker()
			if scenario.unknown {
				deadline := time.Now().Add(15 * time.Second)
				for (posts.Load() == 0 || queries.Load() == 0) && time.Now().Before(deadline) {
					time.Sleep(50 * time.Millisecond)
				}
				var pending model.TeamGenerationCharge
				if posts.Load() != 1 || queries.Load() == 0 || rt.db.First(&pending, "task_id = ?", taskID).Error != nil || pending.Status != "reserved" {
					t.Fatalf("uncertain original task was not retained: posts=%d queries=%d status=%s", posts.Load(), queries.Load(), pending.Status)
				}
				for i := 0; i < 2; i++ {
					if status, raw := call(memberServer.URL, http.MethodPost, "/api/team/upscale/task/"+taskID+"/recover", tokens[scenario.role], map[string]any{}); status != http.StatusOK {
						t.Fatalf("recover pending original task: %d %s", status, raw)
					}
					if status, raw := call(memberServer.URL, http.MethodPost, "/api/team/upscale/submit", tokens[scenario.role], request); status != http.StatusOK {
						t.Fatalf("replay pending original task: %d %s", status, raw)
					}
				}
				if posts.Load() != 1 {
					t.Fatalf("unknown original task was resubmitted: posts=%d", posts.Load())
				}
				if err := rt.db.First(&task, "id = ?", taskID).Error; err != nil {
					t.Fatal(err)
				}
				// Reconstruct an interrupted task while preserving the real submission fence.
				leaseOwner, leaseUntil, stage := task.LeaseOwner, task.LeaseExpiresAt, task.Stage
				if err := rt.db.Model(&model.Task{}).Where("id = ?", taskID).Updates(map[string]any{"status": model.TaskStatusFailed, "stage": "submission_unknown", "lease_owner": "", "lease_expires_at": nil}).Error; err != nil {
					t.Fatal(err)
				}
				beforeRecovery := queries.Load()
				status, raw := call(memberServer.URL, http.MethodPost, "/api/team/upscale/task/"+taskID+"/recover", tokens[scenario.role], map[string]any{})
				var pendingRecovery struct {
					Reason string `json:"reason"`
					Msg    string `json:"msg"`
				}
				if status != http.StatusConflict || json.Unmarshal(raw, &pendingRecovery) != nil || pendingRecovery.Reason != "team_upscale_original_unconfirmed" || !strings.Contains(pendingRecovery.Msg, "请勿重新生成") || queries.Load() <= beforeRecovery || posts.Load() != 1 {
					t.Fatalf("404 recovery did not retain the original task: status=%d body=%s queries=%d posts=%d", status, raw, queries.Load()-beforeRecovery, posts.Load())
				}
				if err := rt.db.First(&pending, "task_id = ?", taskID).Error; err != nil || pending.Status != "reserved" {
					t.Fatalf("404 recovery changed the reserved charge: status=%s err=%v", pending.Status, err)
				}
				if err := rt.db.First(&account, "team_id = ?", group.ID).Error; err != nil || account.Balance != 92 {
					t.Fatalf("404 recovery changed the balance: balance=%d err=%v", account.Balance, err)
				}
				if err := rt.db.Model(&model.Task{}).Where("id = ?", taskID).Updates(map[string]any{"status": model.TaskStatusRunning, "stage": stage, "lease_owner": leaseOwner, "lease_expires_at": leaseUntil, "next_poll_at": nil}).Error; err != nil {
					t.Fatal(err)
				}
				releaseUnknown.Store(true)
			}
			deadline := time.Now().Add(20 * time.Second)
			for time.Now().Before(deadline) {
				if err := rt.db.First(&task, "id = ?", taskID).Error; err != nil {
					t.Fatal(err)
				}
				if task.Status == model.TaskStatusSucceeded || task.Status == model.TaskStatusFailed {
					break
				}
				time.Sleep(50 * time.Millisecond)
			}
			if task.Status != model.TaskStatusSucceeded || posts.Load() != 1 {
				t.Fatalf("synthetic task did not complete: status=%s stage=%s error=%s uploads=%d posts=%d", task.Status, task.Stage, task.Error, uploads.Load(), posts.Load())
			}
			var outputResource, outputAsset string
			deliveryDeadline := time.Now().Add(8 * time.Second)
			for time.Now().Before(deliveryDeadline) {
				view, err := rt.service.Task(group.ID, taskID)
				if err == nil && len(view.Outputs) == 1 && view.Outputs[0].ResourceID != "" && view.Outputs[0].MaterializedAssetID != "" {
					outputResource, outputAsset = view.Outputs[0].ResourceID, view.Outputs[0].MaterializedAssetID
					document, readErr := workspace.Canvas(tokens[scenario.role], target.CanvasID)
					if readErr == nil && bytes.Contains(document, []byte(outputAsset)) {
						break
					}
				}
				time.Sleep(50 * time.Millisecond)
			}
			if outputResource == "" || outputAsset == "" {
				t.Fatal("upscale result was not delivered to a team-owned resource and asset")
			}
			deliveredCanvas, err := workspace.Canvas(tokens[scenario.role], target.CanvasID)
			var delivered struct {
				Nodes []struct {
					ID       string         `json:"id"`
					Metadata map[string]any `json:"metadata"`
				} `json:"nodes"`
			}
			bound := false
			if err == nil && json.Unmarshal(deliveredCanvas, &delivered) == nil {
				for _, node := range delivered.Nodes {
					bound = bound || node.ID == target.OutputNodeID && node.Metadata["assetId"] == outputAsset && node.Metadata["storageKey"] == "resource:"+outputResource
				}
			}
			if !bound {
				t.Fatalf("upscale result was not bound to its output node: %v", err)
			}
			output, body, err := rt.service.OpenResource(group.ID, outputResource)
			if err != nil {
				t.Fatal(err)
			}
			outputBytes, readErr := io.ReadAll(body)
			body.Close()
			var outputAssetRow model.Asset
			if readErr != nil || output.UserID != group.ID || !bytes.Equal(outputBytes, source) || rt.db.Where("id = ? AND user_id = ?", outputAsset, group.ID).First(&outputAssetRow).Error != nil {
				t.Fatal("upscale output was not preserved in the team workspace")
			}
			receivedMu.Lock()
			actual := append([]byte(nil), received...)
			originalRef, queried := submittedRef, append([]string(nil), queriedRefs...)
			receivedMu.Unlock()
			if uploads.Load() != 1 || !bytes.Equal(actual, source) {
				t.Fatalf("upstream did not receive frozen source bytes: uploads=%d", uploads.Load())
			}
			for _, ref := range queried {
				if ref != originalRef {
					t.Fatal("recovery queried a different task")
				}
			}
			rt.db.Model(&model.Task{}).Where("user_id = ?", group.ID).Count(&taskCount)
			rt.db.Model(&model.TeamGenerationCharge{}).Where("team_id = ?", group.ID).Count(&chargeCount)
			rt.db.Model(&model.TeamUpscaleSubmission{}).Where("team_id = ?", group.ID).Count(&bindingCount)
			if err := rt.db.First(&account, "team_id = ?", group.ID).Error; err != nil || account.Balance != 92 || taskCount != 1 || chargeCount != 1 || bindingCount != 1 {
				t.Fatalf("incorrect replay accounting: balance=%d tasks=%d charges=%d bindings=%d err=%v", account.Balance, taskCount, chargeCount, bindingCount, err)
			}
			if scenario.video && !scenario.unknown {
				verifyTeamUpscaleVideoBrowser(t, rt.db, workspace, tokens[team.RoleEditor], group.ID, resource.ID, memberServer.URL, posts.Load)
			}
		})
	}
}

func verifyPersonalUpscale(t *testing.T, rt *Runtime, backend string, source *model.Resource, result []byte, browser bool, estimates, uploads, posts *atomic.Int32, call func(string, string, any) (int, []byte)) {
	t.Helper()
	const estimatePath = "/api/media-upscale/estimate"
	const submitPath = "/api/media-upscale/tasks"
	request := topaz.Request{ResourceID: source.ID, ChannelID: "beeftv", Mode: "precision", Model: "Standard V2", Scale: 2, OutputFormat: "png", ClientOperationID: "personal-upscale-operation", ProjectID: "upscale-canvas", NodeID: "output"}
	canvas := map[string]any{"project": map[string]any{"id": request.ProjectID, "title": "Synthetic personal upscale", "revision": 0, "nodes": []any{map[string]any{"id": request.NodeID, "type": "image", "metadata": map[string]any{}}}, "connections": []any{}}}
	if status, raw := call(http.MethodPut, "/api/canvas-projects/"+request.ProjectID, canvas); status != http.StatusOK {
		t.Fatalf("seed owner canvas: %d %s", status, raw)
	}
	readData := func(method, path string, body, target any) {
		t.Helper()
		status, raw := call(method, path, body)
		response := struct {
			Code *int `json:"code"`
			Data any  `json:"data"`
		}{Data: target}
		if status != http.StatusOK || json.Unmarshal(raw, &response) != nil || response.Code == nil || *response.Code != 0 {
			t.Fatalf("%s %s: %d %s", method, path, status, raw)
		}
	}
	operationPath := func() string {
		return "/api/tasks/by-operation/" + request.ClientOperationID + "?projectId=" + request.ProjectID
	}
	var admitted model.Task
	wantEstimates := int32(1)
	if browser {
		// The node previews the price, then each confirmation attempt refreshes it.
		wantEstimates = 3
		ctx, cancel := context.WithTimeout(context.Background(), 120*time.Second)
		defer cancel()
		script, err := filepath.Abs(filepath.Join("..", "..", "..", "web", "test", "team-upscale-personal.browser.test.mjs"))
		if err != nil {
			t.Fatal(err)
		}
		cmd := exec.CommandContext(ctx, "node", "--test", "--test-reporter=tap", "--test-name-pattern=^personal upscale owner routes$", script)
		cmd.Env = append(os.Environ(), "BEEFTV_PERSONAL_UPSCALE_URL="+backend, "BEEFTV_PERSONAL_UPSCALE_RESOURCE_ID="+source.ID)
		output, err := cmd.CombinedOutput()
		if err != nil || !bytes.Contains(output, []byte("ok 1 - personal upscale owner routes")) {
			t.Fatalf("personal upscale browser: %v\n%s", err, output)
		}
		t.Logf("Chromium owner-route test passed\n%s", output)
		if err := rt.db.Where("user_id = ? AND project_id = ?", source.UserID, request.ProjectID).First(&admitted).Error; err != nil || admitted.ClientOperationID == nil {
			t.Fatalf("browser did not admit an owner operation: %v", err)
		}
		request.ClientOperationID = *admitted.ClientOperationID
	} else {
		var estimate struct {
			MediaType           string
			Source, Output      struct{ Width, Height int }
			Currency            string
			Reservation         float64
			GenerationSubmitted *bool
			CloudProcessing     bool
		}
		quoteRequest := request
		quoteRequest.ClientOperationID = ""
		readData(http.MethodPost, estimatePath, quoteRequest, &estimate)
		if estimate.MediaType != "image" || estimate.Source.Width != source.Width || estimate.Source.Height != source.Height || estimate.Output.Width != 2*source.Width || estimate.Output.Height != 2*source.Height || estimate.Currency != "CNY" || estimate.Reservation != 1.25 || estimate.GenerationSubmitted == nil || *estimate.GenerationSubmitted || !estimate.CloudProcessing {
			t.Fatalf("unexpected owner estimate: %+v", estimate)
		}
		if status, raw := call(http.MethodGet, operationPath(), nil); status != http.StatusNotFound {
			t.Fatalf("estimate created or exposed a task: %d %s", status, raw)
		}
		readData(http.MethodPost, submitPath, request, &admitted)
		var replay model.Task
		readData(http.MethodPost, submitPath, request, &replay)
		if replay.ID != admitted.ID {
			t.Fatalf("personal operation replay changed task ID: %s -> %s", admitted.ID, replay.ID)
		}
	}
	var receipt model.Task
	readData(http.MethodGet, operationPath(), nil, &receipt)
	if admitted.ID == "" || receipt.ID != admitted.ID || receipt.UserID != source.UserID || receipt.ProjectID != request.ProjectID || receipt.ClientOperationID == nil || *receipt.ClientOperationID != request.ClientOperationID || receipt.Operation != "media.upscale.topaz" || receipt.Type != "canvas_image" || receipt.Status != model.TaskStatusQueued {
		t.Fatalf("unexpected owner operation receipt: id=%s user=%s project=%s type=%s operation=%s status=%s", receipt.ID, receipt.UserID, receipt.ProjectID, receipt.Type, receipt.Operation, receipt.Status)
	}
	if estimates.Load() != wantEstimates || uploads.Load() != wantEstimates || posts.Load() != 0 {
		t.Fatalf("unexpected upstream traffic before worker: estimates=%d uploads=%d submits=%d", estimates.Load(), uploads.Load(), posts.Load())
	}
	rt.service.StartWorker()
	var delivered model.Task
	deadline := time.Now().Add(20 * time.Second)
	for time.Now().Before(deadline) {
		delivered = model.Task{}
		readData(http.MethodGet, "/api/tasks/"+admitted.ID, nil, &delivered)
		if delivered.Status == model.TaskStatusFailed || (delivered.Status == model.TaskStatusSucceeded && len(delivered.Outputs) == 1 && delivered.Outputs[0].MaterializedAssetID != "") {
			break
		}
		time.Sleep(50 * time.Millisecond)
	}
	if delivered.Status != model.TaskStatusSucceeded || len(delivered.Outputs) != 1 {
		t.Fatalf("owner delivery failed: status=%s stage=%s error=%s outputs=%+v", delivered.Status, delivered.Stage, delivered.Error, delivered.Outputs)
	}
	output := delivered.Outputs[0]
	if output.MediaType != "image" || output.ResourceID == "" || output.ResourceID == source.ID || output.MaterializedAssetID == "" {
		t.Fatalf("unexpected personal output: %+v", output)
	}
	var stored model.Resource
	var materialized model.Asset
	if err := rt.db.First(&stored, "id = ? AND user_id = ?", output.ResourceID, source.UserID).Error; err != nil {
		t.Fatalf("personal output resource ownership: %v", err)
	}
	if err := rt.db.First(&materialized, "id = ? AND user_id = ?", output.MaterializedAssetID, source.UserID).Error; err != nil {
		t.Fatalf("personal materialized asset ownership: %v", err)
	}
	if status, raw := call(http.MethodGet, "/api/resources/"+output.ResourceID+"/file", nil); status != http.StatusOK || !bytes.Equal(raw, result) {
		t.Fatalf("personal output bytes differ: status=%d bytes=%d", status, len(raw))
	}
	var tasks int64
	if err := rt.db.Model(&model.Task{}).Where("user_id = ?", source.UserID).Count(&tasks).Error; err != nil || tasks != 1 || estimates.Load() != wantEstimates || uploads.Load() != wantEstimates+1 || posts.Load() != 1 {
		t.Fatalf("personal dispatch counts: tasks=%d estimates=%d uploads=%d submits=%d err=%v", tasks, estimates.Load(), uploads.Load(), posts.Load(), err)
	}
	t.Logf("personal upscale: %d task, %d estimate(s), %d source uploads, %d upstream dispatch, one owned image output", tasks, estimates.Load(), uploads.Load(), posts.Load())
}
