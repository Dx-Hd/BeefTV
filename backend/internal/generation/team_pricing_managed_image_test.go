package generation

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"image"
	"image/color"
	"image/jpeg"
	"image/png"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

type managedImageFixtureResources struct {
	ResourcePort
	data   map[string][]byte
	opens  map[string]int
	change map[string][]byte
	owner  string
}

type managedImageTestFence struct{ sent bool }

func (f *managedImageTestFence) Sent(context.Context) (bool, error) { return f.sent, nil }
func (f *managedImageTestFence) Begin(*http.Request) (bool, error) {
	previous := f.sent
	f.sent = true
	return previous, nil
}

type managedImageFrozenWireFence struct {
	managedImageTestFence
	body []byte
}

func (f *managedImageFrozenWireFence) Begin(request *http.Request) (bool, error) {
	f.sent = true
	request.Body = io.NopCloser(bytes.NewReader(f.body))
	request.ContentLength = int64(len(f.body))
	return false, nil
}

func (r *managedImageFixtureResources) Open(userID, id string) (ResourceInfo, io.ReadCloser, error) {
	r.opens[id]++
	data, ok := r.data[id]
	if !ok {
		return ResourceInfo{}, nil, errors.New("fixture resource missing")
	}
	if replacement, exists := r.change[id]; exists && r.opens[id] > 1 {
		data = replacement
	}
	return ResourceInfo{ID: id, UserID: r.owner, Kind: "image", Status: "ready", MimeType: "image/png", Size: int64(len(data))}, io.NopCloser(bytes.NewReader(data)), nil
}

type managedImagePricingTestFixture struct {
	db        *gorm.DB
	guard     *TeamPricingGuard
	ctx       context.Context
	config    Config
	input     Input
	request   beeftv.MediaRequest
	refs      []beeftv.LocalMediaReference
	resources *managedImageFixtureResources
}

func fixturePNG(t *testing.T, width, height int) []byte {
	t.Helper()
	var result bytes.Buffer
	img := image.NewRGBA(image.Rect(0, 0, width, height))
	img.Set(0, 0, color.RGBA{R: 200, G: 30, A: 255})
	if err := png.Encode(&result, img); err != nil {
		t.Fatal(err)
	}
	return result.Bytes()
}

func managedImagePricingFixture(t *testing.T) managedImagePricingTestFixture {
	t.Helper()
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "fixture.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := db.AutoMigrate(&model.Team{}, &model.TeamGenerationCharge{}, &model.Task{}, &model.Resource{}, &model.ImageSubmission{}); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Team{ID: "team", WorkspaceID: "owner", Name: "fixture"}).Error; err != nil {
		t.Fatal(err)
	}
	resources := &managedImageFixtureResources{
		data:  map[string][]byte{"first": fixturePNG(t, 3, 2), "second": fixturePNG(t, 2, 3), "mask": fixturePNG(t, 3, 2)},
		opens: map[string]int{}, change: map[string][]byte{}, owner: "team",
	}
	for _, id := range []string{"first", "second", "mask"} {
		if err := db.Create(&model.Resource{ID: id, UserID: "team", Kind: "image", Status: model.ResourceStatusReady, MimeType: "image/png"}).Error; err != nil {
			t.Fatal(err)
		}
	}
	config := Config{CredentialRef: beeftv.CredentialRef, MediaProtocolVersion: beeftv.MediaProtocolVersion, Model: "fixture-image", Size: "1024x1024", Quality: "medium", Count: "1", TransparentBackground: "true"}
	input := Input{Mode: "image", Prompt: "synthetic scene", Config: config, Metadata: map[string]interface{}{"nodeId": "node", "source": "fixture"},
		ReferenceImages: []Media{{StorageKey: "resource:first", MimeType: "image/png"}, {StorageKey: "resource:second", MimeType: "image/png"}},
		Mask:            &Media{StorageKey: "resource:mask", MimeType: "image/png"}}
	raw, err := json.Marshal(input)
	if err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Task{ID: "task", UserID: "team", ProjectID: "canvas", Type: "canvas_image", Prompt: input.Prompt, Status: model.TaskStatusRunning, RouteRun: 1, InputJSON: string(raw)}).Error; err != nil {
		t.Fatal(err)
	}
	snapshot := model.TeamMediaReferences{Images: []model.TeamMediaReference{{StorageKey: "resource:first"}, {StorageKey: "resource:second"}}, Mask: &model.TeamMediaReference{StorageKey: "resource:mask"}}
	charge := model.TeamGenerationCharge{ID: "charge", TeamID: "team", MemberID: "member", OperationID: "op", TaskID: "task", CanvasID: "canvas", NodeID: "node", RouteRun: 1, Status: "reserved", Kind: "image", ModelKey: "beeftv::fixture-image", Resolution: "1024x1024", Quality: "medium", Points: 9, HasMask: true, TransparentBackground: true,
		ImageReferenceSnapshot: model.TeamImageReferenceSnapshot([]string{"resource:first", "resource:second"}), MediaReferenceSnapshot: snapshot.Snapshot()}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	guard := NewTeamPricingGuard(repository.New(db))
	ctx := WithSubmissionKey(WithRuntime(context.Background(), Runtime{TeamPricing: guard, Resources: resources, Call: CallMeta{UserID: "team", TaskID: "task", RequestKind: "create"}}), "original")
	request := beeftv.MediaRequest{TaskRef: "original", MediaType: "image", Model: "fixture-image", Operation: "edit", Options: map[string]any{"size": "1024x1024", "quality": "medium", "n": 1, "background": "transparent", "output_format": "png"}}
	request.Input.Prompt = input.Prompt
	refs := []beeftv.LocalMediaReference{managedReference(input.ReferenceImages[0], "reference"), managedReference(input.ReferenceImages[1], "reference"), managedReference(*input.Mask, "mask")}
	return managedImagePricingTestFixture{db: db, guard: guard, ctx: ctx, config: config, input: input, request: request, refs: refs, resources: resources}
}

