package generation

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

type wireRegressionFence struct {
	sent     bool
	mutate   bool
	begins   int
	original beeftv.MediaRequest
}

func (f *wireRegressionFence) Sent(context.Context) (bool, error) { return f.sent, nil }

func (f *wireRegressionFence) Begin(request *http.Request) (bool, error) {
	f.begins++
	if f.sent {
		return true, nil
	}
	f.sent = true
	if !f.mutate {
		return false, nil
	}
	data, err := io.ReadAll(request.Body)
	if err != nil {
		return false, err
	}
	if err := json.Unmarshal(data, &f.original); err != nil {
		return false, err
	}
	f.original.Input.Prompt += " changed"
	replacement, err := json.Marshal(f.original)
	if err != nil {
		return false, err
	}
	request.Body = io.NopCloser(bytes.NewReader(replacement))
	request.ContentLength = int64(len(replacement))
	return false, nil
}

type wireRegressionResources struct {
	ResourcePort
	opens int
}

func (r *wireRegressionResources) Open(userID, id string) (ResourceInfo, io.ReadCloser, error) {
	r.opens++
	data := []byte("synthetic reference bytes")
	return ResourceInfo{ID: id, UserID: userID, Kind: "audio", Status: "ready", MimeType: "audio/wav", Size: int64(len(data))}, io.NopCloser(bytes.NewReader(data)), nil
}

type wireRegressionFixture struct {
	db    *gorm.DB
	guard *TeamPricingGuard
	input Input
	kind  string
}

func newWireRegressionFixture(t *testing.T, kind string, withReference bool) wireRegressionFixture {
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
	if err := db.Create(&model.Team{ID: "team", WorkspaceID: "workspace", Name: "fixture"}).Error; err != nil {
		t.Fatal(err)
	}
	config := Config{CredentialRef: beeftv.CredentialRef, MediaProtocolVersion: beeftv.MediaProtocolVersion, Model: "fixture-" + kind}
	input := Input{Mode: kind, Prompt: "fixture", Metadata: map[string]any{"nodeId": "node"}}
	charge := model.TeamGenerationCharge{ID: "charge", TeamID: "team", MemberID: "member", OperationID: "operation", RequestHash: "fixture", CanvasID: "canvas", NodeID: "node", TaskID: "task", RouteRun: 1, Status: "reserved", Kind: kind, ModelKey: "beeftv::fixture-" + kind}
	if kind == "audio" {
		config.AudioVoice, config.AudioFormat, config.AudioSpeed, config.AudioPitch, config.AudioVolume = "fixture-voice", "mp3", "1", "0", "1"
		input.Metadata["audioOperation"] = "synthesize"
		charge.AudioVoice, charge.AudioFormat, charge.AudioSpeed, charge.AudioPitch, charge.AudioVolume, charge.TextCharacters = "fixture-voice", "mp3", "1", "0", "1", 7
	} else {
		config.Size, config.VideoSeconds, config.VQuality, config.VideoGenerateAudio, config.Count = "16:9", "5", "720", "false", "1"
		charge.Resolution, charge.AspectRatio, charge.DurationMs = "720p", "16:9", 5000
	}
	if withReference {
		input.ReferenceAudios = []Media{{ID: "ref-node", StorageKey: "resource:ref", MimeType: "audio/wav"}}
		charge.MediaReferenceSnapshot = (model.TeamMediaReferences{Audios: []model.TeamMediaReference{{StorageKey: "resource:ref"}}}).Snapshot()
		if err := db.Create(&model.Resource{ID: "ref", UserID: "team", Kind: "audio", Status: model.ResourceStatusReady, MimeType: "audio/wav"}).Error; err != nil {
			t.Fatal(err)
		}
	}
	input.Config = config
	raw, err := json.Marshal(input)
	if err != nil {
		t.Fatal(err)
	}
	task := model.Task{ID: "task", UserID: "team", ProjectID: "canvas", Type: "canvas_" + kind, Prompt: input.Prompt, Status: model.TaskStatusRunning, RouteRun: 1, InputJSON: string(raw)}
	if err := db.Create(&task).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	return wireRegressionFixture{db: db, guard: NewTeamPricingGuard(repository.New(db)), input: input, kind: kind}
}

