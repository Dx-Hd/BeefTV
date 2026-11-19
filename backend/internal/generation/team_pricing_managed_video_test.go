package generation

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strconv"
	"testing"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

type managedVideoTestFence struct{ sent bool }

func (f *managedVideoTestFence) Sent(context.Context) (bool, error) { return f.sent, nil }
func (f *managedVideoTestFence) Begin(*http.Request) (bool, error) {
	previous := f.sent
	f.sent = true
	return previous, nil
}

func managedVideoPricingFixture(t *testing.T) (*gorm.DB, *TeamPricingGuard, context.Context, Config, beeftv.MediaRequest, []beeftv.LocalMediaReference) {
	t.Helper()
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "fixture.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	conn, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = conn.Close() })
	if err := db.AutoMigrate(&model.Team{}, &model.TeamGenerationCharge{}, &model.Task{}, &model.Resource{}, &model.ImageSubmission{}); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Team{ID: "team", WorkspaceID: "owner", Name: "fixture"}).Error; err != nil {
		t.Fatal(err)
	}
	input := `{"mode":"video","prompt":"sample scene","config":{"model":"fixture-video","credentialRef":"beeftv","mediaProtocolVersion":"managed-media-v1","size":"16:9","videoSeconds":"5","vquality":"720","videoGenerateAudio":"true","count":"1"},"metadata":{"source":"assistant-production","nodeId":"node"},"referenceImages":[{"storageKey":"resource:image1","mimeType":"image/png"},{"storageKey":"resource:image2","mimeType":"image/png"}],"referenceVideos":[{"storageKey":"resource:video","mimeType":"video/mp4"}],"referenceAudios":[{"storageKey":"resource:audio","mimeType":"audio/wav"}]}`
	if err := db.Create(&model.Task{ID: "task", UserID: "team", Type: "canvas_video", Status: model.TaskStatusRunning, RouteRun: 1, InputJSON: input}).Error; err != nil {
		t.Fatal(err)
	}
	for _, resource := range []model.Resource{
		{ID: "image1", UserID: "team", Kind: "image", MimeType: "image/png", Status: model.ResourceStatusReady},
		{ID: "image2", UserID: "team", Kind: "image", MimeType: "image/png", Status: model.ResourceStatusReady},
		{ID: "video", UserID: "team", Kind: "video", MimeType: "video/mp4", Status: model.ResourceStatusReady},
		{ID: "audio", UserID: "team", Kind: "audio", MimeType: "audio/wav", Status: model.ResourceStatusReady},
	} {
		if err := db.Create(&resource).Error; err != nil {
			t.Fatal(err)
		}
	}
	snapshot := (model.TeamMediaReferences{Images: []model.TeamMediaReference{{StorageKey: "resource:image1"}, {StorageKey: "resource:image2"}}, Videos: []model.TeamMediaReference{{StorageKey: "resource:video"}}, Audios: []model.TeamMediaReference{{StorageKey: "resource:audio"}}}).Snapshot()
	charge := model.TeamGenerationCharge{ID: "charge", TeamID: "team", MemberID: "member", OperationID: "op", RequestHash: "hash", CanvasID: "canvas", NodeID: "node", TaskID: "task", RouteRun: 1, Status: "reserved", Kind: "video", ModelKey: "beeftv::fixture-video", Resolution: "720p", AspectRatio: "16:9", GenerateAudio: true, DurationMs: 5000, MediaReferenceSnapshot: snapshot}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	guard := NewTeamPricingGuard(repository.New(db))
	ctx := WithSubmissionKey(WithRuntime(context.Background(), Runtime{TeamPricing: guard, Call: CallMeta{UserID: "team", TaskID: "task", RequestKind: "create"}}), "original")
	config := Config{CredentialRef: beeftv.CredentialRef, MediaProtocolVersion: beeftv.MediaProtocolVersion, Model: "fixture-video", Size: "16:9", VideoSeconds: "5", VQuality: "720", VideoGenerateAudio: "true", Count: "1"}
	request := beeftv.MediaRequest{TaskRef: "original", MediaType: "video", Model: "fixture-video", Operation: "reference_to_video", Options: map[string]any{"seconds": float64(5), "resolution": "720p", "aspect_ratio": "16:9", "generate_audio": true}}
	request.Input.Prompt = "sample scene"
	refs := []beeftv.LocalMediaReference{
		{MediaReference: beeftv.MediaReference{Kind: "image", Role: "reference"}, StorageKey: "resource:image1", MIME: "image/png"},
		{MediaReference: beeftv.MediaReference{Kind: "image", Role: "reference"}, StorageKey: "resource:image2", MIME: "image/png"},
		{MediaReference: beeftv.MediaReference{Kind: "video", Role: "reference"}, StorageKey: "resource:video", MIME: "video/mp4"},
		{MediaReference: beeftv.MediaReference{Kind: "audio", Role: "reference"}, StorageKey: "resource:audio", MIME: "audio/wav"},
	}
	return db, guard, ctx, config, request, refs
}