func requireManagedImageMismatch(t *testing.T, err error) {
	t.Helper()
	if !errors.Is(err, errTeamPricingMismatch) {
		t.Fatalf("expected pricing mismatch, got %v", err)
	}
}

func TestTeamManagedImagePricingGuardRejectsChangedRequests(t *testing.T) {
	f := managedImagePricingFixture(t)
	if err := f.guard.checkManagedImage(f.ctx, f.config, f.request, f.refs); err != nil {
		t.Fatalf("matching priced image blocked: %v", err)
	}
	for name, mutate := range map[string]func(*beeftv.MediaRequest){
		"model":                func(r *beeftv.MediaRequest) { r.Model = "other" },
		"prompt":               func(r *beeftv.MediaRequest) { r.Input.Prompt = "other" },
		"identity":             func(r *beeftv.MediaRequest) { r.TaskRef = "other" },
		"media type":           func(r *beeftv.MediaRequest) { r.MediaType = "video" },
		"operation":            func(r *beeftv.MediaRequest) { r.Operation = "generate" },
		"size":                 func(r *beeftv.MediaRequest) { r.Options["size"] = "512x512" },
		"quality":              func(r *beeftv.MediaRequest) { r.Options["quality"] = "high" },
		"missing count":        func(r *beeftv.MediaRequest) { delete(r.Options, "n") },
		"multiple outputs":     func(r *beeftv.MediaRequest) { r.Options["n"] = 2 },
		"missing transparency": func(r *beeftv.MediaRequest) { delete(r.Options, "background") },
		"wrong transparency":   func(r *beeftv.MediaRequest) { r.Options["background"] = "opaque" },
		"wrong format":         func(r *beeftv.MediaRequest) { r.Options["output_format"] = "jpeg" },
		"watermark":            func(r *beeftv.MediaRequest) { r.Options["watermark"] = false },
		"layers":               func(r *beeftv.MediaRequest) { r.Options["layer_decomposition"] = true },
		"sequential":           func(r *beeftv.MediaRequest) { r.Options["sequential_image_generation"] = "auto" },
		"optimization":         func(r *beeftv.MediaRequest) { r.Options["optimize_prompt_options"] = map[string]any{"mode": "fast"} },
		"unknown option":       func(r *beeftv.MediaRequest) { r.Options["seed"] = 1 },
		"remote request reference": func(r *beeftv.MediaRequest) {
			r.Input.References = []beeftv.MediaReference{{Kind: "image", Role: "reference", URL: "https://fixture.invalid/image"}}
		},
	} {
		t.Run(name, func(t *testing.T) {
			request := f.request
			request.Options = make(map[string]any, len(f.request.Options))
			for key, value := range f.request.Options {
				request.Options[key] = value
			}
			mutate(&request)
			requireManagedImageMismatch(t, f.guard.checkManagedImage(f.ctx, f.config, request, f.refs))
		})
	}
	for name, mutate := range map[string]func(*Config){
		"model":                func(c *Config) { c.Model = "other" },
		"size":                 func(c *Config) { c.Size = "512x512" },
		"quality":              func(c *Config) { c.Quality = "high" },
		"count":                func(c *Config) { c.Count = "2" },
		"transparency":         func(c *Config) { c.TransparentBackground = "false" },
		"invalid transparency": func(c *Config) { c.TransparentBackground = "yes" },
		"system prompt":        func(c *Config) { c.SystemPrompt = "other" },
		"layer setting":        func(c *Config) { c.SeedreamMode = "layers" },
		"sequential setting":   func(c *Config) { c.SeedreamMaxImages = "2" },
		"optimization setting": func(c *Config) { c.SeedreamOptimize = "fast" },
		"watermark setting":    func(c *Config) { c.SeedreamWatermark = "false" },
		"format setting":       func(c *Config) { c.SeedreamOutputFormat = "jpeg" },
		"unpriced png setting": func(c *Config) { c.SeedreamOutputFormat = "png" },
	} {
		t.Run("config "+name, func(t *testing.T) {
			config := f.config
			mutate(&config)
			requireManagedImageMismatch(t, f.guard.checkManagedImage(f.ctx, config, f.request, f.refs))
		})
	}
}

