package generation

import (
	"bytes"
	"context"
	"encoding/base64"
	"io"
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

type teamImageEditResources struct {
	ResourcePort
	data   []byte
	images map[string][]byte
	owner  string
}

func (r teamImageEditResources) Open(userID, resourceID string) (ResourceInfo, io.ReadCloser, error) {
	data := r.data
	if r.images != nil {
		data = r.images[resourceID]
	}
	return ResourceInfo{ID: resourceID, UserID: r.owner, Kind: "image", Status: "ready", MimeType: "image/png"}, io.NopCloser(bytes.NewReader(data)), nil
}

func TestTeamImageEditGuardChecksActualMultipart(t *testing.T) {
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "image-edit.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	conn, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = conn.Close() })
	if err := db.AutoMigrate(&model.Team{}, &model.TeamGenerationCharge{}, &model.Task{}); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Team{ID: "team", WorkspaceID: "owner", Name: "team"}).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Task{ID: "task", UserID: "team", Type: "canvas_image", Status: model.TaskStatusRunning, RouteRun: 1, InputJSON: `{"prompt":"scene","referenceImages":[{"storageKey":"resource:one"}]}`}).Error; err != nil {
		t.Fatal(err)
	}
	charge := model.TeamGenerationCharge{ID: "charge", TeamID: "team", MemberID: "member", OperationID: "operation", RequestHash: "hash", CanvasID: "canvas", NodeID: "image", TaskID: "task", RouteRun: 1, Status: "reserved", Kind: "image", ModelKey: "channel::image", Resolution: "1024x1024", Quality: "standard", ImageReferenceSnapshot: model.TeamImageReferenceSnapshot([]string{"resource:one"})}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	picture, err := base64.StdEncoding.DecodeString("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=")
	if err != nil {
		t.Fatal(err)
	}
	guard := NewTeamPricingGuard(repository.New(db))
	resources := teamImageEditResources{data: picture, owner: "team"}
	ctx := WithRuntime(context.Background(), Runtime{TeamPricing: guard, Resources: resources, Call: CallMeta{UserID: "team", TaskID: "task", RequestKind: "create"}})
	config := Config{Model: "image", InterfaceType: "openai-image"}
	build := func(fields map[string]string, media ...[]byte) (string, []byte) {
		t.Helper()
		var body bytes.Buffer
		writer := multipart.NewWriter(&body)
		for key, value := range fields {
			if err := writer.WriteField(key, value); err != nil {
				t.Fatal(err)
			}
		}
		for _, data := range media {
			if err := writeMediaPart(writer, "image", Media{ID: "one", DataURL: DataURL("image/png", data)}); err != nil {
				t.Fatal(err)
			}
		}
		if err := writer.Close(); err != nil {
			t.Fatal(err)
		}
		return writer.FormDataContentType(), body.Bytes()
	}
	base := map[string]string{"model": "image", "prompt": "scene", "size": "1024x1024", "quality": "standard", "n": "1"}
	contentType, body := build(base, picture)
	if err := guard.CheckImageEdit(ctx, config, contentType, body); err != nil {
		t.Fatalf("matching image edit blocked: %v", err)
	}
	for name, mutate := range map[string]func(map[string]string){
		"size":    func(fields map[string]string) { fields["size"] = "512x512" },
		"quality": func(fields map[string]string) { fields["quality"] = "high" },
		"count":   func(fields map[string]string) { fields["n"] = "2" },
		"prompt":  func(fields map[string]string) { fields["prompt"] = "other" },
		"extra":   func(fields map[string]string) { fields["background"] = "transparent" },
	} {
		fields := make(map[string]string, len(base))
		for key, value := range base {
			fields[key] = value
		}
		mutate(fields)
		contentType, body := build(fields, picture)
		if err := guard.CheckImageEdit(ctx, config, contentType, body); err == nil {
			t.Fatalf("changed %s was accepted", name)
		}
	}
	for _, media := range [][][]byte{nil, {picture, picture}, {append(append([]byte(nil), picture...), 0)}} {
		contentType, body := build(base, media...)
		if err := guard.CheckImageEdit(ctx, config, contentType, body); err == nil {
			t.Fatal("changed image bytes or count were accepted")
		}
	}
	foreign := WithRuntime(context.Background(), Runtime{TeamPricing: guard, Resources: teamImageEditResources{data: picture, owner: "other"}, Call: CallMeta{UserID: "team", TaskID: "task", RequestKind: "create"}})
	contentType, body = build(base, picture)
	if err := guard.CheckImageEdit(foreign, config, contentType, body); err == nil {
		t.Fatal("foreign resource was accepted")
	}
	if err := db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", `{"prompt":"scene","referenceImages":[{"storageKey":"resource:other"}]}`).Error; err != nil {
		t.Fatal(err)
	}
	if err := guard.CheckImageEdit(ctx, config, contentType, body); err == nil {
		t.Fatal("changed admitted reference was accepted")
	}
	if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", charge.ID).Update("image_reference_key", "").Error; err != nil {
		t.Fatal(err)
	}
	if err := guard.CheckImageEdit(ctx, config, contentType, body); err == nil {
		t.Fatal("text-to-image price was reused for editing")
	}
	second := append(append([]byte(nil), picture...), 0)
	multi := WithRuntime(context.Background(), Runtime{TeamPricing: guard, Resources: teamImageEditResources{images: map[string][]byte{"one": picture, "two": second}, owner: "team"}, Call: CallMeta{UserID: "team", TaskID: "task", RequestKind: "create"}})
	if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", charge.ID).Update("image_reference_key", model.TeamImageReferenceSnapshot([]string{"resource:two", "resource:one"})).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", `{"prompt":"scene","referenceImages":[{"storageKey":"resource:two"},{"storageKey":"resource:one"}]}`).Error; err != nil {
		t.Fatal(err)
	}
	contentType, body = build(base, second, picture)
	if err := guard.CheckImageEdit(multi, config, contentType, body); err != nil {
		t.Fatalf("matching multiple reference images blocked: %v", err)
	}
	for _, media := range [][][]byte{{picture, second}, {second}, {second, picture, picture}, {second, second}} {
		contentType, body := build(base, media...)
		if err := guard.CheckImageEdit(multi, config, contentType, body); err == nil {
			t.Fatal("changed multi-reference bytes, count or order were accepted")
		}
	}
	if err := db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", `{"prompt":"scene","referenceImages":[{"storageKey":"resource:one"},{"storageKey":"resource:two"}]}`).Error; err != nil {
		t.Fatal(err)
	}
	contentType, body = build(base, picture, second)
	if err := guard.CheckImageEdit(multi, config, contentType, body); err == nil {
		t.Fatal("changed admitted reference order bypassed the billing snapshot")
	}
}

