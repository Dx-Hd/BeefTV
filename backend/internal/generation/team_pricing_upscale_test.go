package generation

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"path/filepath"
	"testing"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

type upscaleGuardFixture struct {
	db        *gorm.DB
	guard     *TeamPricingGuard
	ctx       context.Context
	input     Input
	request   beeftv.MediaRequest
	refs      []beeftv.LocalMediaReference
	resources *managedImageFixtureResources
}

func newUpscaleGuardFixture(t *testing.T) upscaleGuardFixture {
	t.Helper()
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "upscale.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := db.AutoMigrate(&model.Team{}, &model.TeamGenerationCharge{}, &model.Task{}, &model.Resource{}, &model.ImageSubmission{}, &model.TeamUpscaleSubmission{}, &model.SystemSetting{}); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Team{ID: "team", WorkspaceID: "owner", Name: "fixture"}).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(db).SaveUpscaleRates(0, []points.UpscaleRate{{MediaType: "image", Mode: "precision", Model: "Standard V2", Scale: 2, OutputFormat: "png", MaxSourcePixels: 6, PointsPerUnit: 8, APICostMicros: 400000}}, "owner"); err != nil {
		t.Fatal(err)
	}
	data := teamUpscalePNG(t)
	facts, err := InspectTeamUpscaleSource(context.Background(), "image", "image/png", bytes.NewReader(data))
	if err != nil {
		t.Fatal(err)
	}
	resources := &managedImageFixtureResources{data: map[string][]byte{"source": data}, opens: map[string]int{}, change: map[string][]byte{}, owner: "team"}
	if err := db.Create(&model.Resource{ID: "source", UserID: "team", Kind: "image", Status: model.ResourceStatusReady, MimeType: "image/png", Width: 1, Height: 1}).Error; err != nil {
		t.Fatal(err)
	}
	input := Input{Mode: "image", Prompt: "AI 超分", Config: Config{CredentialRef: beeftv.CredentialRef, MediaProtocolVersion: beeftv.MediaProtocolVersion, Model: "topaz-standard-v2"}, Upscale: &UpscaleOptions{Factor: 2, OutputFormat: "png"}, Metadata: map[string]any{"nodeId": "output", "operation": "media.upscale.topaz"}, ReferenceImages: []Media{{StorageKey: "resource:source", MimeType: "image/png", Width: int(facts.Width), Height: int(facts.Height)}}}
	raw, err := json.Marshal(input)
	if err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Task{ID: "task", UserID: "team", ProjectID: "canvas", Type: "canvas_image", Operation: "media.upscale.topaz", Status: model.TaskStatusRunning, RouteRun: 1, InputJSON: string(raw)}).Error; err != nil {
		t.Fatal(err)
	}
	charge := model.TeamGenerationCharge{ID: "charge", TeamID: "team", MemberID: "member", OperationID: "op", RequestHash: "hash", CanvasID: "canvas", NodeID: "output", TaskID: "task", RouteRun: 1, Status: "reserved", Kind: "upscale", ModelKey: "beeftv::topaz-standard-v2", CanvasRevision: 2, RateRevision: 1, Points: 8, APICostMicros: 400000}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	binding := model.TeamUpscaleSubmission{TaskID: "task", ChargeID: "charge", TeamID: "team", MemberID: "member", CanvasID: "canvas", ProcessorNodeID: "processor", SourceNodeID: "source-node", OutputNodeID: "output", ResourceID: "source", SourceSHA256: facts.SHA256, SourceMIME: facts.MIME, SourceSize: facts.Size, SourceWidth: facts.Width, SourceHeight: facts.Height, MediaType: "image", Mode: "precision", Model: "Standard V2", ModelID: "topaz-standard-v2", Scale: 2, OutputFormat: "png", CanvasRevision: 2, RateRevision: 1, Points: 8, RequestHash: "hash", ChargeFingerprint: model.TeamGenerationChargeFingerprint(charge), RouteRun: 1}
	if err := db.Create(&binding).Error; err != nil {
		t.Fatal(err)
	}
	guard := NewTeamPricingGuard(repository.New(db))
	fence := &managedImageTestFence{}
	ctx := WithSubmissionKey(WithRuntime(context.Background(), Runtime{TeamPricing: guard, Resources: resources, ManagedMedia: fence, Call: CallMeta{UserID: "team", TaskID: "task", RequestKind: "create"}}), "original")
	request := beeftv.MediaRequest{TaskRef: "original", MediaType: "upscale", Model: "topaz-standard-v2", Operation: "upscale", Options: map[string]any{"upscale_factor": 2, "output_format": "png", "face_enhancement": false}}
	return upscaleGuardFixture{db, guard, ctx, input, request, []beeftv.LocalMediaReference{managedReference(input.ReferenceImages[0], "source")}, resources}
}