func TestTeamManagedImagePricingGuardRejectsReferenceChanges(t *testing.T) {
	f := managedImagePricingFixture(t)
	for name, mutate := range map[string]func([]beeftv.LocalMediaReference) []beeftv.LocalMediaReference{
		"missing": func(refs []beeftv.LocalMediaReference) []beeftv.LocalMediaReference { return refs[:2] },
		"extra":   func(refs []beeftv.LocalMediaReference) []beeftv.LocalMediaReference { return append(refs, refs[0]) },
		"reordered": func(refs []beeftv.LocalMediaReference) []beeftv.LocalMediaReference {
			refs[0], refs[1] = refs[1], refs[0]
			return refs
		},
		"wrong role": func(refs []beeftv.LocalMediaReference) []beeftv.LocalMediaReference {
			refs[2].Role = "reference"
			return refs
		},
		"wrong kind": func(refs []beeftv.LocalMediaReference) []beeftv.LocalMediaReference {
			refs[0].Kind = "video"
			return refs
		},
		"wrong resource": func(refs []beeftv.LocalMediaReference) []beeftv.LocalMediaReference {
			refs[2].StorageKey = "resource:other"
			return refs
		},
		"inline bytes": func(refs []beeftv.LocalMediaReference) []beeftv.LocalMediaReference {
			refs[0].DataURL = "data:image/png;base64,AA=="
			return refs
		},
		"remote url": func(refs []beeftv.LocalMediaReference) []beeftv.LocalMediaReference {
			refs[0].URL = "https://fixture.invalid/image"
			return refs
		},
		"wrong mime": func(refs []beeftv.LocalMediaReference) []beeftv.LocalMediaReference {
			refs[2].MIME = "image/jpeg"
			return refs
		},
	} {
		t.Run(name, func(t *testing.T) {
			refs := mutate(append([]beeftv.LocalMediaReference(nil), f.refs...))
			requireManagedImageMismatch(t, f.guard.checkManagedImage(f.ctx, f.config, f.request, refs))
		})
	}
	for name, change := range map[string]func(*managedImagePricingTestFixture){
		"foreign resource": func(f *managedImagePricingTestFixture) {
			f.db.Model(&model.Resource{}).Where("id = ?", "first").Update("user_id", "other")
		},
		"unready resource": func(f *managedImagePricingTestFixture) {
			f.db.Model(&model.Resource{}).Where("id = ?", "first").Update("status", "failed")
		},
		"foreign port": func(f *managedImagePricingTestFixture) { f.resources.owner = "other" },
		"missing snapshot": func(f *managedImagePricingTestFixture) {
			f.db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Update("media_reference_snapshot", "")
		},
		"wrong image snapshot": func(f *managedImagePricingTestFixture) {
			f.db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Update("image_reference_key", model.TeamImageReferenceSnapshot([]string{"resource:second", "resource:first"}))
		},
		"rejected charge": func(f *managedImagePricingTestFixture) {
			f.db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Update("status", "refunded")
		},
		"wrong task run": func(f *managedImagePricingTestFixture) {
			f.db.Model(&model.Task{}).Where("id = ?", "task").Update("route_run", 2)
		},
		"wrong task canvas": func(f *managedImagePricingTestFixture) {
			f.db.Model(&model.Task{}).Where("id = ?", "task").Update("project_id", "other")
		},
		"wrong task prompt": func(f *managedImagePricingTestFixture) {
			f.db.Model(&model.Task{}).Where("id = ?", "task").Update("prompt", "other")
		},
		"opaque frozen request": func(f *managedImagePricingTestFixture) {
			f.db.Create(&model.ImageSubmission{AttemptID: "old-attempt", TaskID: "task", UserID: "team", RequestCipher: "fixture"})
		},
		"cancelled task": func(f *managedImagePricingTestFixture) {
			f.db.Model(&model.Task{}).Where("id = ?", "task").Update("status", model.TaskStatusCancelled)
		},
	} {
		t.Run(name, func(t *testing.T) {
			f := managedImagePricingFixture(t)
			change(&f)
			requireManagedImageMismatch(t, f.guard.checkManagedImage(f.ctx, f.config, f.request, f.refs))
		})
	}
}

func TestTeamManagedImageMaskUsesRealPNGAndSourceDimensions(t *testing.T) {
	for _, name := range []string{"not png", "truncated png", "jpeg labeled png", "different dimensions", "invalid source"} {
		t.Run(name, func(t *testing.T) {
			f := managedImagePricingFixture(t)
			switch name {
			case "not png":
				f.resources.data["mask"] = []byte("fixture")
			case "truncated png":
				f.resources.data["mask"] = f.resources.data["mask"][:30]
			case "jpeg labeled png":
				var encoded bytes.Buffer
				if err := jpeg.Encode(&encoded, image.NewRGBA(image.Rect(0, 0, 3, 2)), nil); err != nil {
					t.Fatal(err)
				}
				f.resources.data["mask"] = encoded.Bytes()
			case "different dimensions":
				f.resources.data["mask"] = fixturePNG(t, 2, 3)
			case "invalid source":
				f.resources.data["first"] = []byte("invalid")
			}
			requireManagedImageMismatch(t, f.guard.checkManagedImage(f.ctx, f.config, f.request, f.refs))
		})
	}
}

