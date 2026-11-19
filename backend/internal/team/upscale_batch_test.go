package team

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"image"
	"image/color"
	"image/jpeg"
	"strings"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"

	"gorm.io/gorm"
)

type upscaleBatchFixture struct {
	generation *Generation
	service    *Service
	db         *gorm.DB
	group      model.Team
	owner      Principal
	editor     string
	viewer     string
	binder     *upscaleFixtureBinder
	items      []UpscaleBatchItem
	original   string
	second     []byte
}

func makeUpscaleBatchFixture(t *testing.T) *upscaleBatchFixture {
	t.Helper()
	g, service, db, group, owner, editor, viewer, binder := upscaleFixture(t)
	img := image.NewNRGBA(image.Rect(0, 0, 4, 2))
	img.Set(1, 1, color.NRGBA{R: 190, A: 255})
	var data bytes.Buffer
	if err := jpeg.Encode(&data, img, nil); err != nil {
		t.Fatal(err)
	}
	binder.data["source-2"] = data.Bytes()
	if err := db.Create(&model.Resource{ID: "source-2", UserID: group.ID, Kind: "image", Status: model.ResourceStatusReady, MimeType: "image/jpeg", Width: 1, Height: 1, Size: 1}).Error; err != nil {
		t.Fatal(err)
	}
	var canvas model.CanvasProject
	if err := db.First(&canvas, "id = ? AND user_id = ?", "canvas", group.ID).Error; err != nil {
		t.Fatal(err)
	}
	var doc map[string]any
	if err := json.Unmarshal([]byte(canvas.PayloadJSON), &doc); err != nil {
		t.Fatal(err)
	}
	doc["nodes"] = append(doc["nodes"].([]any), map[string]any{"id": "source-node-2", "type": "image", "metadata": map[string]any{"status": "success", "storageKey": "resource:source-2"}}, map[string]any{"id": "output-2", "type": "image", "metadata": map[string]any{}})
	doc["connections"] = append(doc["connections"].([]any), map[string]any{"fromNodeId": "source-node-2", "toNodeId": "processor"}, map[string]any{"fromNodeId": "processor", "toNodeId": "output-2"})
	raw, err := json.Marshal(doc)
	if err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&canvas).Update("payload_json", string(raw)).Error; err != nil {
		t.Fatal(err)
	}
	return &upscaleBatchFixture{generation: g, service: service, db: db, group: group, owner: owner, editor: editor, viewer: viewer, binder: binder, original: string(raw), second: append([]byte(nil), data.Bytes()...), items: []UpscaleBatchItem{{ProcessorNodeID: "processor", SourceNodeID: "source-node", OutputNodeID: "output"}, {ProcessorNodeID: "processor", SourceNodeID: "source-node-2", OutputNodeID: "output-2"}}}
}

func (f *upscaleBatchFixture) quote(t *testing.T) (UpscaleBatchQuote, UpscaleBatchRequest) {
	t.Helper()
	quote, err := f.generation.QuoteUpscaleBatch(context.Background(), f.editor, UpscaleBatchQuoteRequest{CanvasID: "canvas", Items: f.items})
	if err != nil {
		t.Fatal(err)
	}
	request := UpscaleBatchRequest{OperationID: "original-batch", CanvasID: quote.CanvasID, CanvasRevision: quote.CanvasRevision}
	for index, item := range f.items {
		request.Items = append(request.Items, UpscaleBatchRequestItem{UpscaleBatchItem: item, RateRevision: quote.Items[index].Pricing.RateRevision, QuoteHash: quote.Items[index].QuoteHash})
	}
	return quote, request
}

func (f *upscaleBatchFixture) assertEmpty(t *testing.T) {
	t.Helper()
	for name, query := range map[string]*gorm.DB{
		"tasks":        f.db.Model(&model.Task{}).Where("user_id = ?", f.group.ID),
		"charges":      f.db.Model(&model.TeamGenerationCharge{}).Where("team_id = ?", f.group.ID),
		"bindings":     f.db.Model(&model.TeamUpscaleSubmission{}).Where("team_id = ?", f.group.ID),
		"receipts":     f.db.Model(&model.TeamGenerationBatch{}).Where("team_id = ?", f.group.ID),
		"reservations": f.db.Model(&model.TeamPointEvent{}).Where("team_id = ? AND kind = ?", f.group.ID, "reserve"),
	} {
		var count int64
		if err := query.Count(&count).Error; err != nil || count != 0 {
			t.Fatalf("%s after failed batch: %d %v", name, count, err)
		}
	}
	var account model.TeamPointAccount
	var canvas model.CanvasProject
	if err := f.db.First(&account, "team_id = ?", f.group.ID).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.db.First(&canvas, "id = ? AND user_id = ?", "canvas", f.group.ID).Error; err != nil {
		t.Fatal(err)
	}
	if account.Balance != 100 || canvas.Revision != 1 || canvas.PayloadJSON != f.original {
		t.Fatalf("failed batch changed account or canvas: balance=%d revision=%d", account.Balance, canvas.Revision)
	}
}