func TestTeamUpscaleGuardBindsPriceRequestAndVerifiedBytes(t *testing.T) {
	f := newUpscaleGuardFixture(t)
	if err := f.guard.CheckMode(f.ctx, f.input); err != nil {
		t.Fatalf("matching binding: %v", err)
	}
	client := &beeftv.MediaClient{}
	if err := f.guard.checkManagedUpscale(f.ctx, f.input, f.request, f.refs, client); err != nil {
		t.Fatalf("matching request: %v", err)
	}
	reader, _, _, err := client.Open(f.ctx, "resource:source")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := io.ReadAll(reader); err != nil {
		t.Fatalf("unchanged source: %v", err)
	}
	reader.Close()
	for name, mutate := range map[string]func(*beeftv.MediaRequest){
		"factor":       func(r *beeftv.MediaRequest) { r.Options["upscale_factor"] = 3 },
		"format":       func(r *beeftv.MediaRequest) { r.Options["output_format"] = "jpeg" },
		"model":        func(r *beeftv.MediaRequest) { r.Model = "other" },
		"operation":    func(r *beeftv.MediaRequest) { r.Operation = "edit" },
		"identity":     func(r *beeftv.MediaRequest) { r.TaskRef = "other" },
		"extra option": func(r *beeftv.MediaRequest) { r.Options["seed"] = 1 },
	} {
		t.Run(name, func(t *testing.T) {
			request := f.request
			request.Options = map[string]any{"upscale_factor": 2, "output_format": "png", "face_enhancement": false}
			mutate(&request)
			if err := f.guard.checkManagedUpscale(f.ctx, f.input, request, f.refs, &beeftv.MediaClient{}); !errors.Is(err, errTeamPricingMismatch) {
				t.Fatalf("changed request accepted: %v", err)
			}
		})
	}
	f.resources.data["source"] = fixturePNG(t, 3, 2)
	if err := f.guard.checkManagedUpscale(f.ctx, f.input, f.request, f.refs, &beeftv.MediaClient{}); !errors.Is(err, errTeamPricingMismatch) {
		t.Fatalf("changed resource accepted: %v", err)
	}
}

func TestTeamUpscaleGuardRejectsMissingOrChangedPricing(t *testing.T) {
	f := newUpscaleGuardFixture(t)
	if _, err := points.New(f.db).SaveUpscaleRates(1, []points.UpscaleRate{}, "owner"); err != nil {
		t.Fatal(err)
	}
	if err := f.guard.checkManagedUpscale(f.ctx, f.input, f.request, f.refs, &beeftv.MediaClient{}); !errors.Is(err, errTeamPricingMismatch) {
		t.Fatalf("removed pricing accepted: %v", err)
	}
}

func TestTeamUpscaleGuardRejectsMissingBindingAndChangesDuringUpload(t *testing.T) {
	f := newUpscaleGuardFixture(t)
	f.resources.change["source"] = fixturePNG(t, 3, 2)
	client := &beeftv.MediaClient{}
	if err := f.guard.checkManagedUpscale(f.ctx, f.input, f.request, f.refs, client); err != nil {
		t.Fatal(err)
	}
	reader, _, _, err := client.Open(f.ctx, "resource:source")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := io.ReadAll(reader); !errors.Is(err, errTeamPricingMismatch) {
		t.Fatalf("changed upload accepted: %v", err)
	}
	reader.Close()
	if err := f.db.Where("task_id = ?", "task").Delete(&model.TeamUpscaleSubmission{}).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.guard.CheckMode(f.ctx, f.input); !errors.Is(err, errTeamPricingMismatch) {
		t.Fatalf("missing binding accepted: %v", err)
	}
}