func TestTeamManagedImagePersistedInputMustMatch(t *testing.T) {
	for name, change := range map[string]func(*Input){
		"prompt":     func(input *Input) { input.Prompt = "other" },
		"model":      func(input *Input) { input.Config.Model = "other" },
		"protocol":   func(input *Input) { input.Config.MediaProtocolVersion = "other" },
		"size":       func(input *Input) { input.Config.Size = "512x512" },
		"quality":    func(input *Input) { input.Config.Quality = "high" },
		"count":      func(input *Input) { input.Config.Count = "2" },
		"background": func(input *Input) { input.Config.TransparentBackground = "false" },
		"node":       func(input *Input) { input.Metadata["nodeId"] = "other" },
		"reference order": func(input *Input) {
			input.ReferenceImages[0], input.ReferenceImages[1] = input.ReferenceImages[1], input.ReferenceImages[0]
		},
		"reference inline": func(input *Input) { input.ReferenceImages[0].DataURL = "data:image/png;base64,AA==" },
		"mask":             func(input *Input) { input.Mask = &Media{StorageKey: "resource:first", MimeType: "image/png"} },
		"unpriced option":  func(input *Input) { input.Config.SeedreamOptimize = "fast" },
		"video reference":  func(input *Input) { input.ReferenceVideos = []Media{{StorageKey: "resource:video"}} },
	} {
		t.Run(name, func(t *testing.T) {
			f := managedImagePricingFixture(t)
			change(&f.input)
			raw, err := json.Marshal(f.input)
			if err != nil {
				t.Fatal(err)
			}
			if err := f.db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", string(raw)).Error; err != nil {
				t.Fatal(err)
			}
			requireManagedImageMismatch(t, f.guard.checkManagedImage(f.ctx, f.config, f.request, f.refs))
		})
	}
}

func TestTeamManagedImagePersonalAndTextOnly(t *testing.T) {
	f := managedImagePricingFixture(t)
	personal := WithRuntime(context.Background(), Runtime{TeamPricing: f.guard, Call: CallMeta{UserID: "personal", TaskID: "personal-task"}})
	if err := f.guard.checkManagedImage(personal, Config{}, beeftv.MediaRequest{}, nil); err != nil {
		t.Fatalf("personal request blocked: %v", err)
	}
	f.input.ReferenceImages, f.input.Mask = nil, nil
	f.input.Config.TransparentBackground = "false"
	f.config.TransparentBackground = "false"
	raw, _ := json.Marshal(f.input)
	if err := f.db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", string(raw)).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Updates(map[string]any{"has_mask": false, "transparent_background": false, "image_reference_key": "", "media_reference_snapshot": ""}).Error; err != nil {
		t.Fatal(err)
	}
	f.request.Operation = "generate"
	delete(f.request.Options, "background")
	delete(f.request.Options, "output_format")
	if err := f.guard.checkManagedImage(f.ctx, f.config, f.request, nil); err != nil {
		t.Fatalf("priced text-only image blocked: %v", err)
	}
	f.request.Options["output_format"] = "png"
	requireManagedImageMismatch(t, f.guard.checkManagedImage(f.ctx, f.config, f.request, nil))
}

func TestTeamManagedImageTransparentGenerationWithoutMask(t *testing.T) {
	for _, count := range []int{0, 1, 2} {
		t.Run(fmt.Sprintf("references-%d", count), func(t *testing.T) {
			f := managedImagePricingFixture(t)
			f.input.ReferenceImages = f.input.ReferenceImages[:count]
			f.input.Mask = nil
			keys := make([]string, 0, count)
			var snapshot model.TeamMediaReferences
			for _, item := range f.input.ReferenceImages {
				keys = append(keys, item.StorageKey)
				snapshot.Images = append(snapshot.Images, model.TeamMediaReference{StorageKey: item.StorageKey})
			}
			raw, err := json.Marshal(f.input)
			if err != nil {
				t.Fatal(err)
			}
			if err := f.db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", string(raw)).Error; err != nil {
				t.Fatal(err)
			}
			if err := f.db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Updates(map[string]any{"has_mask": false, "image_reference_key": model.TeamImageReferenceSnapshot(keys), "media_reference_snapshot": snapshot.Snapshot()}).Error; err != nil {
				t.Fatal(err)
			}
			if count == 0 {
				f.request.Operation = "generate"
			}
			if err := f.guard.checkManagedImage(f.ctx, f.config, f.request, f.refs[:count]); err != nil {
				t.Fatalf("priced transparent generation was blocked: %v", err)
			}
		})
	}
}

func TestTeamManagedImagePreservesPromptWhitespace(t *testing.T) {
	f := managedImagePricingFixture(t)
	f.input.Prompt = "  synthetic scene\n"
	raw, err := json.Marshal(f.input)
	if err != nil {
		t.Fatal(err)
	}
	if err := f.db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", string(raw)).Error; err != nil {
		t.Fatal(err)
	}
	f.request.Input.Prompt = f.input.Prompt
	if err := f.guard.checkManagedImage(f.ctx, f.config, f.request, f.refs); err != nil {
		t.Fatalf("stored prompt whitespace changed pricing validation: %v", err)
	}
}