func TestTeamManagedVideoPricingGuard(t *testing.T) {
	db, guard, ctx, config, request, refs := managedVideoPricingFixture(t)
	if err := guard.checkManagedVideo(ctx, config, request, refs); err != nil {
		t.Fatalf("valid request: %v", err)
	}
	if err := guard.CheckMode(ctx, Input{Mode: "video", Config: config}); err != nil {
		t.Fatalf("priced managed video mode rejected: %v", err)
	}
	if _, err := RunVideoTask(ctx, Input{Mode: "video", Config: config}); err == nil {
		t.Fatal("team video fell back to the unguarded legacy protocol")
	}
	for name, mutate := range map[string]func(*beeftv.MediaRequest){
		"model":         func(r *beeftv.MediaRequest) { r.Model = "other" },
		"prompt":        func(r *beeftv.MediaRequest) { r.Input.Prompt = "other" },
		"operation":     func(r *beeftv.MediaRequest) { r.Operation = "image_to_video" },
		"task identity": func(r *beeftv.MediaRequest) { r.TaskRef = "other" },
		"duration":      func(r *beeftv.MediaRequest) { r.Options["seconds"] = float64(6) },
		"resolution":    func(r *beeftv.MediaRequest) { r.Options["resolution"] = "1080p" },
		"aspect":        func(r *beeftv.MediaRequest) { r.Options["aspect_ratio"] = "9:16" },
		"audio":         func(r *beeftv.MediaRequest) { r.Options["generate_audio"] = false },
		"missing audio": func(r *beeftv.MediaRequest) { delete(r.Options, "generate_audio") },
		"watermark":     func(r *beeftv.MediaRequest) { r.Options["watermark"] = false },
		"seed":          func(r *beeftv.MediaRequest) { r.Options["seed"] = float64(0) },
		"draft":         func(r *beeftv.MediaRequest) { r.Options["draft"] = true },
		"remote reference": func(r *beeftv.MediaRequest) {
			r.Input.References = []beeftv.MediaReference{{Kind: "image", Role: "reference", URL: "https://fixture.invalid/a"}}
		},
	} {
		t.Run(name, func(t *testing.T) {
			changed := request
			changed.Options = make(map[string]any, len(request.Options))
			for key, value := range request.Options {
				changed.Options[key] = value
			}
			mutate(&changed)
			if err := guard.checkManagedVideo(ctx, config, changed, refs); !errors.Is(err, errTeamPricingMismatch) {
				t.Fatalf("changed request accepted: %v", err)
			}
		})
	}
	for name, mutate := range map[string]func([]beeftv.LocalMediaReference) []beeftv.LocalMediaReference{
		"missing":    func(r []beeftv.LocalMediaReference) []beeftv.LocalMediaReference { return r[:3] },
		"reordered":  func(r []beeftv.LocalMediaReference) []beeftv.LocalMediaReference { r[0], r[1] = r[1], r[0]; return r },
		"kind":       func(r []beeftv.LocalMediaReference) []beeftv.LocalMediaReference { r[2].Kind = "image"; return r },
		"frame role": func(r []beeftv.LocalMediaReference) []beeftv.LocalMediaReference { r[0].Role = "first_frame"; return r },
		"inline": func(r []beeftv.LocalMediaReference) []beeftv.LocalMediaReference {
			r[0].DataURL = "data:image/png;base64,AA=="
			return r
		},
		"external url": func(r []beeftv.LocalMediaReference) []beeftv.LocalMediaReference {
			r[0].URL = "https://fixture.invalid/a"
			return r
		},
		"mime": func(r []beeftv.LocalMediaReference) []beeftv.LocalMediaReference { r[0].MIME = "image/jpeg"; return r },
	} {
		t.Run(name, func(t *testing.T) {
			changed := mutate(append([]beeftv.LocalMediaReference(nil), refs...))
			if err := guard.checkManagedVideo(ctx, config, request, changed); !errors.Is(err, errTeamPricingMismatch) {
				t.Fatalf("changed reference accepted: %v", err)
			}
		})
	}
	changedConfig := config
	changedConfig.VideoSeconds = "6"
	if err := guard.checkManagedVideo(ctx, changedConfig, request, refs); !errors.Is(err, errTeamPricingMismatch) {
		t.Fatalf("changed config accepted: %v", err)
	}
	if err := db.Model(&model.Resource{}).Where("id = ?", "audio").Update("user_id", "other").Error; err != nil {
		t.Fatal(err)
	}
	if err := guard.checkManagedVideo(ctx, config, request, refs); !errors.Is(err, errTeamPricingMismatch) {
		t.Fatalf("foreign reference accepted: %v", err)
	}
	if err := db.Model(&model.Resource{}).Where("id = ?", "audio").Update("user_id", "team").Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Update("media_reference_snapshot", "").Error; err != nil {
		t.Fatal(err)
	}
	if err := guard.checkManagedVideo(ctx, config, request, refs); !errors.Is(err, errTeamPricingMismatch) {
		t.Fatalf("missing snapshot accepted: %v", err)
	}
}

