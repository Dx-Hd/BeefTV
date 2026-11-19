package team

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"image"
	"image/color"
	"image/jpeg"
	"image/png"
	"io"
	"strings"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"

	"gorm.io/gorm"
)

type upscaleFixtureBinder struct {
	data map[string][]byte
}

type upscaleFixtureDomain struct {
	operations.Domain
	tx     *gorm.DB
	binder *upscaleFixtureBinder
}

func (b *upscaleFixtureBinder) BindDomain(tx *gorm.DB) operations.Domain {
	return &upscaleFixtureDomain{tx: tx, binder: b}
}

func (d *upscaleFixtureDomain) UserCanvasProject(userID, id string) (json.RawMessage, error) {
	var canvas model.CanvasProject
	if err := d.tx.Where("id = ? AND user_id = ?", id, userID).First(&canvas).Error; err != nil {
		return nil, err
	}
	return json.RawMessage(canvas.PayloadJSON), nil
}

func (d *upscaleFixtureDomain) OpenMediaResource(_ context.Context, userID, resourceID string) (io.ReadCloser, error) {
	var resource model.Resource
	if err := d.tx.Where("id = ? AND user_id = ? AND status = ?", resourceID, userID, model.ResourceStatusReady).First(&resource).Error; err != nil {
		return nil, err
	}
	return io.NopCloser(bytes.NewReader(d.binder.data[resourceID])), nil
}

func (d *upscaleFixtureDomain) CreateTeamUpscaleTask(teamID string, spec operations.TeamUpscaleTask) (*model.Task, error) {
	format := spec.OutputFormat
	if spec.MediaType == "video" {
		format = ""
	}
	input := generation.Input{Mode: spec.MediaType, Prompt: "AI 超分", Config: generation.Config{CredentialRef: beeftv.CredentialRef, MediaProtocolVersion: beeftv.MediaProtocolVersion, Model: spec.ModelID}, Upscale: &generation.UpscaleOptions{Factor: spec.Scale, OutputFormat: format}, Metadata: map[string]any{"nodeId": spec.OutputNodeID, "clientOperationId": spec.OperationKey, "operation": "media.upscale.topaz"}}
	media := []generation.Media{{ID: spec.SourceNodeID, StorageKey: "resource:" + spec.ResourceID, MimeType: spec.SourceMIME, Width: int(spec.SourceWidth), Height: int(spec.SourceHeight), DurationMs: spec.SourceDurationMs}}
	if spec.MediaType == "image" {
		input.ReferenceImages = media
	} else {
		input.ReferenceVideos = media
	}
	raw, _ := json.Marshal(input)
	task := model.Task{ID: "task-" + spec.OutputNodeID, UserID: teamID, ProjectID: spec.CanvasID, Type: "canvas_" + spec.MediaType, Operation: "media.upscale.topaz", Status: model.TaskStatusQueued, RouteRun: 1, InputJSON: string(raw)}
	if err := d.tx.Create(&task).Error; err != nil {
		return nil, err
	}
	var canvas model.CanvasProject
	if err := d.tx.Where("id = ? AND user_id = ?", spec.CanvasID, teamID).First(&canvas).Error; err != nil {
		return nil, err
	}
	var doc map[string]any
	if err := json.Unmarshal([]byte(canvas.PayloadJSON), &doc); err != nil {
		return nil, err
	}
	for _, node := range doc["nodes"].([]any) {
		item := node.(map[string]any)
		if item["id"] == spec.OutputNodeID {
			item["metadata"] = map[string]any{"taskId": task.ID, "status": "loading"}
		}
	}
	doc["revision"] = spec.CanvasRevision + 1
	encoded, _ := json.Marshal(doc)
	result := d.tx.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ? AND revision = ?", spec.CanvasID, teamID, spec.CanvasRevision).Updates(map[string]any{"payload_json": string(encoded), "revision": spec.CanvasRevision + 1})
	if result.Error != nil || result.RowsAffected != 1 {
		return nil, ErrGenerationChanged
	}
	return &task, nil
}