func TestTeamManagedImageGuardStopsBeforeUpstreamAndSentTaskOnlyQueries(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	f := managedImagePricingFixture(t)
	var calls []string
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls = append(calls, r.Method+" "+r.URL.Path)
		if r.Method != http.MethodGet || r.URL.Path != "/v1/media/tasks/original" {
			t.Errorf("unexpected fake upstream request: %s %s", r.Method, r.URL.Path)
			w.WriteHeader(500)
			return
		}
		_ = json.NewEncoder(w).Encode(beeftv.MediaTask{TaskRef: "original", MediaType: "image", Status: "failed", Error: &beeftv.MediaTaskError{Message: "fixture failure"}})
	}))
	defer server.Close()
	fence := &managedImageTestFence{}
	runtime := Runtime{TeamPricing: f.guard, Resources: f.resources, ManagedMedia: fence, Call: CallMeta{UserID: "team", TaskID: "task", RequestKind: "create"}, Endpoints: Endpoints{BeefTVVideoBaseURL: server.URL}}
	base, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	ctx := WithSubmissionKey(WithRuntime(base, runtime), "original")
	input := f.input
	input.Config.BaseURL = server.URL
	input.Prompt = "changed"
	_, err := runManagedImageTask(ctx, input)
	if !errors.Is(err, errTeamPricingMismatch) || len(calls) != 0 || fence.sent {
		t.Fatalf("invalid request reached fake upstream: err=%v calls=%v sent=%v", err, calls, fence.sent)
	}
	if err := f.db.Create(&model.ImageSubmission{AttemptID: "earlier", TaskID: "task", UserID: "team", RequestCipher: "fixture"}).Error; err != nil {
		t.Fatal(err)
	}
	input.Prompt = f.input.Prompt
	input.Config.Count = "99"
	_, err = runManagedImageTask(ctx, input)
	var unknown SubmissionUnknownError
	if !errors.As(err, &unknown) || len(calls) != 0 || fence.sent {
		t.Fatalf("opaque frozen request was not held before upload: err=%v calls=%v sent=%v", err, calls, fence.sent)
	}
	if err := f.db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Update("status", "settled").Error; err != nil {
		t.Fatal(err)
	}
	fence.sent = true
	runtime.Resources = nil
	ctx = WithSubmissionKey(WithRuntime(base, runtime), "original")
	input.Config.Count = "99"
	_, err = runManagedImageTask(ctx, input)
	var failure *beeftv.MediaTaskError
	if !errors.As(err, &failure) || len(calls) != 1 || calls[0] != "GET /v1/media/tasks/original" {
		t.Fatalf("sent task was not queried by original identity: err=%v calls=%v", err, calls)
	}
}

func TestTeamManagedImageChangedBytesAreStoppedBeforeUpload(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	f := managedImagePricingFixture(t)
	f.resources.change["first"] = fixturePNG(t, 4, 4)
	var calls []string
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls = append(calls, r.Method+" "+r.URL.Path)
		if r.Method == http.MethodGet && r.URL.Path == "/v1/models" {
			w.Header().Set(beeftv.MediaProtocolHeader, beeftv.MediaProtocolVersion)
			_ = json.NewEncoder(w).Encode(map[string]any{"media_protocol": beeftv.MediaDiscovery{Version: beeftv.MediaProtocolVersion, SupportedMediaTypes: []string{"image"}, TaskSubmitURL: "/v1/media/tasks", TaskQueryURLTemplate: "/v1/media/tasks/{task_ref}", UploadsURL: "/v1/media/uploads"}})
			return
		}
		t.Errorf("changed bytes reached upload or generation: %s %s", r.Method, r.URL.Path)
		w.WriteHeader(500)
	}))
	defer server.Close()
	fence := &managedImageTestFence{}
	runtime := Runtime{TeamPricing: f.guard, Resources: f.resources, ManagedMedia: fence, Call: CallMeta{UserID: "team", TaskID: "task", RequestKind: "create"}, Endpoints: Endpoints{BeefTVVideoBaseURL: server.URL}}
	base, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	ctx := WithSubmissionKey(WithRuntime(base, runtime), "original")
	f.input.Config.BaseURL = server.URL
	_, err := runManagedImageTask(ctx, f.input)
	if !errors.Is(err, errTeamPricingMismatch) || fence.sent || len(calls) != 1 || !strings.HasSuffix(calls[0], "/v1/models") {
		t.Fatalf("changed reference was not stopped before upload: err=%v calls=%v sent=%v", err, calls, fence.sent)
	}
}

