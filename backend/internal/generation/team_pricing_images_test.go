package generation

import (
	"bytes"
	"context"
	"encoding/base64"
	"errors"
	"image"
	"image/color"
	"image/png"
	"mime/multipart"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"sync/atomic"
	"testing"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/protocol"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

func TestTeamAdvancedImageGuardBindsMaskBytesAndTransparency(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "advanced-image.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := db.AutoMigrate(&model.Team{}, &model.Task{}, &model.TeamGenerationCharge{}); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Team{ID: "team", WorkspaceID: "owner", Name: "team"}).Error; err != nil {
		t.Fatal(err)
	}
	input := `{"prompt":"scene","referenceImages":[{"storageKey":"resource:source"}],"mask":{"storageKey":"resource:mask"}}`
	if err := db.Create(&model.Task{ID: "task", UserID: "team", Type: "canvas_image", Status: model.TaskStatusRunning, RouteRun: 1, InputJSON: input}).Error; err != nil {
		t.Fatal(err)
	}
	references := model.TeamMediaReferences{Images: []model.TeamMediaReference{{StorageKey: "resource:source"}}, Mask: &model.TeamMediaReference{StorageKey: "resource:mask"}}
	charge := model.TeamGenerationCharge{ID: "charge", TeamID: "team", MemberID: "member", OperationID: "operation", TaskID: "task", RouteRun: 1, Status: "reserved", Kind: "image", ModelKey: "channel::image", Resolution: "1024x1024", Quality: "medium", HasMask: true, TransparentBackground: true, ImageReferenceSnapshot: model.TeamImageReferenceSnapshot([]string{"resource:source"}), MediaReferenceSnapshot: references.Snapshot()}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	encodePNG := func(width, height int, pixel color.RGBA) []byte {
		t.Helper()
		pixels := image.NewRGBA(image.Rect(0, 0, width, height))
		pixels.SetRGBA(0, 0, pixel)
		var encoded bytes.Buffer
		if err := png.Encode(&encoded, pixels); err != nil {
			t.Fatal(err)
		}
		return encoded.Bytes()
	}
	picture := encodePNG(1, 1, color.RGBA{R: 255, A: 255})
	mask := encodePNG(1, 1, color.RGBA{G: 100, A: 100})
	var wrongSize bytes.Buffer
	if err := png.Encode(&wrongSize, image.NewRGBA(image.Rect(0, 0, 2, 1))); err != nil {
		t.Fatal(err)
	}
	guard := NewTeamPricingGuard(repository.New(db))
	resources := teamImageEditResources{owner: "team", images: map[string][]byte{"source": picture, "mask": mask}}
	ctx := WithRuntime(context.Background(), Runtime{TeamPricing: guard, Resources: resources, Call: CallMeta{UserID: "team", TaskID: "task", RequestKind: "create"}})
	config := Config{Model: "image", InterfaceType: "openai-image", TransparentBackground: "true"}
	type part struct {
		name string
		data []byte
		mime string
	}
	build := func(background string, parts []part) (string, []byte) {
		t.Helper()
		var body bytes.Buffer
		writer := multipart.NewWriter(&body)
		fields := map[string]string{"model": "image", "prompt": "scene", "n": "1", "size": "1024x1024", "quality": "medium"}
		if background != "" {
			fields["background"] = background
		}
		for key, value := range fields {
			if err := writer.WriteField(key, value); err != nil {
				t.Fatal(err)
			}
		}
		for _, item := range parts {
			mimeType := item.mime
			if mimeType == "" {
				mimeType = "image/png"
			}
			if err := writeMediaPart(writer, item.name, Media{DataURL: DataURL(mimeType, item.data)}); err != nil {
				t.Fatal(err)
			}
		}
		if err := writer.Close(); err != nil {
			t.Fatal(err)
		}
		return writer.FormDataContentType(), body.Bytes()
	}
	correct := []part{{name: "image", data: picture}, {name: "mask", data: mask}}
	contentType, body := build("transparent", correct)
	if err := guard.CheckImageEdit(ctx, config, contentType, body); err != nil {
		t.Fatalf("matching mask and transparency blocked: %v", err)
	}
	var requests atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost || r.URL.Path != "/v1/images/edits" {
			t.Errorf("unexpected fake upstream request: %s %s", r.Method, r.URL.Path)
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		requests.Add(1)
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"data":[{"b64_json":"` + base64.StdEncoding.EncodeToString(picture) + `"}]}`))
	}))
	t.Cleanup(server.Close)
	version := "fixture"
	wireConfig := config
	wireConfig.BaseURL = server.URL + "/v1"
	wireConfig.APIKey = "synthetic-key"
	wireConfig.Size = "1024x1024"
	wireConfig.Quality = "medium"
	wireConfig.ImageCapabilitiesVersion = &version
	capability := &ImageCapabilityConfig{Size: ImageSizeConfig{Parameter: "size"}, Quality: ImageQualityConfig{Supported: true}, TransparentBackground: VideoBooleanConfig{Supported: true}}
	wireCtx := context.WithValue(ctx, teamImageEditKey{}, true)
	wireInput := Input{Mode: "image", Prompt: "scene", Config: wireConfig, ImageCapability: capability, ReferenceImages: []Media{{DataURL: DataURL("image/png", picture)}}, Mask: &Media{DataURL: DataURL("image/png", mask)}}
	if _, err := RunImageTask(wireCtx, wireInput); err != nil || requests.Load() != 1 {
		t.Fatalf("valid mask did not reach fake upstream: requests=%d err=%v", requests.Load(), err)
	}
	truncated := append([]byte(nil), mask[:len(mask)-4]...)
	corrupt := append([]byte(nil), mask...)
	idat := bytes.Index(corrupt, []byte("IDAT"))
	if idat < 0 || idat+4 >= len(corrupt) {
		t.Fatal("synthetic PNG has no image data")
	}
	corrupt[idat+4] ^= 0xff
	for name, data := range map[string][]byte{"truncated": truncated, "corrupt": corrupt, "different dimensions": wrongSize.Bytes()} {
		t.Run(name, func(t *testing.T) {
			if _, err := png.DecodeConfig(bytes.NewReader(data)); err != nil {
				t.Fatalf("fixture must have a valid PNG header: %v", err)
			}
			resources.images["mask"] = data
			changed := wireInput
			changed.Mask = &Media{DataURL: DataURL("image/png", data)}
			if _, err := RunImageTask(wireCtx, changed); !errors.Is(err, errTeamPricingMismatch) || requests.Load() != 1 {
				t.Fatalf("invalid mask reached fake upstream: requests=%d err=%v", requests.Load(), err)
			}
		})
	}
	resources.images["mask"] = corrupt
	personalCtx := WithRuntime(context.Background(), Runtime{TeamPricing: guard, Resources: resources, Call: CallMeta{UserID: "personal", TaskID: "personal-task", RequestKind: "create"}})
	personalCtx = context.WithValue(personalCtx, teamImageEditKey{}, true)
	personalInput := wireInput
	personalInput.Mask = &Media{DataURL: DataURL("image/png", corrupt)}
	if _, err := RunImageTask(personalCtx, personalInput); err != nil || requests.Load() != 2 {
		t.Fatalf("personal mask behavior changed: requests=%d err=%v", requests.Load(), err)
	}
	resources.images["mask"] = mask
	changedConfig := config
	changedConfig.SystemPrompt = "unconfirmed system prompt"
	changedBody := bytes.Replace(body, []byte("scene"), []byte(WithSystemPrompt(changedConfig, "scene")), 1)
	if err := guard.CheckImageEdit(ctx, changedConfig, contentType, changedBody); err == nil {
		t.Fatal("changed system prompt accepted for an image edit")
	}
	for _, items := range [][]part{
		{{name: "image", data: picture}},
		{{name: "image", data: picture}, {name: "mask", data: picture}},
		{{name: "image", data: picture}, {name: "mask", data: mask}, {name: "mask", data: mask}},
		{{name: "image", data: picture}, {name: "mask", data: mask, mime: "image/jpeg"}},
	} {
		contentType, body := build("transparent", items)
		if err := guard.CheckImageEdit(ctx, config, contentType, body); err == nil {
			t.Fatal("missing, replaced, duplicated or mislabeled mask accepted")
		}
	}
	for _, background := range []string{"", "opaque"} {
		contentType, body := build(background, correct)
		if err := guard.CheckImageEdit(ctx, config, contentType, body); err == nil {
			t.Fatal("changed background option accepted")
		}
	}
	resources.images["mask"] = wrongSize.Bytes()
	contentType, body = build("transparent", []part{{name: "image", data: picture}, {name: "mask", data: wrongSize.Bytes()}})
	if err := guard.CheckImageEdit(ctx, config, contentType, body); err == nil {
		t.Fatal("mask with different dimensions accepted")
	}
	resources.images["mask"] = mask
	if err := db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", `{"prompt":"scene","referenceImages":[{"storageKey":"resource:source"}],"mask":{"storageKey":"resource:other"}}`).Error; err != nil {
		t.Fatal(err)
	}
	contentType, body = build("transparent", correct)
	if err := guard.CheckImageEdit(ctx, config, contentType, body); err == nil {
		t.Fatal("changed admitted mask identity accepted")
	}
	if err := db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", `{"prompt":"scene"}`).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", charge.ID).Updates(map[string]any{"has_mask": false, "image_reference_key": "", "media_reference_snapshot": ""}).Error; err != nil {
		t.Fatal(err)
	}
	jsonBody := map[string]any{"model": "image", "prompt": "scene", "size": "1024x1024", "quality": "medium", "n": 1, "background": "transparent"}
	spec := &protocol.RequestSpec{Method: "POST", Path: "/v1/images/generations", ContentType: "application/json", Body: jsonBody}
	if err := guard.CheckSpec(ctx, config, spec); err != nil {
		t.Fatalf("priced transparent generation blocked: %v", err)
	}
	jsonBody["prompt"] = "unconfirmed prompt"
	if err := guard.CheckSpec(ctx, config, spec); err == nil {
		t.Fatal("changed image prompt accepted")
	}
	jsonBody["prompt"] = WithSystemPrompt(changedConfig, "scene")
	if err := guard.CheckSpec(ctx, changedConfig, spec); err == nil {
		t.Fatal("changed system prompt accepted for image generation")
	}
	jsonBody["prompt"] = "scene"
	delete(jsonBody, "background")
	if err := guard.CheckSpec(ctx, config, spec); err == nil {
		t.Fatal("omitted transparent background accepted")
	}
	jsonBody["background"] = "transparent"
	if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", charge.ID).Update("transparent_background", false).Error; err != nil {
		t.Fatal(err)
	}
	config.TransparentBackground = "false"
	if err := guard.CheckSpec(ctx, config, spec); err == nil {
		t.Fatal("unpriced transparent background accepted")
	}
}