type upscaleBatchMutatingBinder struct {
	base   *upscaleFixtureBinder
	mutate func()
}

type upscaleBatchMutatingDomain struct {
	*upscaleFixtureDomain
	mutate func()
}

func (b *upscaleBatchMutatingBinder) BindDomain(tx *gorm.DB) operations.Domain {
	return &upscaleBatchMutatingDomain{upscaleFixtureDomain: &upscaleFixtureDomain{tx: tx, binder: b.base}, mutate: b.mutate}
}

func (d *upscaleBatchMutatingDomain) CreateTeamUpscaleTask(teamID string, spec operations.TeamUpscaleTask) (*model.Task, error) {
	task, err := d.upscaleFixtureDomain.CreateTeamUpscaleTask(teamID, spec)
	if err == nil && spec.OutputNodeID == "output" {
		d.mutate()
	}
	return task, err
}

func TestTeamUpscaleBatchAtomicSourcesAndLimits(t *testing.T) {
	f := makeUpscaleBatchFixture(t)
	ctx := context.Background()
	quoteRequest := UpscaleBatchQuoteRequest{CanvasID: "canvas", Items: f.items}
	if _, err := f.generation.QuoteUpscaleBatch(ctx, f.viewer, quoteRequest); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer quoted: %v", err)
	}
	if _, err := f.generation.QuoteUpscaleBatch(ctx, f.editor, quoteRequest); !errors.Is(err, points.ErrUpscaleRateNotConfigured) {
		t.Fatalf("unpriced batch quoted: %v", err)
	}
	if _, err := points.New(f.db).SaveUpscaleRates(0, []points.UpscaleRate{upscaleRate(6, 8), upscaleRate(8, 12)}, "owner"); err != nil {
		t.Fatal(err)
	}
	quote, request := f.quote(t)
	if quote.CanvasRevision != 1 || quote.TotalPoints != 20 || len(quote.Items) != 2 || quote.Items[0].Pricing.SourceWidth != 3 || quote.Items[0].Pricing.SourceHeight != 2 || quote.Items[1].Pricing.SourceWidth != 4 || quote.Items[1].Pricing.SourceHeight != 2 || quote.Items[0].Pricing.Points != 8 || quote.Items[1].Pricing.Points != 12 {
		t.Fatalf("incorrect quote: %+v", quote)
	}
	encoded, _ := json.Marshal(quote)
	if strings.Contains(string(encoded), "apiCost") || strings.Contains(string(encoded), "400000") {
		t.Fatalf("quote exposed owner cost: %s", encoded)
	}
	member, err := f.service.Authenticate(f.editor)
	if err != nil {
		t.Fatal(err)
	}
	limit := int64(19)
	if err := f.service.SetMemberPointLimit(f.group.ID, member.ID, f.owner, &limit, 0); err != nil {
		t.Fatal(err)
	}
	if _, err := f.generation.SubmitUpscaleBatch(ctx, f.editor, request); !errors.Is(err, ErrGenerationQuota) {
		t.Fatalf("member limit ignored: %v", err)
	}
	if err := f.service.SetMemberPointLimit(f.group.ID, member.ID, f.owner, nil, 1); err != nil {
		t.Fatal(err)
	}
	if err := f.db.Model(&model.TeamPointAccount{}).Where("team_id = ?", f.group.ID).Update("balance", 19).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := f.generation.SubmitUpscaleBatch(ctx, f.editor, request); !errors.Is(err, ErrGenerationFunds) {
		t.Fatalf("insufficient batch balance accepted: %v", err)
	}
	if err := f.db.Model(&model.TeamPointAccount{}).Where("team_id = ?", f.group.ID).Update("balance", 100).Error; err != nil {
		t.Fatal(err)
	}
	stale := request
	stale.CanvasRevision++
	if _, err := f.generation.SubmitUpscaleBatch(ctx, f.editor, stale); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("stale canvas accepted: %v", err)
	}
	if _, err := points.New(f.db).SaveUpscaleRates(1, []points.UpscaleRate{upscaleRate(6, 8), upscaleRate(8, 13)}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, err := f.generation.SubmitUpscaleBatch(ctx, f.editor, request); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("stale rates accepted: %v", err)
	}
	_, request = f.quote(t)
	img := image.NewNRGBA(image.Rect(0, 0, 4, 2))
	img.Set(1, 1, color.NRGBA{G: 210, A: 255})
	var changed bytes.Buffer
	if err := jpeg.Encode(&changed, img, nil); err != nil {
		t.Fatal(err)
	}
	f.binder.data["source-2"] = changed.Bytes()
	if _, err := f.generation.SubmitUpscaleBatch(ctx, f.editor, request); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("changed second source accepted: %v", err)
	}
	f.binder.data["source-2"] = f.second
	f.assertEmpty(t)
	mutating := NewGeneration(f.db, &upscaleBatchMutatingBinder{base: f.binder, mutate: func() { f.binder.data["source-2"] = changed.Bytes() }}, nil)
	if _, err := mutating.SubmitUpscaleBatch(ctx, f.editor, request); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("source changed inside transaction accepted: %v", err)
	}
	f.binder.data["source-2"] = f.second
	f.assertEmpty(t)
	if err := f.db.Exec(`CREATE TRIGGER fail_upscale_second BEFORE INSERT ON dxtv_team_generation_charges WHEN NEW.node_id = 'output-2' BEGIN SELECT RAISE(ABORT, 'fixture failure'); END`).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := f.generation.SubmitUpscaleBatch(ctx, f.editor, request); err == nil {
		t.Fatal("second admission failure was accepted")
	}
	f.assertEmpty(t)
}

