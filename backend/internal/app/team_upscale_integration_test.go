package app

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"image"
	"image/jpeg"
	"image/png"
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
)

func TestTeamUpscaleActualManagedSendUsesFrozenBytes(t *testing.T) {
	for _, format := range []string{"png", "jpeg", "webp"} {
		for _, scenario := range []string{"unpriced", "configured", "unknown"} {
			t.Run(format+"/"+scenario, func(t *testing.T) {
				priced := scenario != "unpriced"
				t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
				var encoded bytes.Buffer
				var err error
				switch format {
				case "png":
					err = png.Encode(&encoded, image.NewNRGBA(image.Rect(0, 0, 2, 2)))
				case "jpeg":
					err = jpeg.Encode(&encoded, image.NewNRGBA(image.Rect(0, 0, 2, 2)), nil)
				case "webp":
					var data []byte
					data, err = base64.StdEncoding.DecodeString("UklGRjoAAABXRUJQVlA4IC4AAADQAQCdASoDAAIAAUAmJaACdLoB+AADsAD+6Wkf+YJX5Budf/2ln60P60P+XAAA")
					_, _ = encoded.Write(data)
				}
				if err != nil {
					t.Fatal(err)
				}
				data := encoded.Bytes()
				mime := "image/" + format
				facts, err := generation.InspectTeamUpscaleSource(context.Background(), "image", mime, bytes.NewReader(data))
				if err != nil {
					t.Fatal(err)
				}
				sum := sha256.Sum256(data)
				var posts, uploads atomic.Int32
				var server *httptest.Server
				server = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
					switch r.URL.Path {
					case "/v1/models":
						w.Header().Set(beeftv.MediaProtocolHeader, beeftv.MediaProtocolVersion)
						_ = json.NewEncoder(w).Encode(map[string]any{"media_protocol": beeftv.MediaDiscovery{Version: beeftv.MediaProtocolVersion, SupportedMediaTypes: []string{"upscale"}, TaskSubmitURL: "/v1/media/tasks", TaskQueryURLTemplate: "/v1/media/tasks/{task_ref}", UploadsURL: "/v1/media/uploads"}, "data": []any{map[string]any{"id": "topaz-standard-v2", "media_capabilities_version": "fixture", "media_capabilities": map[string]any{"upscale": beeftv.MediaCapability{Operations: []string{"upscale"}, Options: []string{"upscale_factor", "output_format", "face_enhancement"}, ReferenceKinds: []string{"image"}, MaxOutputs: 1}}}}})
					case "/v1/media/uploads":
						uploads.Add(1)
						_ = json.NewEncoder(w).Encode(beeftv.UploadSession{Ticket: "original", UploadURL: server.URL + "/put", UploadMethod: "PUT"})
					case "/put":
						body, _ := io.ReadAll(r.Body)
						if !bytes.Equal(body, data) {
							t.Error("sent bytes differ from the confirmed source")
						}
					case "/v1/media/uploads/complete":
						_ = json.NewEncoder(w).Encode(beeftv.UploadedMedia{URL: server.URL + "/source", Kind: "image", Mime: mime, Bytes: int64(len(data)), SHA256: hex.EncodeToString(sum[:])})
					case "/v1/media/tasks":
						posts.Add(1)
						if scenario == "unknown" {
							connection, _, err := w.(http.Hijacker).Hijack()
							if err != nil {
								t.Error(err)
								return
							}
							_ = connection.Close()
							return
						}
						var request beeftv.MediaRequest
						_ = json.NewDecoder(r.Body).Decode(&request)
						if request.MediaType != "upscale" || request.Model != "topaz-standard-v2" || request.Operation != "upscale" || request.Options["upscale_factor"] != float64(2) || len(request.Input.References) != 1 || request.Input.References[0].Role != "source" {
							t.Errorf("unexpected request: %+v", request)
						}
						_ = json.NewEncoder(w).Encode(beeftv.MediaTask{TaskRef: request.TaskRef, MediaType: "upscale", Status: "completed", Outputs: []beeftv.MediaOutput{{Kind: "image", URL: server.URL + "/result.png"}}})
					default:
						if scenario == "unknown" && r.Method == http.MethodGet && strings.HasPrefix(r.URL.Path, "/v1/media/tasks/") {
							w.WriteHeader(http.StatusNotFound)
							return
						}
						t.Errorf("unexpected request %s %s", r.Method, r.URL.Path)
					}
				}))
				defer server.Close()
				dir := t.TempDir()
				svc, db := newManagedImageDirectService(t, filepath.Join(t.TempDir(), "workspace.db"), dir)
				defer closeDB(t, db)
				if err := db.AutoMigrate(&model.TeamUpscaleSubmission{}); err != nil {
					t.Fatal(err)
				}
				key := "users/user-1/image/source." + format
				resourcePath := filepath.Join(svc.dataDir, "resources", filepath.FromSlash(key))
				if err := os.MkdirAll(filepath.Dir(resourcePath), 0700); err != nil {
					t.Fatal(err)
				}
				if err := os.WriteFile(resourcePath, data, 0600); err != nil {
					t.Fatal(err)
				}
				resource := model.Resource{ID: "source", UserID: "user-1", Kind: "image", Provider: "local", ObjectKey: key, MimeType: mime, Status: model.ResourceStatusReady, Size: int64(len(data)), Width: 1, Height: 1}
				if err := svc.repo.CreateResource(&resource); err != nil {
					t.Fatal(err)
				}
				if err := db.Create(&model.Team{ID: "user-1", WorkspaceID: "owner", Name: "fixture"}).Error; err != nil {
					t.Fatal(err)
				}
				if priced {
					if _, err := points.New(db).SaveUpscaleRates(0, []points.UpscaleRate{{MediaType: "image", Mode: "precision", Model: "Standard V2", Scale: 2, OutputFormat: "png", MaxSourcePixels: 6, PointsPerUnit: 8, APICostMicros: 400000}}, "owner"); err != nil {
						t.Fatal(err)
					}
				}
				input := generation.Input{Mode: "image", Prompt: "AI 超分", Upscale: &generation.UpscaleOptions{Factor: 2, OutputFormat: "png"}, ReferenceImages: []generation.Media{{StorageKey: "resource:source", MimeType: mime, Width: int(facts.Width), Height: int(facts.Height)}}, Metadata: map[string]any{"nodeId": "output", "operation": "media.upscale.topaz"}, Config: generation.Config{CredentialRef: beeftv.CredentialRef, MediaProtocolVersion: beeftv.MediaProtocolVersion, BaseURL: server.URL, APIKey: "fixture", Model: "topaz-standard-v2"}}
				raw, _ := json.Marshal(input)
				expires := time.Now().Add(time.Hour)
				task := model.Task{ID: "upscale", UserID: "user-1", ProjectID: "canvas", Type: "canvas_image", Operation: "media.upscale.topaz", Status: model.TaskStatusRunning, RouteRun: 1, InputJSON: string(raw), LeaseOwner: "worker", LeaseExpiresAt: &expires}
				charge := model.TeamGenerationCharge{ID: "charge", TeamID: task.UserID, MemberID: "member", OperationID: "op", RequestHash: "hash", CanvasID: "canvas", NodeID: "output", TaskID: task.ID, RouteRun: 1, Status: "reserved", Kind: "upscale", ModelKey: "beeftv::topaz-standard-v2", CanvasRevision: 1, RateRevision: 1, Points: 8, APICostMicros: 400000}
				binding := model.TeamUpscaleSubmission{TaskID: task.ID, ChargeID: charge.ID, TeamID: task.UserID, MemberID: "member", CanvasID: "canvas", ProcessorNodeID: "processor", SourceNodeID: "source-node", OutputNodeID: "output", ResourceID: "source", SourceSHA256: hex.EncodeToString(sum[:]), SourceMIME: mime, SourceSize: int64(len(data)), SourceWidth: facts.Width, SourceHeight: facts.Height, MediaType: "image", Mode: "precision", Model: "Standard V2", ModelID: "topaz-standard-v2", Scale: 2, OutputFormat: "png", CanvasRevision: 1, RateRevision: 1, Points: 8, RequestHash: "hash", ChargeFingerprint: model.TeamGenerationChargeFingerprint(charge), RouteRun: 1}
				attempt := &model.RouteAttempt{ID: "attempt", TaskID: task.ID, RouteRun: 1, AttemptNumber: 1, ChannelID: beeftv.ChannelID, DispatchState: "submission_unknown", StartedAt: time.Now()}
				for _, row := range []any{&task, &charge, &binding, attempt} {
					if err := db.Create(row).Error; err != nil {
						t.Fatal(err)
					}
				}
				makeContext := func() (context.Context, context.CancelFunc) {
					base, cancel := context.WithTimeout(context.Background(), 600*time.Millisecond)
					ctx := generation.WithEndpoints(base, generation.Endpoints{BeefTVVideoBaseURL: server.URL})
					ctx = svc.bindGenerationRuntime(ctx, generation.CallMeta{UserID: task.UserID, TaskID: task.ID, TaskType: task.Type})
					return context.WithValue(withProviderSubmissionKey(ctx, attempt), imageTaskContext{}, task), cancel
				}
				ctx, cancel := makeContext()
				_, err = generation.Execute(ctx, input)
				cancel()
				if !priced {
					if err == nil || uploads.Load() != 0 || posts.Load() != 0 {
						t.Fatalf("unpriced source reached upstream: %v uploads=%d posts=%d", err, uploads.Load(), posts.Load())
					}
					return
				}
				if scenario == "unknown" {
					if err == nil || uploads.Load() != 1 || posts.Load() != 1 {
						t.Fatalf("missing uncertain send: %v uploads=%d posts=%d", err, uploads.Load(), posts.Load())
					}
					restarted, stop := makeContext()
					_, recoveryErr := generation.Execute(restarted, input)
					stop()
					if recoveryErr == nil || uploads.Load() != 1 || posts.Load() != 1 {
						t.Fatalf("restart repeated send: %v uploads=%d posts=%d", recoveryErr, uploads.Load(), posts.Load())
					}
					return
				}
				if err != nil || uploads.Load() != 1 || posts.Load() != 1 {
					t.Fatalf("confirmed send: %v uploads=%d posts=%d", err, uploads.Load(), posts.Load())
				}
			})
		}
	}
}