func TestTeamPricingGuardRejectsIncompleteTeamSchema(t *testing.T) {
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "partial.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	conn, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = conn.Close() })
	guard := NewTeamPricingGuard(repository.New(db))
	ctx := WithRuntime(context.Background(), Runtime{TeamPricing: guard, Call: CallMeta{UserID: "team", TaskID: "task", RequestKind: "create"}})
	if err := guard.CheckMode(ctx, Input{Mode: "video", Config: Config{InterfaceType: "newapi-channel-2"}}); err == nil {
		t.Fatal("missing team pricing schema allowed a task")
	}
	if err := db.AutoMigrate(&model.Team{}); err != nil {
		t.Fatal(err)
	}
	if err := guard.CheckMode(ctx, Input{Mode: "video", Config: Config{InterfaceType: "newapi-channel-2"}}); err == nil {
		t.Fatal("incomplete team pricing schema allowed a task")
	}
	if err := db.AutoMigrate(&model.TeamGenerationCharge{}); err != nil {
		t.Fatal(err)
	}
	personal := WithRuntime(context.Background(), Runtime{TeamPricing: guard, Call: CallMeta{UserID: "personal", TaskID: "task", RequestKind: "create"}})
	if err := guard.CheckMode(personal, Input{Mode: "video", Config: Config{InterfaceType: "newapi-channel-2"}}); err != nil {
		t.Fatalf("personal task blocked with complete schema: %v", err)
	}
	if err := guard.CheckMode(ctx, Input{Mode: "video", Config: Config{InterfaceType: "newapi-channel-2"}}); err != nil {
		t.Fatalf("non-team identity unexpectedly blocked: %v", err)
	}
	if err := db.Create(&model.Team{ID: "team", WorkspaceID: "owner", Name: "team"}).Error; err != nil {
		t.Fatal(err)
	}
	if err := guard.CheckMode(ctx, Input{Mode: "video", Config: Config{InterfaceType: "newapi-channel-2"}}); err == nil {
		t.Fatal("team task without a charge was allowed")
	}
}