func TestTeamUpscaleBatchConcurrentReplayAndScope(t *testing.T) {
	f := makeUpscaleBatchFixture(t)
	if _, err := points.New(f.db).SaveUpscaleRates(0, []points.UpscaleRate{upscaleRate(6, 8), upscaleRate(8, 12)}, "owner"); err != nil {
		t.Fatal(err)
	}
	_, request := f.quote(t)
	ctx := context.Background()
	var wg sync.WaitGroup
	type outcome struct {
		result UpscaleBatchResult
		err    error
	}
	responses := make(chan outcome, 4)
	for range 4 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			result, err := f.generation.SubmitUpscaleBatch(ctx, f.editor, request)
			responses <- outcome{result, err}
		}()
	}
	wg.Wait()
	close(responses)
	var original []model.TeamGenerationCharge
	var created int
	for response := range responses {
		if response.err != nil || response.result.Points != 20 || len(response.result.Charges) != 2 {
			t.Fatalf("concurrent submit: %+v %v", response.result, response.err)
		}
		if !response.result.Replayed {
			created++
		}
		if original == nil {
			original = response.result.Charges
		}
		for i := range original {
			if original[i].ID != response.result.Charges[i].ID || original[i].TaskID != response.result.Charges[i].TaskID {
				t.Fatal("concurrent calls returned different tasks")
			}
		}
	}
	if created != 1 {
		t.Fatalf("created %d batches", created)
	}
	var account model.TeamPointAccount
	if err := f.db.First(&account, "team_id = ?", f.group.ID).Error; err != nil {
		t.Fatal(err)
	}
	if account.Balance != 80 {
		t.Fatalf("balance %d", account.Balance)
	}
	for index, charge := range original {
		var binding model.TeamUpscaleSubmission
		if err := f.db.First(&binding, "task_id = ?", charge.TaskID).Error; err != nil {
			t.Fatal(err)
		}
		source := f.binder.data[binding.ResourceID]
		digest := sha256.Sum256(source)
		if binding.SourceSHA256 != hex.EncodeToString(digest[:]) || binding.OutputNodeID != f.items[index].OutputNodeID || binding.SourceNodeID != f.items[index].SourceNodeID || binding.SourceSize != int64(len(source)) {
			t.Fatalf("wrong frozen item: %+v", binding)
		}
	}
	lookup, err := f.generation.UpscaleBatchByOperation(ctx, f.editor, request.OperationID)
	if err != nil || !lookup.Replayed || len(lookup.Charges) != 2 || lookup.Charges[0].ID != original[0].ID || lookup.Charges[1].ID != original[1].ID {
		t.Fatalf("original lookup: %+v %v", lookup, err)
	}
	changed := request
	changed.Items = append([]UpscaleBatchRequestItem(nil), request.Items...)
	changed.Items[0].QuoteHash = strings.Repeat("0", 64)
	if _, err := f.generation.SubmitUpscaleBatch(ctx, f.editor, changed); !errors.Is(err, ErrPointOperationConflict) {
		t.Fatalf("changed replay: %v", err)
	}
	_, invite, err := f.service.Invite(f.group.ID, f.owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, other, err := f.service.Join(invite, "other-batch-editor", "other", "synthetic-password")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := f.generation.UpscaleBatchByOperation(ctx, other, request.OperationID); !errors.Is(err, ErrForbidden) {
		t.Fatalf("other member read batch: %v", err)
	}
	if _, err := f.generation.SubmitUpscaleBatch(ctx, other, request); !errors.Is(err, ErrPointOperationConflict) {
		t.Fatalf("other member replayed batch: %v", err)
	}
	_, adminInvite, err := f.service.Invite(f.group.ID, f.owner, RoleAdmin, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, admin, err := f.service.Join(adminInvite, "other-batch-admin", "admin", "synthetic-password")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := f.generation.UpscaleBatchByOperation(ctx, admin, request.OperationID); !errors.Is(err, ErrForbidden) {
		t.Fatalf("another admin read batch: %v", err)
	}
	if _, err := f.generation.UpscaleBatchByOperation(ctx, f.viewer, request.OperationID); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer read batch: %v", err)
	}
	foreign, err := f.service.Create("owner", "other team")
	if err != nil {
		t.Fatal(err)
	}
	_, invite, err = f.service.Invite(foreign.ID, f.owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, foreignToken, err := f.service.Join(invite, "foreign-batch", "foreign", "synthetic-password")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := f.generation.UpscaleBatchByOperation(ctx, foreignToken, request.OperationID); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("foreign team read batch: %v", err)
	}
	generic := GenerationBatchRequest{OperationID: upscaleBatchKey(f.group.ID, request.OperationID), CanvasID: "canvas", CanvasRevision: 1, Items: []GenerationBatchItem{{NodeID: "output", Count: 1}}}
	if _, err := f.generation.SubmitBatch(f.editor, generic); !errors.Is(err, ErrPointOperationConflict) {
		t.Fatalf("generic batch interpreted upscale receipt: %v", err)
	}
	ids, _ := json.Marshal([]string{original[0].ID})
	for _, receipt := range []model.TeamGenerationBatch{
		{ID: "generic-receipt", TeamID: f.group.ID, MemberID: original[0].MemberID, OperationID: "ordinary", RequestHash: "generic", CanvasID: "canvas", Points: original[0].Points, ChargeIDs: string(ids)},
		{ID: "foreign-receipt", TeamID: f.group.ID, MemberID: original[0].MemberID, OperationID: upscaleBatchKey(f.group.ID, "foreign-receipt"), RequestHash: "generic", CanvasID: "canvas", Points: original[0].Points, ChargeIDs: string(ids)},
	} {
		if err := f.db.Create(&receipt).Error; err != nil {
			t.Fatal(err)
		}
	}
	if _, err := f.generation.UpscaleBatchByOperation(ctx, f.editor, "ordinary"); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("ordinary receipt interpreted as upscale: %v", err)
	}
	if _, err := f.generation.UpscaleBatchByOperation(ctx, f.editor, "foreign-receipt"); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("unrelated charge interpreted as batch: %v", err)
	}
	var tasks, charges, reserves int64
	f.db.Model(&model.Task{}).Where("user_id = ?", f.group.ID).Count(&tasks)
	f.db.Model(&model.TeamGenerationCharge{}).Where("team_id = ?", f.group.ID).Count(&charges)
	f.db.Model(&model.TeamPointEvent{}).Where("team_id = ? AND kind = ?", f.group.ID, "reserve").Count(&reserves)
	if tasks != 2 || charges != 2 || reserves != 2 {
		t.Fatalf("lookup or replay created work: tasks=%d charges=%d reserves=%d", tasks, charges, reserves)
	}
}