type wireRegressionUpstream struct {
	server    *httptest.Server
	mu        sync.Mutex
	calls     []string
	submitted beeftv.MediaRequest
}

func newWireRegressionUpstream(t *testing.T, kind string) *wireRegressionUpstream {
	t.Helper()
	fake := &wireRegressionUpstream{}
	fake.server = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		fake.mu.Lock()
		fake.calls = append(fake.calls, r.Method+" "+r.URL.Path)
		fake.mu.Unlock()
		switch {
		case r.Method == http.MethodGet && r.URL.Path == "/v1/models":
			w.Header().Set(beeftv.MediaProtocolHeader, beeftv.MediaProtocolVersion)
			capability := beeftv.MediaCapability{Operations: []string{"synthesize"}, Options: []string{"voice", "speed", "pitch", "volume", "instructions"}, ReferenceKinds: []string{"audio"}, MaxOutputs: 1}
			_ = json.NewEncoder(w).Encode(map[string]any{"media_protocol": beeftv.MediaDiscovery{Version: beeftv.MediaProtocolVersion, SupportedMediaTypes: []string{kind}, TaskSubmitURL: "/v1/media/tasks", TaskQueryURLTemplate: "/v1/media/tasks/{task_ref}", UploadsURL: "/v1/media/uploads"}, "data": []any{map[string]any{"id": "fixture-audio", "media_capabilities_version": "fixture", "media_capabilities": map[string]any{"audio": capability}}}})
		case r.Method == http.MethodPost && r.URL.Path == "/v1/media/tasks":
			var request beeftv.MediaRequest
			if err := json.NewDecoder(r.Body).Decode(&request); err != nil {
				t.Error(err)
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			fake.mu.Lock()
			fake.submitted = request
			fake.mu.Unlock()
			_ = json.NewEncoder(w).Encode(beeftv.MediaTask{TaskRef: request.TaskRef, MediaType: kind, Status: "failed", Error: &beeftv.MediaTaskError{Message: "synthetic failure"}})
		case r.Method == http.MethodGet && r.URL.Path == "/v1/media/tasks/original":
			_ = json.NewEncoder(w).Encode(beeftv.MediaTask{TaskRef: "original", MediaType: kind, Status: "failed", Error: &beeftv.MediaTaskError{Message: "synthetic failure"}})
		default:
			w.WriteHeader(http.StatusBadRequest)
		}
	}))
	t.Cleanup(fake.server.Close)
	return fake
}

func (f *wireRegressionUpstream) snapshot() ([]string, beeftv.MediaRequest) {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]string(nil), f.calls...), f.submitted
}

func runWireRegression(t *testing.T, fixture wireRegressionFixture, fake *wireRegressionUpstream, fence *wireRegressionFence, personal bool) (error, *wireRegressionResources) {
	t.Helper()
	resource := &wireRegressionResources{}
	userID, taskID := "team", "task"
	if personal {
		userID, taskID = "personal", "personal-task"
	}
	runtime := Runtime{TeamPricing: fixture.guard, Resources: resource, ManagedMedia: fence, Call: CallMeta{UserID: userID, TaskID: taskID, RequestKind: "create"}, Endpoints: Endpoints{BeefTVVideoBaseURL: fake.server.URL}}
	base, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	ctx := WithSubmissionKey(WithRuntime(base, runtime), "original")
	client := managedMediaClient(ctx, fixture.input.Config)
	client.BaseURL = fake.server.URL
	client.AllowHTTPTest = true
	client.Poll = func(context.Context) error { return errors.New("unexpected polling") }
	if fixture.kind == "audio" {
		_, err := runManagedAudioTask(ctx, client, fixture.input)
		return err, resource
	}
	_, err := runManagedVideoTask(ctx, client, fixture.input)
	return err, resource
}

