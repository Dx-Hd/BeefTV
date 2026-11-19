package generation

import (
	"context"
	"path/filepath"
	"testing"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

func TestTeamManagedAudioGuardsPricedRequestAndReferences(t *testing.T) {
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "audio.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	conn, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = conn.Close() })
	if err := db.AutoMigrate(&model.Team{}, &model.TeamGenerationCharge{}, &model.Task{}, &model.Resource{}); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Team{ID: "team", WorkspaceID: "owner", Name: "team"}).Error; err != nil {
		t.Fatal(err)
	}
	inputJSON := `{"prompt":"你好🙂","config":{"model":"speech","credentialRef":"beeftv","mediaProtocolVersion":"managed-media-v1","audioVoice":"auto","audioFormat":"mp3","audioSpeed":"1.5","audioPitch":"2","audioVolume":"0.8"},"referenceAudios":[{"storageKey":"resource:ref"}]}`
	if err := db.Create(&model.Task{ID: "task", UserID: "team", Type: "canvas_audio", Status: model.TaskStatusRunning, RouteRun: 1, InputJSON: inputJSON}).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Resource{ID: "ref", UserID: "team", Kind: "audio", Status: model.ResourceStatusReady, MimeType: "audio/wav", Provider: "local", ObjectKey: "fixture.wav"}).Error; err != nil {
		t.Fatal(err)
	}
	snapshot := (model.TeamMediaReferences{Audios: []model.TeamMediaReference{{StorageKey: "resource:ref"}}}).Snapshot()
	charge := model.TeamGenerationCharge{ID: "charge", TeamID: "team", MemberID: "member", OperationID: "operation", RequestHash: "hash", CanvasID: "canvas", NodeID: "audio", TaskID: "task", RouteRun: 1, Status: "reserved", Kind: "audio", ModelKey: "beeftv::speech", AudioVoice: "auto", AudioFormat: "mp3", AudioSpeed: "1.5", AudioPitch: "2", AudioVolume: "0.8", TextCharacters: 3, MediaReferenceSnapshot: snapshot}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	guard := NewTeamPricingGuard(repository.New(db))
	ctx := WithSubmissionKey(WithRuntime(context.Background(), Runtime{TeamPricing: guard, Call: CallMeta{UserID: "team", TaskID: "task", RequestKind: "create"}}), "submission")
	config := Config{CredentialRef: beeftv.CredentialRef, MediaProtocolVersion: beeftv.MediaProtocolVersion, Model: "speech", AudioVoice: "auto", AudioFormat: "mp3", AudioSpeed: "1.5", AudioPitch: "2", AudioVolume: "0.8"}
	request := beeftv.MediaRequest{TaskRef: "submission", MediaType: "audio", Model: "speech", Operation: "synthesize", Options: map[string]any{"speed": 1.5, "pitch": float64(2), "volume": 0.8}}
	request.Input.Prompt = "你好🙂"
	refs := []beeftv.LocalMediaReference{{MediaReference: beeftv.MediaReference{Kind: "audio", Role: "reference"}, StorageKey: "resource:ref"}}
	if err := guard.CheckMode(ctx, Input{Mode: "audio", Config: config}); err != nil {
		t.Fatalf("priced managed mode rejected: %v", err)
	}
	if err := guard.checkManagedAudio(ctx, config, request, refs); err != nil {
		t.Fatalf("priced managed request rejected: %v", err)
	}
	for name, mutate := range map[string]func(*beeftv.MediaRequest){
		"model":         func(req *beeftv.MediaRequest) { req.Model = "other" },
		"operation":     func(req *beeftv.MediaRequest) { req.Operation = "generate" },
		"prompt":        func(req *beeftv.MediaRequest) { req.Input.Prompt = "再见🙂" },
		"submission":    func(req *beeftv.MediaRequest) { req.TaskRef = "other" },
		"speed":         func(req *beeftv.MediaRequest) { req.Options["speed"] = float64(1) },
		"pitch omitted": func(req *beeftv.MediaRequest) { delete(req.Options, "pitch") },
		"volume":        func(req *beeftv.MediaRequest) { req.Options["volume"] = float64(1) },
		"voice":         func(req *beeftv.MediaRequest) { req.Options["voice"] = "other" },
		"extra":         func(req *beeftv.MediaRequest) { req.Options["instructions"] = "unpriced" },
		"remote reference": func(req *beeftv.MediaRequest) {
			req.Input.References = []beeftv.MediaReference{{Kind: "audio", URL: "https://fixture.invalid/audio"}}
		},
	} {
		changed := request
		changed.Options = make(map[string]any, len(request.Options))
		for key, value := range request.Options {
			changed.Options[key] = value
		}
		mutate(&changed)
		if err := guard.checkManagedAudio(ctx, config, changed, refs); err == nil {
			t.Fatalf("changed %s accepted", name)
		}
	}
	for name, changed := range map[string][]beeftv.LocalMediaReference{
		"missing":        nil,
		"other resource": {{MediaReference: beeftv.MediaReference{Kind: "audio", Role: "reference"}, StorageKey: "resource:other"}},
		"inline data":    {{MediaReference: beeftv.MediaReference{Kind: "audio", Role: "reference"}, StorageKey: "resource:ref", DataURL: "data:audio/wav;base64,AA=="}},
		"wrong role":     {{MediaReference: beeftv.MediaReference{Kind: "audio", Role: "first_frame"}, StorageKey: "resource:ref"}},
	} {
		if err := guard.checkManagedAudio(ctx, config, request, changed); err == nil {
			t.Fatalf("%s accepted", name)
		}
	}
	if err := guard.CheckMode(ctx, Input{Mode: "video", Config: config}); err == nil {
		t.Fatal("audio price allowed a video task")
	}
	if err := guard.CheckMode(ctx, Input{Mode: "audio", Config: config, Upscale: &UpscaleOptions{}}); err == nil {
		t.Fatal("audio price allowed an upscale task")
	}
	if _, err := RunAudioTask(ctx, Input{Mode: "audio", Config: config}); err == nil {
		t.Fatal("team audio fell back to unguarded legacy protocol")
	}
	if err := db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", `{"prompt":"你好🙂","config":{"model":"speech","credentialRef":"beeftv","mediaProtocolVersion":"managed-media-v1","audioVoice":"auto","audioFormat":"mp3","audioSpeed":"1.5","audioPitch":"2","audioVolume":"0.8"},"referenceAudios":[{"storageKey":"resource:other"}]}`).Error; err != nil {
		t.Fatal(err)
	}
	if err := guard.checkManagedAudio(ctx, config, request, refs); err == nil {
		t.Fatal("changed persisted reference bypassed snapshot")
	}
	if err := db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", inputJSON).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.Resource{}).Where("id = ?", "ref").Update("user_id", "other").Error; err != nil {
		t.Fatal(err)
	}
	if err := guard.checkManagedAudio(ctx, config, request, refs); err == nil {
		t.Fatal("foreign resource accepted")
	}
}