func TestTeamManagedImageRejectsChangedFrozenWireAndOnlyQueriesAfterClaim(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	f := managedImagePricingFixture(t)
	f.input.ReferenceImages, f.input.Mask = nil, nil
	f.input.Config.TransparentBackground = "false"
	raw, _ := json.Marshal(f.input)
	if err := f.db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", string(raw)).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Updates(map[string]any{"has_mask": false, "transparent_background": false, "image_reference_key": "", "media_reference_snapshot": ""}).Error; err != nil {
		t.Fatal(err)
	}
	var calls []string
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls = append(calls, r.Method+" "+r.URL.Path)
		switch {
		case r.Method == http.MethodGet && r.URL.Path == "/v1/models":
			w.Header().Set(beeftv.MediaProtocolHeader, beeftv.MediaProtocolVersion)
			_ = json.NewEncoder(w).Encode(map[string]any{"media_protocol": beeftv.MediaDiscovery{Version: beeftv.MediaProtocolVersion, SupportedMediaTypes: []string{"image"}, TaskSubmitURL: "/v1/media/tasks", TaskQueryURLTemplate: "/v1/media/tasks/{task_ref}", UploadsURL: "/v1/media/uploads"}})
		case r.Method == http.MethodGet && r.URL.Path == "/v1/media/tasks/original":
			_ = json.NewEncoder(w).Encode(beeftv.MediaTask{TaskRef: "original", MediaType: "image", Status: "failed", Error: &beeftv.MediaTaskError{Message: "fixture failure"}})
		default:
			t.Errorf("changed frozen request reached fake upstream: %s %s", r.Method, r.URL.Path)
			w.WriteHeader(500)
		}
	}))
	defer server.Close()
	fence := &managedImageFrozenWireFence{body: []byte(`{"model":"other"}`)}
	runtime := Runtime{TeamPricing: f.guard, Resources: f.resources, ManagedMedia: fence, Call: CallMeta{UserID: "team", TaskID: "task", RequestKind: "create"}, Endpoints: Endpoints{BeefTVVideoBaseURL: server.URL}}
	base, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	ctx := WithSubmissionKey(WithRuntime(base, runtime), "original")
	f.input.Config.BaseURL = server.URL
	_, err := runManagedImageTask(ctx, f.input)
	var unknown SubmissionUnknownError
	if !errors.As(err, &unknown) || !errors.Is(err, errTeamPricingMismatch) || !fence.sent || fmt.Sprint(calls) != "[GET /v1/models]" {
		t.Fatalf("changed frozen request was not blocked: err=%v calls=%v sent=%v", err, calls, fence.sent)
	}
	_, err = runManagedImageTask(ctx, f.input)
	var failure *beeftv.MediaTaskError
	if !errors.As(err, &failure) || fmt.Sprint(calls) != "[GET /v1/models GET /v1/media/tasks/original]" {
		t.Fatalf("claimed request was not queried by original identity: err=%v calls=%v", err, calls)
	}
}

func TestTeamManagedImageMatchingRequestReachesFakeUpstream(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	f := managedImagePricingFixture(t)
	f.input.ReferenceImages, f.input.Mask = nil, nil
	f.input.Config.TransparentBackground = "false"
	raw, _ := json.Marshal(f.input)
	if err := f.db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", string(raw)).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Updates(map[string]any{"has_mask": false, "transparent_background": false, "image_reference_key": "", "media_reference_snapshot": ""}).Error; err != nil {
		t.Fatal(err)
	}
	var calls []string
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls = append(calls, r.Method+" "+r.URL.Path)
		switch {
		case r.Method == http.MethodGet && r.URL.Path == "/v1/models":
			w.Header().Set(beeftv.MediaProtocolHeader, beeftv.MediaProtocolVersion)
			_ = json.NewEncoder(w).Encode(map[string]any{"media_protocol": beeftv.MediaDiscovery{Version: beeftv.MediaProtocolVersion, SupportedMediaTypes: []string{"image"}, TaskSubmitURL: "/v1/media/tasks", TaskQueryURLTemplate: "/v1/media/tasks/{task_ref}", UploadsURL: "/v1/media/uploads"}})
		case r.Method == http.MethodPost && r.URL.Path == "/v1/media/tasks":
			var request beeftv.MediaRequest
			if err := json.NewDecoder(r.Body).Decode(&request); err != nil {
				t.Error(err)
			}
			if request.TaskRef != "original" || request.Model != "fixture-image" || request.Operation != "generate" || request.Input.Prompt != "synthetic scene" || request.Options["n"] != float64(1) || r.Header.Get("Idempotency-Key") != "original" {
				t.Error("fake upstream received incorrect priced request")
			}
			_ = json.NewEncoder(w).Encode(beeftv.MediaTask{TaskRef: "original", MediaType: "image", Status: "failed", Error: &beeftv.MediaTaskError{Message: "fixture failure"}})
		default:
			t.Errorf("unexpected fake upstream request: %s %s", r.Method, r.URL.Path)
			w.WriteHeader(500)
		}
	}))
	defer server.Close()
	fence := &managedImageTestFence{}
	runtime := Runtime{TeamPricing: f.guard, Resources: f.resources, ManagedMedia: fence, Call: CallMeta{UserID: "team", TaskID: "task", RequestKind: "create"}, Endpoints: Endpoints{BeefTVVideoBaseURL: server.URL}}
	base, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	ctx := WithSubmissionKey(WithRuntime(base, runtime), "original")
	f.input.Config.BaseURL = server.URL
	_, err := runManagedImageTask(ctx, f.input)
	var failure *beeftv.MediaTaskError
	if !errors.As(err, &failure) || !fence.sent || fmt.Sprint(calls) != "[GET /v1/models POST /v1/media/tasks]" {
		t.Fatalf("matching request did not reach fake upstream: err=%v calls=%v sent=%v", err, calls, fence.sent)
	}
}