func TestTeamManagedWireRejectsChangedBodyAndRecoversOriginal(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	for _, kind := range []string{"audio", "video"} {
		t.Run(kind, func(t *testing.T) {
			fixture := newWireRegressionFixture(t, kind, false)
			fake := newWireRegressionUpstream(t, kind)
			fence := &wireRegressionFence{mutate: true}
			err, resources := runWireRegression(t, fixture, fake, fence, false)
			calls, _ := fake.snapshot()
			var unknown SubmissionUnknownError
			if !errors.As(err, &unknown) || !errors.Is(err, errTeamPricingMismatch) || !fence.sent || fence.begins != 1 || fence.original.Input.Prompt != "fixture changed" || resources.opens != 0 || len(calls) != 1 || calls[0] != "GET /v1/models" {
				t.Fatalf("changed body was not held: err=%v sent=%t begins=%d opens=%d calls=%v", err, fence.sent, fence.begins, resources.opens, calls)
			}
			if err := fixture.db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Update("status", "settled").Error; err != nil {
				t.Fatal(err)
			}
			fixture.input.Prompt = "changed after send"
			fixture.input.ReferenceAudios = []Media{{StorageKey: "resource:missing"}}
			err, resources = runWireRegression(t, fixture, fake, fence, false)
			calls, _ = fake.snapshot()
			var failed *beeftv.MediaTaskError
			if !errors.As(err, &failed) || fence.begins != 1 || resources.opens != 0 || len(calls) != 2 || calls[1] != "GET /v1/media/tasks/original" {
				t.Fatalf("recovery changed identity or sent again: err=%v begins=%d opens=%d calls=%v", err, fence.begins, resources.opens, calls)
			}
		})
	}
}

func TestTeamManagedWireFrozenRecordBlocksReferenceUpload(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	for _, kind := range []string{"audio", "video"} {
		t.Run(kind, func(t *testing.T) {
			fixture := newWireRegressionFixture(t, kind, true)
			if err := fixture.db.Create(&model.ImageSubmission{AttemptID: "prior", TaskID: "task", UserID: "team", RequestCipher: "synthetic-frozen-record"}).Error; err != nil {
				t.Fatal(err)
			}
			fake := newWireRegressionUpstream(t, kind)
			fence := &wireRegressionFence{}
			err, resources := runWireRegression(t, fixture, fake, fence, false)
			calls, _ := fake.snapshot()
			var unknown SubmissionUnknownError
			if !errors.As(err, &unknown) || !errors.Is(err, errTeamPricingMismatch) || fence.sent || fence.begins != 0 || resources.opens != 0 || len(calls) != 0 {
				t.Fatalf("frozen record did not prevent upload: err=%v sent=%t begins=%d opens=%d calls=%v", err, fence.sent, fence.begins, resources.opens, calls)
			}
		})
	}
}

func TestTeamManagedWireDoesNotLimitPersonalRequests(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	for _, kind := range []string{"audio", "video"} {
		t.Run(kind, func(t *testing.T) {
			fixture := newWireRegressionFixture(t, kind, false)
			if err := fixture.db.Create(&model.ImageSubmission{AttemptID: "personal-prior", TaskID: "personal-task", UserID: "personal", RequestCipher: "synthetic-frozen-record"}).Error; err != nil {
				t.Fatal(err)
			}
			if kind == "audio" {
				fixture.input.Config.AudioInstructions = "personal instruction"
			} else {
				fixture.input.Config.VideoWatermark = "true"
			}
			fake := newWireRegressionUpstream(t, kind)
			fence := &wireRegressionFence{}
			err, _ := runWireRegression(t, fixture, fake, fence, true)
			calls, sent := fake.snapshot()
			var failed *beeftv.MediaTaskError
			if !errors.As(err, &failed) || !fence.sent || fence.begins != 1 || len(calls) != 2 || calls[0] != "GET /v1/models" || calls[1] != "POST /v1/media/tasks" || sent.TaskRef != "original" || sent.MediaType != kind {
				t.Fatalf("personal request blocked: err=%v sent=%t calls=%v", err, fence.sent, calls)
			}
			if kind == "audio" && sent.Options["instructions"] != "personal instruction" {
				t.Fatal("personal audio instruction lost")
			}
			if kind == "video" && sent.Options["watermark"] != true {
				t.Fatal("personal video watermark lost")
			}
		})
	}
}