func TestTeamManagedVideoDispatchesFirstFrameGuard(t *testing.T) {
	db, guard, ctx, config, request, refs := managedVideoPricingFixture(t)
	var task model.Task
	if err := db.First(&task, "id = ?", "task").Error; err != nil {
		t.Fatal(err)
	}
	var input Input
	if err := json.Unmarshal([]byte(task.InputJSON), &input); err != nil {
		t.Fatal(err)
	}
	input.ReferenceImages[0].ID, input.ReferenceImages[1].ID = "image-a", "image-b"
	input.ReferenceVideos[0].ID, input.ReferenceAudios[0].ID = "video-a", "audio-a"
	input.Metadata["videoEditOperation"], input.Metadata["videoStartFrameNodeId"] = "image_to_video", "image-b"
	raw, err := json.Marshal(input)
	if err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&task).Update("input_json", string(raw)).Error; err != nil {
		t.Fatal(err)
	}
	snapshot, err := TeamVideoFirstFrameInputSnapshot(input)
	if err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Update("media_reference_snapshot", snapshot).Error; err != nil {
		t.Fatal(err)
	}
	request.Operation, refs[1].Role = "image_to_video", "first_frame"
	if err := guard.checkManagedVideo(ctx, config, request, refs); err != nil {
		t.Fatalf("first-frame request rejected: %v", err)
	}
	refs[1].Role = "reference"
	if err := guard.checkManagedVideo(ctx, config, request, refs); !errors.Is(err, errTeamPricingMismatch) {
		t.Fatalf("first-frame role was not enforced: %v", err)
	}
}

func TestTeamManagedVideoTextAndPersonalPaths(t *testing.T) {
	db, guard, ctx, config, request, _ := managedVideoPricingFixture(t)
	var task model.Task
	if err := db.First(&task, "id = ?", "task").Error; err != nil {
		t.Fatal(err)
	}
	var input map[string]any
	if err := json.Unmarshal([]byte(task.InputJSON), &input); err != nil {
		t.Fatal(err)
	}
	delete(input, "referenceImages")
	delete(input, "referenceVideos")
	delete(input, "referenceAudios")
	raw, _ := json.Marshal(input)
	if err := db.Model(&task).Update("input_json", string(raw)).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Update("media_reference_snapshot", "").Error; err != nil {
		t.Fatal(err)
	}
	request.Operation = "text_to_video"
	if err := guard.checkManagedVideo(ctx, config, request, nil); err != nil {
		t.Fatalf("priced text video rejected: %v", err)
	}
	personal := WithSubmissionKey(WithRuntime(context.Background(), Runtime{TeamPricing: guard, Call: CallMeta{UserID: "personal", TaskID: "personal-task"}}), "personal")
	if err := guard.checkManagedVideo(personal, Config{}, beeftv.MediaRequest{}, nil); err != nil {
		t.Fatalf("personal task rejected: %v", err)
	}
}