func TestTeamManagedImageOwnedReferencesReachFakeUpstreamInOrder(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	f := managedImagePricingFixture(t)
	var server *httptest.Server
	tickets := map[string]beeftv.UploadRequest{}
	uploads := map[string][]byte{}
	var submitted beeftv.MediaRequest
	server = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.Method == http.MethodGet && r.URL.Path == "/v1/models":
			w.Header().Set(beeftv.MediaProtocolHeader, beeftv.MediaProtocolVersion)
			_ = json.NewEncoder(w).Encode(map[string]any{"media_protocol": beeftv.MediaDiscovery{Version: beeftv.MediaProtocolVersion, SupportedMediaTypes: []string{"image"}, TaskSubmitURL: "/v1/media/tasks", TaskQueryURLTemplate: "/v1/media/tasks/{task_ref}", UploadsURL: "/v1/media/uploads"}})
		case r.Method == http.MethodPost && r.URL.Path == "/v1/media/uploads":
			var upload beeftv.UploadRequest
			if err := json.NewDecoder(r.Body).Decode(&upload); err != nil {
				t.Error(err)
			}
			ticket := fmt.Sprintf("ticket-%d", len(tickets)+1)
			tickets[ticket] = upload
			_ = json.NewEncoder(w).Encode(beeftv.UploadSession{Ticket: ticket, UploadURL: server.URL + "/put/" + ticket, UploadMethod: "PUT"})
		case r.Method == http.MethodPut && strings.HasPrefix(r.URL.Path, "/put/"):
			ticket := strings.TrimPrefix(r.URL.Path, "/put/")
			data, err := io.ReadAll(r.Body)
			if err != nil {
				t.Error(err)
			}
			uploads[ticket] = data
		case r.Method == http.MethodPost && r.URL.Path == "/v1/media/uploads/complete":
			var body struct {
				Ticket string `json:"ticket"`
			}
			if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
				t.Error(err)
			}
			upload := tickets[body.Ticket]
			_ = json.NewEncoder(w).Encode(beeftv.UploadedMedia{URL: server.URL + "/result/" + body.Ticket, Kind: upload.Kind, Mime: upload.Mime, Bytes: upload.Bytes, SHA256: upload.SHA256})
		case r.Method == http.MethodPost && r.URL.Path == "/v1/media/tasks":
			if err := json.NewDecoder(r.Body).Decode(&submitted); err != nil {
				t.Error(err)
			}
			_ = json.NewEncoder(w).Encode(beeftv.MediaTask{TaskRef: "original", MediaType: "image", Status: "failed", Error: &beeftv.MediaTaskError{Message: "fixture failure"}})
		default:
			t.Errorf("unexpected fake upstream request: %s %s", r.Method, r.URL.Path)
			w.WriteHeader(500)
		}
	}))
	defer server.Close()
	fence := &managedImageTestFence{}
	runtime := Runtime{TeamPricing: f.guard, Resources: f.resources, ManagedMedia: fence, Call: CallMeta{UserID: "team", TaskID: "task", RequestKind: "create"}, Endpoints: Endpoints{BeefTVVideoBaseURL: server.URL}}
	base, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	ctx := WithSubmissionKey(WithRuntime(base, runtime), "original")
	f.input.Config.BaseURL = server.URL
	_, err := runManagedImageTask(ctx, f.input)
	var failure *beeftv.MediaTaskError
	if !errors.As(err, &failure) || !fence.sent || len(tickets) != 3 || len(uploads) != 3 {
		t.Fatalf("priced edit failed: err=%v tickets=%d uploads=%d sent=%v", err, len(tickets), len(uploads), fence.sent)
	}
	for index, id := range []string{"first", "second", "mask"} {
		ticket := fmt.Sprintf("ticket-%d", index+1)
		if !bytes.Equal(uploads[ticket], f.resources.data[id]) {
			t.Fatalf("uploaded bytes differ for %s", id)
		}
	}
	if submitted.Operation != "edit" || len(submitted.Input.References) != 3 {
		t.Fatal("priced edit omitted references")
	}
	for index, role := range []string{"reference", "reference", "mask"} {
		ref := submitted.Input.References[index]
		if ref.Kind != "image" || ref.Role != role || ref.URL != fmt.Sprintf("%s/result/ticket-%d", server.URL, index+1) {
			t.Fatalf("reference %d was changed or reordered", index)
		}
	}
}