func TestTeamPricingGuardRejectsChangedWireRequest(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "pricing.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	conn, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = conn.Close() })
	if err := db.AutoMigrate(&model.Team{}, &model.TeamGenerationCharge{}, &model.Task{}); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Team{ID: "team", WorkspaceID: "owner", Name: "team"}).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Task{ID: "task", UserID: "team", Type: "canvas_video", Status: model.TaskStatusRunning, RouteRun: 1, InputJSON: `{"prompt":"scene"}`}).Error; err != nil {
		t.Fatal(err)
	}
	charge := model.TeamGenerationCharge{ID: "charge", TeamID: "team", MemberID: "member", OperationID: "operation", RequestHash: "hash", CanvasID: "canvas", NodeID: "video", TaskID: "task", RouteRun: 1, Status: "reserved", ModelKey: "channel::video", Resolution: "720p", DurationMs: 15000, Points: 405}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { calls.Add(1); _, _ = w.Write([]byte(`{}`)) }))
	t.Cleanup(server.Close)
	guard := NewTeamPricingGuard(repository.New(db))
	ctx := WithRuntime(context.Background(), Runtime{TeamPricing: guard, Call: CallMeta{UserID: "team", TaskID: "task", RequestKind: "create"}})
	config := Config{BaseURL: server.URL, Model: "video", InterfaceType: "newapi-channel-2"}
	if err := guard.CheckMode(ctx, Input{Mode: "video", Config: config}); err != nil {
		t.Fatal(err)
	}
	base := map[string]any{"model": "video", "prompt": "scene", "seconds": "15", "aspect_ratio": "16:9", "resolution": "720p", "generate_audio": false}
	if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", charge.ID).Update("aspect_ratio", "9:16").Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", `{"prompt":"scene","config":{"size":"9:16"}}`).Error; err != nil {
		t.Fatal(err)
	}
	portrait := map[string]any{"model": "video", "prompt": "scene", "seconds": "15", "aspect_ratio": "9:16", "resolution": "720p", "generate_audio": false}
	if err := guard.CheckSpec(ctx, config, &protocol.RequestSpec{Method: "POST", Path: "/v1/video/generations", ContentType: "application/json", Body: portrait}); err != nil {
		t.Fatalf("quoted portrait request blocked: %v", err)
	}
	if err := guard.CheckSpec(ctx, config, &protocol.RequestSpec{Method: "POST", Path: "/v1/video/generations", ContentType: "application/json", Body: base}); err == nil {
		t.Fatal("portrait quote allowed a landscape request")
	}
	t.Run("multi-image JSON preserves the confirmed quote", func(t *testing.T) {
		cfg := config
		cfg.InterfaceType = string(model.ChannelInterfaceNewAPIVideoReferences)
		for _, change := range []string{"none", "duration", "numeric seconds", "ratio", "resolution", "audio", "images", "nested override", "top-level override"} {
			t.Run(change, func(t *testing.T) {
				meta := map[string]any{"ratio": "9:16", "resolution": "720p", "generate_audio": false}
				body := map[string]any{"model": "video", "prompt": "scene", "seconds": "15", "metadata": meta}
				switch change {
				case "duration":
					body["seconds"] = "16"
				case "numeric seconds":
					body["seconds"] = 15
				case "ratio":
					meta["ratio"] = "16:9"
				case "resolution":
					meta["resolution"] = "1080p"
				case "audio":
					meta["generate_audio"] = true
				case "images":
					body["images"] = []string{"https://example.invalid/extra.png"}
				case "nested override":
					meta["duration"] = 30
				case "top-level override":
					body["duration"] = 30
				}
				err := guard.CheckSpec(ctx, cfg, &protocol.RequestSpec{Method: "POST", Path: "/v1/videos", ContentType: "application/json", Body: body})
				if (err == nil) != (change == "none") {
					t.Fatalf("pricing check for %s: %v", change, err)
				}
			})
		}
	})
	if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", charge.ID).Update("generate_audio", true).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", `{"prompt":"scene","config":{"size":"9:16","videoGenerateAudio":"true"}}`).Error; err != nil {
		t.Fatal(err)
	}
	portrait["generate_audio"] = true
	if err := guard.CheckSpec(ctx, config, &protocol.RequestSpec{Method: "POST", Path: "/v1/video/generations", ContentType: "application/json", Body: portrait}); err != nil {
		t.Fatalf("quoted sound was blocked: %v", err)
	}
	portrait["generate_audio"] = false
	if err := guard.CheckSpec(ctx, config, &protocol.RequestSpec{Method: "POST", Path: "/v1/video/generations", ContentType: "application/json", Body: portrait}); err == nil {
		t.Fatal("changed sound setting was sent")
	}
	portrait["generate_audio"] = true
	if err := db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", `{"prompt":"scene","config":{"size":"9:16","videoGenerateAudio":"false"}}`).Error; err != nil {
		t.Fatal(err)
	}
	if err := guard.CheckSpec(ctx, config, &protocol.RequestSpec{Method: "POST", Path: "/v1/video/generations", ContentType: "application/json", Body: portrait}); err == nil {
		t.Fatal("modified sound input bypassed the price snapshot")
	}
	if err := db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", `{"prompt":"scene","config":{"size":"9:16","videoGenerateAudio":"true"},"referenceImages":[{"storageKey":"resource:one"}]}`).Error; err != nil {
		t.Fatal(err)
	}
	portrait["image_urls"] = []string{"image"}
	if err := guard.CheckSpec(ctx, config, &protocol.RequestSpec{Method: "POST", Path: "/v1/video/generations", ContentType: "application/json", Body: portrait}); err == nil {
		t.Fatal("unpriced sound and reference combination was sent")
	}
	snapshot := (model.TeamMediaReferences{Images: []model.TeamMediaReference{{StorageKey: "resource:one"}}}).Snapshot()
	if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", charge.ID).Update("media_reference_snapshot", snapshot).Error; err != nil {
		t.Fatal(err)
	}
	if err := guard.CheckSpec(ctx, config, &protocol.RequestSpec{Method: "POST", Path: "/v1/video/generations", ContentType: "application/json", Body: portrait}); err != nil {
		t.Fatalf("priced sound and reference combination was blocked: %v", err)
	}
	openAI := config
	openAI.InterfaceType = "newapi"
	formFields := map[string]string{"model": "video", "prompt": "scene", "seconds": "15", "size": "9:16", "aspect_ratio": "9:16", "resolution_name": "720p", "generate_audio": "true"}
	for _, tc := range []struct {
		name, extraField string
		files            int
	}{
		{name: "matches quote", files: 1},
		{name: "missing image"},
		{name: "extra image", files: 2},
		{name: "duplicate seconds", extraField: "seconds", files: 1},
		{name: "unpriced variant", extraField: "variants", files: 1},
	} {
		t.Run(tc.name, func(t *testing.T) {
			var wire bytes.Buffer
			form := multipart.NewWriter(&wire)
			for name, value := range formFields {
				if err := form.WriteField(name, value); err != nil {
					t.Fatal(err)
				}
			}
			if tc.extraField != "" {
				if err := form.WriteField(tc.extraField, "2"); err != nil {
					t.Fatal(err)
				}
			}
			for range tc.files {
				part, err := form.CreateFormFile("input_reference", "reference.png")
				if err != nil {
					t.Fatal(err)
				}
				if _, err := io.WriteString(part, "synthetic-reference"); err != nil {
					t.Fatal(err)
				}
			}
			if err := form.Close(); err != nil {
				t.Fatal(err)
			}
			_, err := guard.VerifyDirectMedia(ctx, Input{Mode: "video", Config: openAI}, "video", "channel", server.URL+"/v1/videos", form.FormDataContentType(), wire.Bytes())
			if (err == nil) != (tc.name == "matches quote") {
				t.Fatalf("unexpected multipart validation result: %v", err)
			}
		})
	}
	portrait["image_urls"] = []string{}
	if err := guard.CheckSpec(ctx, config, &protocol.RequestSpec{Method: "POST", Path: "/v1/video/generations", ContentType: "application/json", Body: portrait}); err == nil {
		t.Fatal("changed reference quantity was sent")
	}
	portrait["image_urls"] = []string{"image"}
	if err := db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", `{"prompt":"scene","config":{"size":"9:16","videoGenerateAudio":"true"},"referenceImages":[{"storageKey":"resource:other"}]}`).Error; err != nil {
		t.Fatal(err)
	}
	if err := guard.CheckSpec(ctx, config, &protocol.RequestSpec{Method: "POST", Path: "/v1/video/generations", ContentType: "application/json", Body: portrait}); err == nil {
		t.Fatal("changed reference identity bypassed the quote snapshot")
	}
	if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", charge.ID).Updates(map[string]any{"generate_audio": false, "media_reference_snapshot": ""}).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", `{"prompt":"scene","config":{"size":"16:9"}}`).Error; err != nil {
		t.Fatal(err)
	}
	if err := guard.CheckSpec(ctx, config, &protocol.RequestSpec{Method: "POST", Path: "/v1/video/generations", ContentType: "application/json", Body: base}); err == nil {
		t.Fatal("modified task input bypassed the portrait price snapshot")
	}
	if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", charge.ID).Update("aspect_ratio", "16:9").Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", `{"prompt":"scene"}`).Error; err != nil {
		t.Fatal(err)
	}
	for _, mutation := range []func(map[string]any){
		func(body map[string]any) { body["prompt"] = "unconfirmed scene" },
		func(body map[string]any) { body["resolution"] = "480p" },
		func(body map[string]any) { body["aspect_ratio"] = "9:16" },
		func(body map[string]any) { delete(body, "aspect_ratio") },
		func(body map[string]any) { body["seconds"] = "5" },
		func(body map[string]any) { body["generate_audio"] = true },
		func(body map[string]any) { delete(body, "generate_audio") },
		func(body map[string]any) { body["model"] = "other" },
		func(body map[string]any) { body["provider_extra"] = "unpriced" },
		func(body map[string]any) { body["image_urls"] = []string{"fixture-image"} },
	} {
		body := make(map[string]any, len(base))
		for key, value := range base {
			body[key] = value
		}
		mutation(body)
		_, _, err := ExecuteProtocolBinaryRequest(ctx, config, protocol.RequestSpec{Method: "POST", Path: "/v1/video/generations", ContentType: "application/json", Body: body})
		if err == nil {
			t.Fatal("changed paid input was sent")
		}
	}
	if calls.Load() != 0 {
		t.Fatalf("unsafe requests reached upstream: %d", calls.Load())
	}
	_, _, err = ExecuteProtocolBinaryRequest(ctx, config, protocol.RequestSpec{Method: "POST", Path: "/v1/video/generations", ContentType: "application/json", Body: base})
	if err != nil || calls.Load() != 1 {
		t.Fatalf("matching request: calls=%d err=%v", calls.Load(), err)
	}
	if err := db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", `{"prompt":"scene","referenceImages":[{"storageKey":"resource:one"},{"storageKey":"resource:two"}]}`).Error; err != nil {
		t.Fatal(err)
	}
	images := make(map[string]any, len(base)+1)
	for key, value := range base {
		images[key] = value
	}
	for _, values := range [][]string{{"one"}, {"one", "two", "extra"}} {
		images["image_urls"] = values
		if _, _, err := ExecuteProtocolBinaryRequest(ctx, config, protocol.RequestSpec{Method: "POST", Path: "/v1/video/generations", ContentType: "application/json", Body: images}); err == nil || calls.Load() != 1 {
			t.Fatal("changed image count was sent")
		}
	}
	images["image_urls"] = []string{"one", "two"}
	if _, _, err := ExecuteProtocolBinaryRequest(ctx, config, protocol.RequestSpec{Method: "POST", Path: "/v1/video/generations", ContentType: "application/json", Body: images}); err != nil || calls.Load() != 2 {
		t.Fatalf("matching image references: calls=%d error=%v", calls.Load(), err)
	}
	if err := db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", `{"prompt":"scene","referenceImages":[{"storageKey":"resource:one"},{"storageKey":"resource:two"}],"referenceVideos":[{"storageKey":"resource:video"}],"referenceAudios":[{"storageKey":"resource:audio"}]}`).Error; err != nil {
		t.Fatal(err)
	}
	images["video_urls"] = []string{"video"}
	images["audio_urls"] = []string{"audio"}
	for _, key := range []string{"video_urls", "audio_urls"} {
		value := images[key]
		delete(images, key)
		if _, _, err := ExecuteProtocolBinaryRequest(ctx, config, protocol.RequestSpec{Method: "POST", Path: "/v1/video/generations", ContentType: "application/json", Body: images}); err == nil || calls.Load() != 2 {
			t.Fatalf("missing %s was sent", key)
		}
		images[key] = []string{"one", "extra"}
		if _, _, err := ExecuteProtocolBinaryRequest(ctx, config, protocol.RequestSpec{Method: "POST", Path: "/v1/video/generations", ContentType: "application/json", Body: images}); err == nil || calls.Load() != 2 {
			t.Fatalf("changed %s count was sent", key)
		}
		images[key] = value
	}
	if _, _, err := ExecuteProtocolBinaryRequest(ctx, config, protocol.RequestSpec{Method: "POST", Path: "/v1/video/generations", ContentType: "application/json", Body: images}); err != nil || calls.Load() != 3 {
		t.Fatalf("matching media references: calls=%d error=%v", calls.Load(), err)
	}
	if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", charge.ID).Update("status", "refunded").Error; err != nil {
		t.Fatal(err)
	}
	if _, _, err := ExecuteProtocolBinaryRequest(ctx, config, protocol.RequestSpec{Method: "POST", Path: "/v1/video/generations", ContentType: "application/json", Body: images}); err == nil || calls.Load() != 3 {
		t.Fatal("refunded charge was reused for a new submission")
	}
	if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", charge.ID).Updates(map[string]any{"status": "reserved", "kind": "image", "resolution": "1024x1024", "quality": "standard"}).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", `{"prompt":"scene"}`).Error; err != nil {
		t.Fatal(err)
	}
	config.InterfaceType = "openai-image"
	imageBody := map[string]any{"model": "video", "prompt": "scene", "size": "1024x1024", "quality": "standard", "n": 1}
	for _, mutation := range []func(map[string]any){
		func(body map[string]any) { body["size"] = "512x512" },
		func(body map[string]any) { body["quality"] = "high" },
		func(body map[string]any) { body["n"] = 2 },
		func(body map[string]any) { body["background"] = "transparent" },
		func(body map[string]any) { body["image_urls"] = []string{"image"} },
		func(body map[string]any) { delete(body, "quality") },
	} {
		body := make(map[string]any, len(imageBody))
		for key, value := range imageBody {
			body[key] = value
		}
		mutation(body)
		if _, _, err := ExecuteProtocolBinaryRequest(ctx, config, protocol.RequestSpec{Method: "POST", Path: "/v1/images/generations", ContentType: "application/json", Body: body}); err == nil || calls.Load() != 3 {
			t.Fatalf("unpriced image request was sent: %+v", body)
		}
	}
	if _, _, err := ExecuteProtocolBinaryRequest(ctx, config, protocol.RequestSpec{Method: "POST", Path: "/v1/images/generations", ContentType: "application/json", Body: imageBody}); err != nil || calls.Load() != 4 {
		t.Fatalf("matching image request: calls=%d error=%v", calls.Load(), err)
	}
	if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", charge.ID).Updates(map[string]any{"kind": "audio", "audio_voice": "alloy", "audio_format": "wav", "text_characters": 3}).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", `{"prompt":"你好🙂"}`).Error; err != nil {
		t.Fatal(err)
	}
	config.InterfaceType = "openai-audio"
	audioBody := map[string]any{"model": "video", "input": "你好🙂", "voice": "alloy", "response_format": "wav", "speed": 1}
	for _, mutation := range []func(map[string]any){
		func(body map[string]any) { body["input"] = "再见🙂" },
		func(body map[string]any) { body["input"] = "你好" },
		func(body map[string]any) { body["voice"] = "other" },
		func(body map[string]any) { body["response_format"] = "mp3" },
		func(body map[string]any) { body["speed"] = 1.5 },
		func(body map[string]any) { body["instructions"] = "extra" },
	} {
		body := make(map[string]any, len(audioBody))
		for key, value := range audioBody {
			body[key] = value
		}
		mutation(body)
		if _, _, err := ExecuteProtocolBinaryRequest(ctx, config, protocol.RequestSpec{Method: "POST", Path: "/v1/audio/speech", ContentType: "application/json", Body: body}); err == nil || calls.Load() != 4 {
			t.Fatalf("unpriced audio request was sent: %+v", body)
		}
	}
	if _, _, err := ExecuteProtocolBinaryRequest(ctx, config, protocol.RequestSpec{Method: "POST", Path: "/v1/audio/speech", ContentType: "application/json", Body: audioBody}); err != nil || calls.Load() != 5 {
		t.Fatalf("matching audio request: calls=%d error=%v", calls.Load(), err)
	}
	if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", charge.ID).Update("audio_speed", "1.5").Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", `{"prompt":"你好🙂","config":{"audioSpeed":"1.5"}}`).Error; err != nil {
		t.Fatal(err)
	}
	config.AudioSpeed = "1.5"
	audioBody["speed"] = 1.5
	if _, _, err := ExecuteProtocolBinaryRequest(ctx, config, protocol.RequestSpec{Method: "POST", Path: "/v1/audio/speech", ContentType: "application/json", Body: audioBody}); err != nil || calls.Load() != 6 {
		t.Fatalf("priced speech speed was blocked: calls=%d error=%v", calls.Load(), err)
	}
	for _, input := range []string{
		`{"prompt":"你好🙂","config":{"audioSpeed":"1"}}`,
		`{"prompt":"你好🙂","config":{"audioSpeed":"1.5","audioPitch":"1"}}`,
		`{"prompt":"你好🙂","config":{"audioSpeed":"1.5","audioVolume":"0.5"}}`,
		`{"prompt":"你好🙂","config":{"audioSpeed":"1.5"},"referenceAudios":[{"storageKey":"resource:audio"}]}`,
	} {
		if err := db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", input).Error; err != nil {
			t.Fatal(err)
		}
		if _, _, err := ExecuteProtocolBinaryRequest(ctx, config, protocol.RequestSpec{Method: "POST", Path: "/v1/audio/speech", ContentType: "application/json", Body: audioBody}); err == nil || calls.Load() != 6 {
			t.Fatal("changed audio options bypassed the pricing snapshot")
		}
	}
	if err := db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", `{"prompt":"你好🙂","config":{"audioSpeed":"1.5"}}`).Error; err != nil {
		t.Fatal(err)
	}
	config.AudioSpeed = "2"
	if _, _, err := ExecuteProtocolBinaryRequest(ctx, config, protocol.RequestSpec{Method: "POST", Path: "/v1/audio/speech", ContentType: "application/json", Body: audioBody}); err == nil || calls.Load() != 6 {
		t.Fatal("changed runtime speed bypassed the pricing snapshot")
	}
}