func TestTeamManagedVideoRejectsChangedPersistedInputAndCharge(t *testing.T) {
	for name, mutate := range map[string]func(*testing.T, *gorm.DB){
		"admitted prompt": func(t *testing.T, db *gorm.DB) {
			var task model.Task
			if err := db.First(&task, "id = ?", "task").Error; err != nil {
				t.Fatal(err)
			}
			var input map[string]any
			if err := json.Unmarshal([]byte(task.InputJSON), &input); err != nil {
				t.Fatal(err)
			}
			input["prompt"] = "changed scene"
			raw, _ := json.Marshal(input)
			if err := db.Model(&task).Update("input_json", string(raw)).Error; err != nil {
				t.Fatal(err)
			}
		},
		"admitted media order": func(t *testing.T, db *gorm.DB) {
			var task model.Task
			if err := db.First(&task, "id = ?", "task").Error; err != nil {
				t.Fatal(err)
			}
			var input map[string]any
			if err := json.Unmarshal([]byte(task.InputJSON), &input); err != nil {
				t.Fatal(err)
			}
			images := input["referenceImages"].([]any)
			images[0], images[1] = images[1], images[0]
			raw, _ := json.Marshal(input)
			if err := db.Model(&task).Update("input_json", string(raw)).Error; err != nil {
				t.Fatal(err)
			}
		},
		"admitted extra control": func(t *testing.T, db *gorm.DB) {
			var task model.Task
			if err := db.First(&task, "id = ?", "task").Error; err != nil {
				t.Fatal(err)
			}
			var input map[string]any
			if err := json.Unmarshal([]byte(task.InputJSON), &input); err != nil {
				t.Fatal(err)
			}
			input["metadata"].(map[string]any)["videoEditOperation"] = "reference_to_video"
			raw, _ := json.Marshal(input)
			if err := db.Model(&task).Update("input_json", string(raw)).Error; err != nil {
				t.Fatal(err)
			}
		},
		"charge aspect": func(t *testing.T, db *gorm.DB) {
			if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Update("aspect_ratio", "9:16").Error; err != nil {
				t.Fatal(err)
			}
		},
		"charge status": func(t *testing.T, db *gorm.DB) {
			if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Update("status", "settled").Error; err != nil {
				t.Fatal(err)
			}
		},
		"route run": func(t *testing.T, db *gorm.DB) {
			if err := db.Model(&model.Task{}).Where("id = ?", "task").Update("route_run", 2).Error; err != nil {
				t.Fatal(err)
			}
		},
		"resource status": func(t *testing.T, db *gorm.DB) {
			if err := db.Model(&model.Resource{}).Where("id = ?", "video").Update("status", "deleted").Error; err != nil {
				t.Fatal(err)
			}
		},
	} {
		t.Run(name, func(t *testing.T) {
			db, guard, ctx, config, request, refs := managedVideoPricingFixture(t)
			mutate(t, db)
			if err := guard.checkManagedVideo(ctx, config, request, refs); !errors.Is(err, errTeamPricingMismatch) {
				t.Fatalf("changed persisted data accepted: %v", err)
			}
		})
	}
}