func TestTeamManagedWorkflowReferenceRecheckedBeforeSubmit(t *testing.T) {
	for _, change := range []string{"none", "bytes", "metadata", "foreign"} {
		t.Run(change, func(t *testing.T) {
			f := managedImagePricingFixture(t)
			if err := f.db.AutoMigrate(&model.TeamCanvasWorkflowRun{}, &model.TeamCanvasWorkflowRunStep{}, &model.RouteAttempt{}, &model.ApiCallLog{}); err != nil {
				t.Fatal(err)
			}
			f.input.ReferenceImages = f.input.ReferenceImages[:1]
			f.input.Mask = nil
			f.refs = f.refs[:1]
			raw, err := json.Marshal(f.input)
			if err != nil {
				t.Fatal(err)
			}
			if err := f.db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", string(raw)).Error; err != nil {
				t.Fatal(err)
			}
			references := model.TeamMediaReferences{Images: []model.TeamMediaReference{{StorageKey: "resource:first"}}}
			operation := "team-workflow-chain:fixture"
			if err := f.db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Updates(map[string]any{"operation_id": operation, "has_mask": false, "image_reference_key": model.TeamImageReferenceSnapshot([]string{"resource:first"}), "media_reference_snapshot": references.Snapshot()}).Error; err != nil {
				t.Fatal(err)
			}
			var resource model.Resource
			if err := f.db.First(&resource, "id = ?", "first").Error; err != nil {
				t.Fatal(err)
			}
			fingerprint, err := TeamWorkflowResourceFingerprint(resource, sha256.Sum256(f.resources.data["first"]))
			if err != nil {
				t.Fatal(err)
			}
			run := model.TeamCanvasWorkflowRun{ID: "run", TeamID: "team", MemberID: "member", CanvasID: "canvas", StepOperationID: operation}
			steps := []model.TeamCanvasWorkflowRunStep{
				{ID: "first-step", TeamID: "team", RunID: "run", Sequence: 0, NodeID: "first", CanvasNodeID: "first-node", StepOperationID: "first-operation", Status: "succeeded", ResourceID: "first", ResourceFingerprint: fingerprint},
				{ID: "second-step", TeamID: "team", RunID: "run", Sequence: 1, NodeID: "second", NodeJSON: "{}", CanvasNodeID: "node", PreviousCanvasNodeID: "first-node", StepOperationID: operation, Status: "running", ReferenceResourceID: "first", ReferenceFingerprint: fingerprint},
			}
			if err := f.db.Create(&run).Error; err != nil {
				t.Fatal(err)
			}
			if err := f.db.Create(&steps).Error; err != nil {
				t.Fatal(err)
			}
			validated := &teamManagedImageReferences{}
			ctx := context.WithValue(f.ctx, teamManagedImageReferencesKey{}, validated)
			if err := f.guard.checkManagedImage(ctx, f.config, f.request, f.refs); err != nil || validated.revalidate == nil {
				t.Fatalf("workflow reference was not bound: %v", err)
			}
			switch change {
			case "bytes":
				f.resources.data["first"] = append(append([]byte(nil), f.resources.data["first"]...), 0)
			case "metadata":
				if err := f.db.Model(&model.Resource{}).Where("id = ?", "first").Update("e_tag", "changed").Error; err != nil {
					t.Fatal(err)
				}
			case "foreign":
				f.resources.owner = "other-team"
			}
			fence := &managedImageTestFence{}
			state := teamManagedMediaState{state: fence, validate: validated.revalidate}
			req, err := http.NewRequestWithContext(ctx, http.MethodPost, "http://127.0.0.1/fixture", bytes.NewReader([]byte("{}")))
			if err != nil {
				t.Fatal(err)
			}
			_, err = state.Begin(req)
			if change == "none" {
				if err != nil || !fence.sent {
					t.Fatalf("unchanged reference was blocked: %v", err)
				}
			} else if err == nil || fence.sent {
				t.Fatalf("changed reference crossed the send fence: %v", err)
			}
		})
	}
}

func TestTeamManagedImageGuardDoesNotLimitPersonalRequests(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	f := managedImagePricingFixture(t)
	var sent beeftv.MediaRequest
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.Method == http.MethodGet && r.URL.Path == "/v1/models":
			w.Header().Set(beeftv.MediaProtocolHeader, beeftv.MediaProtocolVersion)
			_ = json.NewEncoder(w).Encode(map[string]any{"media_protocol": beeftv.MediaDiscovery{Version: beeftv.MediaProtocolVersion, SupportedMediaTypes: []string{"image"}, TaskSubmitURL: "/v1/media/tasks", TaskQueryURLTemplate: "/v1/media/tasks/{task_ref}", UploadsURL: "/v1/media/uploads"}})
		case r.Method == http.MethodPost && r.URL.Path == "/v1/media/tasks":
			if err := json.NewDecoder(r.Body).Decode(&sent); err != nil {
				t.Error(err)
			}
			_ = json.NewEncoder(w).Encode(beeftv.MediaTask{TaskRef: "personal", MediaType: "image", Status: "failed", Error: &beeftv.MediaTaskError{Message: "fixture failure"}})
		default:
			t.Errorf("unexpected fake upstream request: %s %s", r.Method, r.URL.Path)
			w.WriteHeader(500)
		}
	}))
	defer server.Close()
	fence := &managedImageTestFence{}
	runtime := Runtime{TeamPricing: f.guard, ManagedMedia: fence, Call: CallMeta{UserID: "personal", TaskID: "personal-task", RequestKind: "create"}, Endpoints: Endpoints{BeefTVVideoBaseURL: server.URL}}
	base, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	ctx := WithSubmissionKey(WithRuntime(base, runtime), "personal")
	input := Input{Mode: "image", Prompt: "personal fixture", Config: Config{CredentialRef: beeftv.CredentialRef, MediaProtocolVersion: beeftv.MediaProtocolVersion, Model: "fixture-image", BaseURL: server.URL, Count: "2", SeedreamOptimize: "fast"}}
	_, err := runManagedImageTask(ctx, input)
	var failure *beeftv.MediaTaskError
	if !errors.As(err, &failure) || !fence.sent || sent.Options["n"] != float64(2) || sent.Options["optimize_prompt_options"] == nil {
		t.Fatalf("personal request was constrained by the team guard: err=%v sent=%v", err, fence.sent)
	}
}