func upscaleFixture(t *testing.T) (*Generation, *Service, *gorm.DB, model.Team, Principal, string, string, *upscaleFixtureBinder) {
	t.Helper()
	svc, db, group, owner := fixture(t)
	if err := db.AutoMigrate(&model.TeamUpscaleSubmission{}); err != nil {
		t.Fatal(err)
	}
	join := func(role string, login string) string {
		_, invite, err := svc.Invite(group.ID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		_, token, err := svc.Join(invite, login, login, "synthetic-passphrase")
		if err != nil {
			t.Fatal(err)
		}
		return token
	}
	editor, viewer := join(RoleEditor, "upscale-editor"), join(RoleViewer, "upscale-viewer")
	if _, _, err := svc.GrantPoints(group.ID, owner, "initial", 100, ""); err != nil {
		t.Fatal(err)
	}
	var imageBytes bytes.Buffer
	if err := png.Encode(&imageBytes, image.NewNRGBA(image.Rect(0, 0, 3, 2))); err != nil {
		t.Fatal(err)
	}
	binder := &upscaleFixtureBinder{data: map[string][]byte{"source": imageBytes.Bytes()}}
	resource := model.Resource{ID: "source", UserID: group.ID, Kind: "image", Status: model.ResourceStatusReady, MimeType: "image/png", Width: 1, Height: 1, Size: 1}
	if err := db.Create(&resource).Error; err != nil {
		t.Fatal(err)
	}
	raw := `{"id":"canvas","revision":1,"nodes":[{"id":"source-node","type":"image","metadata":{"status":"success","storageKey":"resource:source"}},{"id":"processor","type":"upscale","metadata":{"upscale":{"channelId":"beeftv","scale":2,"image":{"mode":"precision","model":"Standard V2","outputFormat":"png"}}}},{"id":"output","type":"image","metadata":{}}],"connections":[{"fromNodeId":"source-node","toNodeId":"processor"},{"fromNodeId":"processor","toNodeId":"output"}]}`
	if err := db.Create(&model.CanvasProject{ID: "canvas", UserID: group.ID, Revision: 1, PayloadJSON: raw}).Error; err != nil {
		t.Fatal(err)
	}
	return NewGeneration(db, binder, nil), svc, db, group, owner, editor, viewer, binder
}

func upscaleTarget() UpscaleTarget {
	return UpscaleTarget{CanvasID: "canvas", ProcessorNodeID: "processor", SourceNodeID: "source-node", OutputNodeID: "output"}
}

func upscaleRate(maxPixels int64, price int64) points.UpscaleRate {
	return points.UpscaleRate{MediaType: "image", Mode: "precision", Model: "Standard V2", Scale: 2, OutputFormat: "png", MaxSourcePixels: maxPixels, PointsPerUnit: price, APICostMicros: 400000}
}

func TestTeamUpscaleQuoteAndAtomicAdmission(t *testing.T) {
	g, svc, db, group, owner, editor, viewer, binder := upscaleFixture(t)
	_, invitation, err := svc.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, otherEditor, err := svc.Join(invitation, "other-editor", "other", "synthetic-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	ctx := context.Background()
	if _, err := g.QuoteUpscale(ctx, viewer, upscaleTarget()); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer quote: %v", err)
	}
	if _, err := g.QuoteUpscale(ctx, editor, upscaleTarget()); !errors.Is(err, points.ErrUpscaleRateNotConfigured) {
		t.Fatalf("unpriced quote: %v", err)
	}
	if _, err := points.New(db).SaveUpscaleRates(0, []points.UpscaleRate{upscaleRate(5, 1), upscaleRate(6, 8)}, "owner"); err != nil {
		t.Fatal(err)
	}
	quote, err := g.QuoteUpscale(ctx, editor, upscaleTarget())
	if err != nil || quote.Pricing.SourceWidth != 3 || quote.Pricing.SourceHeight != 2 || quote.Pricing.Points != 8 {
		t.Fatalf("quote trusted forged metadata: %+v %v", quote, err)
	}
	encoded, _ := json.Marshal(quote)
	if strings.Contains(string(encoded), "400000") || strings.Contains(string(encoded), "apiCost") {
		t.Fatalf("member quote exposed cost: %s", encoded)
	}
	request := UpscaleRequest{UpscaleTarget: upscaleTarget(), OperationID: "original-op", CanvasRevision: quote.CanvasRevision, RateRevision: quote.Pricing.RateRevision, QuoteHash: quote.QuoteHash}
	if _, err := points.New(db).SaveUpscaleRates(1, []points.UpscaleRate{upscaleRate(6, 9)}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := g.SubmitUpscale(ctx, editor, request); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("changed price confirmed: %v", err)
	}
	var tasks, charges int64
	db.Model(&model.Task{}).Where("user_id = ?", group.ID).Count(&tasks)
	db.Model(&model.TeamGenerationCharge{}).Where("team_id = ?", group.ID).Count(&charges)
	if tasks != 0 || charges != 0 {
		t.Fatalf("stale confirmation persisted task/charge: %d/%d", tasks, charges)
	}
	quote, err = g.QuoteUpscale(ctx, editor, upscaleTarget())
	if err != nil {
		t.Fatal(err)
	}
	request.CanvasRevision, request.RateRevision, request.QuoteHash = quote.CanvasRevision, quote.Pricing.RateRevision, quote.QuoteHash
	original := append([]byte{}, binder.data["source"]...)
	binder.data["source"] = append(original, 0)
	if _, _, err := g.SubmitUpscale(ctx, editor, request); !errors.Is(err, generation.ErrTeamUpscaleSource) {
		t.Fatalf("invalid changed source accepted: %v", err)
	}
	changed := image.NewNRGBA(image.Rect(0, 0, 3, 2))
	changed.Set(1, 1, color.NRGBA{R: 255, A: 255})
	var changedBytes bytes.Buffer
	if err := png.Encode(&changedBytes, changed); err != nil {
		t.Fatal(err)
	}
	binder.data["source"] = changedBytes.Bytes()
	if _, _, err := g.SubmitUpscale(ctx, editor, request); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("same-size changed source accepted: %v", err)
	}
	binder.data["source"] = original
	charge, replay, err := g.SubmitUpscale(ctx, editor, request)
	if err != nil || replay || charge.Points != 9 || charge.Kind != "upscale" {
		t.Fatalf("submit: %+v %v %v", charge, replay, err)
	}
	again, replay, err := g.SubmitUpscale(ctx, editor, request)
	if err != nil || !replay || again.ID != charge.ID {
		t.Fatalf("original operation replay: %+v %v %v", again, replay, err)
	}
	if _, err := g.UpscaleByOperation(otherEditor, request.OperationID); !errors.Is(err, ErrForbidden) {
		t.Fatalf("another member read original operation: %v", err)
	}
	if _, _, err := g.SubmitUpscale(ctx, otherEditor, request); !errors.Is(err, ErrPointOperationConflict) {
		t.Fatalf("another member replayed operation: %v", err)
	}
	var account model.TeamPointAccount
	var binding model.TeamUpscaleSubmission
	if err := db.First(&account, "team_id = ?", group.ID).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.First(&binding, "task_id = ?", charge.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	if account.Balance != 91 || binding.SourceWidth != 3 || binding.SourceHeight != 2 || binding.SourceSHA256 == "" || binding.ChargeFingerprint != model.TeamGenerationChargeFingerprint(charge) {
		t.Fatalf("admission not frozen: account=%+v binding=%+v", account, binding)
	}
}

func TestTeamUpscaleJPEGAndWebPQuoteFreezeAndReplay(t *testing.T) {
	jpegBytes := func(red uint8) []byte {
		img := image.NewNRGBA(image.Rect(0, 0, 3, 2))
		img.Set(1, 1, color.NRGBA{R: red, A: 255})
		var encoded bytes.Buffer
		if err := jpeg.Encode(&encoded, img, &jpeg.Options{Quality: 85}); err != nil {
			t.Fatal(err)
		}
		return encoded.Bytes()
	}
	webpBytes := func(value string) []byte {
		data, err := base64.StdEncoding.DecodeString(value)
		if err != nil {
			t.Fatal(err)
		}
		return data
	}
	for _, tc := range []struct {
		name, mime    string
		data, changed []byte
	}{
		{"jpeg", "image/jpeg", jpegBytes(220), jpegBytes(40)},
		{"webp", "image/webp", webpBytes("UklGRjoAAABXRUJQVlA4IC4AAADQAQCdASoDAAIAAUAmJaACdLoB+AADsAD+6Wkf+YJX5Budf/2ln60P60P+XAAA"), webpBytes("UklGRmQAAABXRUJQVlA4WAoAAAAQAAAAAgAAAQAAQUxQSAcAAAAAgIAAgIAAAFZQOCA2AAAA0AEAnQEqAwACAAFAJiWYAnRHAGSAA1AA/vKpffw2DyC1gg8h94f80RTO6Ex6Z/5oimd0AAAA")},
	} {
		t.Run(tc.name, func(t *testing.T) {
			g, _, db, group, _, editor, viewer, binder := upscaleFixture(t)
			binder.data["source"] = tc.data
			if err := db.Model(&model.Resource{}).Where("id = ?", "source").Updates(map[string]any{"mime_type": tc.mime, "width": 999, "height": 999}).Error; err != nil {
				t.Fatal(err)
			}
			ctx := context.Background()
			if _, err := g.QuoteUpscale(ctx, viewer, upscaleTarget()); !errors.Is(err, ErrForbidden) {
				t.Fatalf("viewer quote: %v", err)
			}
			if _, err := g.QuoteUpscale(ctx, editor, upscaleTarget()); !errors.Is(err, points.ErrUpscaleRateNotConfigured) {
				t.Fatalf("unpriced quote: %v", err)
			}
			if _, err := points.New(db).SaveUpscaleRates(0, []points.UpscaleRate{upscaleRate(5, 1), upscaleRate(6, 8)}, "owner"); err != nil {
				t.Fatal(err)
			}
			quote, err := g.QuoteUpscale(ctx, editor, upscaleTarget())
			if err != nil || quote.Pricing.SourceWidth != 3 || quote.Pricing.SourceHeight != 2 || quote.Pricing.Points != 8 {
				t.Fatalf("quote did not use decoded dimensions: %+v %v", quote, err)
			}
			request := UpscaleRequest{UpscaleTarget: upscaleTarget(), OperationID: "format-operation", CanvasRevision: quote.CanvasRevision, RateRevision: quote.Pricing.RateRevision, QuoteHash: quote.QuoteHash}
			binder.data["source"] = tc.changed
			if _, _, err := g.SubmitUpscale(ctx, editor, request); !errors.Is(err, ErrGenerationChanged) {
				t.Fatalf("same-size changed bytes accepted: %v", err)
			}
			binder.data["source"] = tc.data
			charge, replayed, err := g.SubmitUpscale(ctx, editor, request)
			if err != nil || replayed || charge.Points != 8 {
				t.Fatalf("submit: %+v %v %v", charge, replayed, err)
			}
			if again, replayed, err := g.SubmitUpscale(ctx, editor, request); err != nil || !replayed || again.ID != charge.ID {
				t.Fatalf("original operation replay: %+v %v %v", again, replayed, err)
			}
			var binding model.TeamUpscaleSubmission
			var account model.TeamPointAccount
			if err := db.First(&binding, "task_id = ?", charge.TaskID).Error; err != nil {
				t.Fatal(err)
			}
			if err := db.First(&account, "team_id = ?", group.ID).Error; err != nil {
				t.Fatal(err)
			}
			digest := sha256.Sum256(tc.data)
			if binding.SourceMIME != tc.mime || binding.SourceSHA256 != hex.EncodeToString(digest[:]) || binding.SourceSize != int64(len(tc.data)) || binding.SourceWidth != 3 || binding.SourceHeight != 2 || account.Balance != 92 {
				t.Fatalf("format source was not frozen: %+v balance=%d", binding, account.Balance)
			}
		})
	}
}

func TestTeamUpscaleRejectsForeignAndPendingResource(t *testing.T) {
	g, _, db, group, _, editor, _, _ := upscaleFixture(t)
	if _, err := points.New(db).SaveUpscaleRates(0, []points.UpscaleRate{upscaleRate(6, 8)}, "owner"); err != nil {
		t.Fatal(err)
	}
	for _, change := range []map[string]any{{"user_id": "another-team"}, {"user_id": group.ID, "status": model.ResourceStatusPending}} {
		if err := db.Model(&model.Resource{}).Where("id = ?", "source").Updates(change).Error; err != nil {
			t.Fatal(err)
		}
		if _, err := g.QuoteUpscale(context.Background(), editor, upscaleTarget()); !errors.Is(err, ErrGenerationMode) {
			t.Fatalf("foreign or pending resource accepted: %v", err)
		}
	}
}

func TestTeamUpscaleConcurrentOriginalOperationCannotChargeTwice(t *testing.T) {
	g, _, db, group, _, editor, _, _ := upscaleFixture(t)
	if _, err := points.New(db).SaveUpscaleRates(0, []points.UpscaleRate{upscaleRate(6, 8)}, "owner"); err != nil {
		t.Fatal(err)
	}
	quote, err := g.QuoteUpscale(context.Background(), editor, upscaleTarget())
	if err != nil {
		t.Fatal(err)
	}
	request := UpscaleRequest{UpscaleTarget: upscaleTarget(), OperationID: "same-op", CanvasRevision: quote.CanvasRevision, RateRevision: quote.Pricing.RateRevision, QuoteHash: quote.QuoteHash}
	var wg sync.WaitGroup
	results := make(chan error, 2)
	for i := 0; i < 2; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			_, _, err := g.SubmitUpscale(context.Background(), editor, request)
			results <- err
		}()
	}
	wg.Wait()
	close(results)
	for err := range results {
		if err != nil && !strings.Contains(strings.ToLower(fmt.Sprint(err)), "locked") {
			t.Fatal(err)
		}
	}
	if _, _, err := g.SubmitUpscale(context.Background(), editor, request); err != nil {
		t.Fatalf("retry original operation: %v", err)
	}
	var count int64
	var account model.TeamPointAccount
	db.Model(&model.TeamGenerationCharge{}).Where("team_id = ?", group.ID).Count(&count)
	if err := db.First(&account, "team_id = ?", group.ID).Error; err != nil {
		t.Fatal(err)
	}
	if count != 1 || account.Balance != 92 {
		t.Fatalf("duplicate charge: count=%d balance=%d", count, account.Balance)
	}
}