func TestTeamManagedVideoFrozenAudioDefault(t *testing.T) {
	for _, frame := range []bool{false, true} {
		for _, audio := range []bool{false, true} {
			t.Run(fmt.Sprintf("frame=%t/audio=%t", frame, audio), func(t *testing.T) {
				db, guard, ctx, config, request, refs := managedVideoPricingFixture(t)
				var task model.Task
				if err := db.First(&task, "id = ?", "task").Error; err != nil {
					t.Fatal(err)
				}
				var input Input
				if err := json.Unmarshal([]byte(task.InputJSON), &input); err != nil {
					t.Fatal(err)
				}
				version := "fixture-capability-v1"
				config.VideoGenerateAudio = strconv.FormatBool(audio)
				config.VideoCapabilitiesVersion = &version
				config.CapabilityConfig = &ModelCapabilityConfig{Version: 1, Video: &VideoCapabilityConfig{GenerateAudio: VideoBooleanConfig{Supported: false, Default: audio}}}
				input.Config = config
				if frame {
					input.ReferenceImages[0].ID, input.ReferenceImages[1].ID = "image-a", "image-b"
					input.ReferenceVideos[0].ID, input.ReferenceAudios[0].ID = "video-a", "audio-a"
					input.Metadata["videoEditOperation"], input.Metadata["videoStartFrameNodeId"] = "image_to_video", "image-b"
					snapshot, err := TeamVideoFirstFrameInputSnapshot(input)
					if err != nil {
						t.Fatal(err)
					}
					if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Update("media_reference_snapshot", snapshot).Error; err != nil {
						t.Fatal(err)
					}
					request.Operation, refs[1].Role = "image_to_video", "first_frame"
				}
				raw, _ := json.Marshal(input)
				if err := db.Model(&task).Update("input_json", string(raw)).Error; err != nil {
					t.Fatal(err)
				}
				if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Update("generate_audio", audio).Error; err != nil {
					t.Fatal(err)
				}
				delete(request.Options, "generate_audio")
				if err := guard.checkManagedVideo(ctx, config, request, refs); err != nil {
					t.Fatalf("frozen default rejected: %v", err)
				}
				changed := config
				otherVersion := "fixture-capability-v2"
				changed.VideoCapabilitiesVersion = &otherVersion
				if err := guard.checkManagedVideo(ctx, changed, request, refs); !errors.Is(err, errTeamPricingMismatch) {
					t.Fatalf("changed capability version accepted: %v", err)
				}
				changed = config
				changed.CapabilityConfig = &ModelCapabilityConfig{Version: 1, Video: &VideoCapabilityConfig{GenerateAudio: VideoBooleanConfig{Supported: false, Default: !audio}}}
				if err := guard.checkManagedVideo(ctx, changed, request, refs); !errors.Is(err, errTeamPricingMismatch) {
					t.Fatalf("changed audio default accepted: %v", err)
				}
				request.Options["generate_audio"] = !audio
				if err := guard.checkManagedVideo(ctx, config, request, refs); !errors.Is(err, errTeamPricingMismatch) {
					t.Fatalf("changed audio option accepted: %v", err)
				}
				request.Options["generate_audio"] = audio
				if err := guard.checkManagedVideo(ctx, config, request, refs); !errors.Is(err, errTeamPricingMismatch) {
					t.Fatalf("unsupported explicit audio control accepted: %v", err)
				}
			})
		}
	}
}

func TestTeamManagedVideoGuardRunsBeforeUploadAndSentRecoveryOnlyQueries(t *testing.T) {
	db, guard, _, config, _, _ := managedVideoPricingFixture(t)
	calls := []string{}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls = append(calls, r.Method+" "+r.URL.Path)
		if r.Method != http.MethodGet || r.URL.Path != "/v1/media/tasks/original" {
			t.Errorf("unexpected network request: %s %s", r.Method, r.URL.Path)
			w.WriteHeader(500)
			return
		}
		_ = json.NewEncoder(w).Encode(beeftv.MediaTask{TaskRef: "original", MediaType: "video", Status: "failed", Error: &beeftv.MediaTaskError{Message: "fixture failure"}})
	}))
	defer server.Close()
	fence := &managedVideoTestFence{}
	ctx := WithSubmissionKey(WithRuntime(context.Background(), Runtime{TeamPricing: guard, ManagedMedia: fence, Call: CallMeta{UserID: "team", TaskID: "task", RequestKind: "create"}}), "original")
	client := &beeftv.MediaClient{BaseURL: server.URL, AllowHTTPTest: true, State: fence}
	input := Input{Mode: "video", Prompt: "wrong prompt", Config: config, ReferenceImages: []Media{{ID: "one", StorageKey: "resource:image1"}}}
	_, err := runManagedVideoTask(ctx, client, input)
	if !errors.Is(err, errTeamPricingMismatch) || len(calls) != 0 || fence.sent {
		t.Fatalf("mismatch reached upstream: err=%v calls=%v sent=%v", err, calls, fence.sent)
	}
	fence.sent = true
	if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Update("status", "settled").Error; err != nil {
		t.Fatal(err)
	}
	input.Metadata = map[string]any{"videoStartFrameNodeId": "missing"}
	_, err = runManagedVideoTask(ctx, client, input)
	var taskError *beeftv.MediaTaskError
	if !errors.As(err, &taskError) || len(calls) != 1 || calls[0] != "GET /v1/media/tasks/original" {
		t.Fatalf("recovery failed: err=%v calls=%v", err, calls)
	}
}
