package generation

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"testing"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/model"
)

type videoWitnessFence struct {
	sent        bool
	fingerprint string
}

func (f *videoWitnessFence) Sent(context.Context) (bool, error) { return f.sent, nil }
func (f *videoWitnessFence) Begin(request *http.Request) (bool, error) {
	f.fingerprint = TeamManagedChargeFingerprint(request.Context())
	f.sent = true
	return false, nil
}

func TestTeamManagedVideoRechecksPriceAndInputAfterUpload(t *testing.T) {
	for _, change := range []string{"none", "price", "resource", "prompt"} {
		t.Run(change, func(t *testing.T) {
			t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
			db, guard, _, _, _, _ := managedVideoPricingFixture(t)
			var task model.Task
			if err := db.First(&task, "id = ?", "task").Error; err != nil {
				t.Fatal(err)
			}
			var input Input
			if err := json.Unmarshal([]byte(task.InputJSON), &input); err != nil {
				t.Fatal(err)
			}
			input.ReferenceImages = input.ReferenceImages[:1]
			input.ReferenceImages[0].ID = "frame"
			input.ReferenceVideos, input.ReferenceAudios = nil, nil
			input.Metadata["videoEditOperation"] = "image_to_video"
			input.Metadata["videoStartFrameNodeId"] = "frame"
			data, _ := json.Marshal(input)
			if err := db.Model(&task).Update("input_json", string(data)).Error; err != nil {
				t.Fatal(err)
			}
			snapshot, err := TeamVideoFirstFrameInputSnapshot(input)
			if err != nil {
				t.Fatal(err)
			}
			if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Update("media_reference_snapshot", snapshot).Error; err != nil {
				t.Fatal(err)
			}
			var initial model.TeamGenerationCharge
			if err := db.First(&initial, "id = ?", "charge").Error; err != nil {
				t.Fatal(err)
			}
			var upload beeftv.UploadRequest
			posts := 0
			var server *httptest.Server
			server = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				switch {
				case r.Method == http.MethodGet && r.URL.Path == "/v1/models":
					w.Header().Set(beeftv.MediaProtocolHeader, beeftv.MediaProtocolVersion)
					_ = json.NewEncoder(w).Encode(map[string]any{"media_protocol": beeftv.MediaDiscovery{Version: beeftv.MediaProtocolVersion, SupportedMediaTypes: []string{"video"}, TaskSubmitURL: "/v1/media/tasks", TaskQueryURLTemplate: "/v1/media/tasks/{task_ref}", UploadsURL: "/v1/media/uploads"}})
				case r.Method == http.MethodPost && r.URL.Path == "/v1/media/uploads":
					if err := json.NewDecoder(r.Body).Decode(&upload); err != nil {
						t.Error(err)
					}
					_ = json.NewEncoder(w).Encode(beeftv.UploadSession{Ticket: "ticket", UploadURL: server.URL + "/put", UploadMethod: "PUT"})
				case r.Method == http.MethodPut && r.URL.Path == "/put":
					_, _ = io.Copy(io.Discard, r.Body)
				case r.Method == http.MethodPost && r.URL.Path == "/v1/media/uploads/complete":
					var err error
					switch change {
					case "price":
						err = db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Update("points", 999).Error
					case "resource":
						err = db.Model(&model.Resource{}).Where("id = ?", "image1").Update("status", "deleted").Error
					case "prompt":
						changed := input
						changed.Prompt = "changed after upload"
						value, _ := json.Marshal(changed)
						err = db.Model(&task).Update("input_json", string(value)).Error
					}
					if err != nil {
						t.Error(err)
					}
					_ = json.NewEncoder(w).Encode(beeftv.UploadedMedia{URL: server.URL + "/reference", Kind: upload.Kind, Mime: upload.Mime, Bytes: upload.Bytes, SHA256: upload.SHA256})
				case r.Method == http.MethodPost && r.URL.Path == "/v1/media/tasks":
					posts++
					_ = json.NewEncoder(w).Encode(beeftv.MediaTask{TaskRef: "original", MediaType: "video", Status: "failed", Error: &beeftv.MediaTaskError{Message: "fixture failure"}})
				default:
					t.Errorf("unexpected request: %s %s", r.Method, r.URL.Path)
					w.WriteHeader(http.StatusInternalServerError)
				}
			}))
			defer server.Close()
			fence := &videoWitnessFence{}
			ctx := WithSubmissionKey(WithRuntime(context.Background(), Runtime{TeamPricing: guard, ManagedMedia: fence, Call: CallMeta{UserID: "team", TaskID: "task", RequestKind: "create"}}), "original")
			image := fixturePNG(t, 2, 2)
			client := &beeftv.MediaClient{BaseURL: server.URL, AllowHTTPTest: true, State: fence, Open: func(context.Context, string) (io.ReadCloser, string, int64, error) {
				return io.NopCloser(bytes.NewReader(image)), "image/png", int64(len(image)), nil
			}}
			_, err = runManagedVideoTask(ctx, client, input)
			if change == "none" {
				var failure *beeftv.MediaTaskError
				if !errors.As(err, &failure) || posts != 1 || !fence.sent || fence.fingerprint != model.TeamGenerationChargeFingerprint(initial) {
					t.Fatalf("confirmed request did not reach send fence: err=%v posts=%d sent=%t witness=%q", err, posts, fence.sent, fence.fingerprint)
				}
			} else if !errors.Is(err, errTeamPricingMismatch) || posts != 0 || fence.sent {
				t.Fatalf("%s changed during upload but request was sent: err=%v posts=%d sent=%t", change, err, posts, fence.sent)
			}
		})
	}
}
