package team

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/artcritique"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/textreplay"

	"gorm.io/gorm"
)

type artCritiqueLifecycleBinder struct {
	base     operations.DomainBinder
	endpoint string
	revision *int64
}

type artCritiqueLifecycleDomain struct {
	operations.Domain
	endpoint string
	revision *int64
}

func (b artCritiqueLifecycleBinder) BindDomain(tx *gorm.DB) operations.Domain {
	return &artCritiqueLifecycleDomain{Domain: b.base.BindDomain(tx), endpoint: b.endpoint, revision: b.revision}
}

func (d *artCritiqueLifecycleDomain) TeamTextModel(key string) (generation.Config, int64, error) {
	if key != "fixture::vision" {
		return generation.Config{}, 0, ErrGenerationMode
	}
	return generation.Config{ChannelID: "fixture", Model: "vision", InterfaceType: "chat-completion", BaseURL: d.endpoint, APIKey: "fixture-key"}, *d.revision, nil
}

func artCritiqueFixtureText(t *testing.T, stage string) string {
	t.Helper()
	data, err := os.ReadFile("art_critique_test_texts.json")
	if err != nil {
		t.Fatal(err)
	}
	var texts map[string]string
	if json.Unmarshal(data, &texts) != nil || texts[stage] == "" {
		t.Fatalf("missing fixture prompt %s", stage)
	}
	return texts[stage]
}

type artCritiqueForbiddenTasks struct{ calls int }

func (s *artCritiqueForbiddenTasks) Get(string, string) (*model.Task, error) {
	s.calls++
	return nil, ErrGenerationReview
}

func (s *artCritiqueForbiddenTasks) Cancel(context.Context, string, string) (*model.Task, error) {
	s.calls++
	return nil, ErrGenerationReview
}

func (s *artCritiqueForbiddenTasks) ResumeSucceededDelivery(context.Context, string, string, int) (*model.Task, error) {
	s.calls++
	return nil, ErrGenerationReview
}

type artCritiqueLifecycleFixture struct {
	service              *Service
	db                   *gorm.DB
	workspace            *CanvasWorkspace
	generator            *Generation
	team                 model.Team
	owner                Principal
	member               model.TeamMember
	token, other, viewer string
	request              ArtCritiqueStageRequest
	rate                 points.ArtCritiqueRate
	revision             *int64
}

func newArtCritiqueLifecycleFixture(t *testing.T, endpoint string) artCritiqueLifecycleFixture {
	t.Helper()
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	service, db, group, owner := fixture(t)
	if err := db.AutoMigrate(&artcritique.Run{}, &artcritique.Stage{}); err != nil {
		t.Fatal(err)
	}
	member, token := workflowRunMember(t, service, group.ID, owner, "lifecycle-editor", RoleEditor)
	_, other := workflowRunMember(t, service, group.ID, owner, "lifecycle-other", RoleEditor)
	_, viewer := workflowRunMember(t, service, group.ID, owner, "lifecycle-viewer", RoleViewer)
	local := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	workspace := NewCanvasWorkspace(db, local.CanvasService(), local.ResourceService(), local)
	data := artCritiqueTestPNG(t, 25)
	resource, err := local.ResourceService().UploadLocalFile(group.ID, "fixture.png", int64(len(data)), "image", 2, 2, 0, bytes.NewReader(data))
	if err != nil {
		t.Fatal(err)
	}
	asset, _ := json.Marshal(map[string]any{"id": "lifecycle-asset", "kind": "image", "title": "测试", "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + resource.ID, "width": 2, "height": 2, "bytes": len(data), "mimeType": "image/png"}})
	if _, err := workspace.CreateAsset(token, asset); err != nil {
		t.Fatal(err)
	}
	doc, _ := json.Marshal(map[string]any{"id": "lifecycle-canvas", "revision": 0, "title": "测试", "nodes": []any{
		map[string]any{"id": "source", "type": "image", "title": "fixture", "metadata": map[string]any{"storageKey": "resource:" + resource.ID, "assetId": "lifecycle-asset"}},
		map[string]any{"id": "critique", "type": "ai-art-critique", "metadata": map[string]any{}},
	}, "connections": []any{map[string]any{"id": "edge", "fromNodeId": "source", "toNodeId": "critique"}}})
	created, err := workspace.CreateCanvas(token, doc)
	if err != nil {
		t.Fatal(err)
	}
	revision := int64(1)
	generator := NewGeneration(db, artCritiqueLifecycleBinder{base: local, endpoint: endpoint, revision: &revision}, nil)
	rate := points.ArtCritiqueRate{ModelKey: "fixture::vision", Stage: "analyze_art_scene", PointsPerCall: 5, APICostMicros: 123456, MaxOutputTokens: 1000, MaxRequestBytes: 100000, MaxImageBytes: 10000, MaxImagePixels: 100}
	rates := make([]points.ArtCritiqueRate, 0, len(artCritiqueStageOrder))
	for _, name := range artCritiqueStageOrder {
		copy := rate
		copy.Stage = name
		rates = append(rates, copy)
	}
	if _, err := points.New(db).SaveArtCritiqueRates(0, rates, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := service.GrantPoints(group.ID, owner, "fixture-funds", 30, ""); err != nil {
		t.Fatal(err)
	}
	if !loadArtCritiqueContract() {
		t.Fatal("invalid critique contract")
	}
	canonical := artCritiqueContract.Stages["analyze_art_scene"]
	request := ArtCritiqueStageRequest{OperationID: "run:analyze_art_scene", CanvasID: "lifecycle-canvas", CanvasRevision: created.Revision, NodeID: "critique", SourceNodeID: "source", ModelKey: "fixture::vision", Stage: "analyze_art_scene", System: canonical.System, Text: artCritiqueFixtureText(t, "analyze_art_scene"), Tool: canonical.Tool, MaxOutputTokens: 100}
	return artCritiqueLifecycleFixture{service: service, db: db, workspace: workspace, generator: generator, team: group, owner: owner, member: member, token: token, other: other, viewer: viewer, request: request, rate: rate, revision: &revision}
}

func (f artCritiqueLifecycleFixture) quote(t *testing.T, request ArtCritiqueStageRequest) ArtCritiqueStageQuote {
	t.Helper()
	quote, err := f.workspace.QuoteArtCritiqueStage(f.token, f.generator, request)
	if err != nil {
		t.Fatal(err)
	}
	return quote
}

func (f artCritiqueLifecycleFixture) balance(t *testing.T) int64 {
	t.Helper()
	var account model.TeamPointAccount
	if err := f.db.First(&account, "team_id = ?", f.team.ID).Error; err != nil {
		t.Fatal(err)
	}
	return account.Balance
}

func artCritiqueToolFor(stage string) json.RawMessage {
	if !loadArtCritiqueContract() {
		return nil
	}
	return artCritiqueContract.Stages[stage].Tool
}

func TestArtCritiqueLifecycleReservesOnceAndSettlesOnlyReceived(t *testing.T) {
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		data, _ := io.ReadAll(r.Body)
		var body struct {
			ToolChoice struct {
				Function struct {
					Name string `json:"name"`
				} `json:"function"`
			} `json:"tool_choice"`
		}
		if json.Unmarshal(data, &body) != nil || !bytes.Contains(data, []byte(`"image_url"`)) || r.Header.Get("Authorization") != "Bearer fixture-key" {
			t.Error("fixture model received invalid request")
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = fmt.Fprintf(w, `{"choices":[{"finish_reason":"tool_calls","message":{"content":null,"tool_calls":[{"id":"fake","type":"function","function":{"name":%q,"arguments":"{}"}}]}}]}`, body.ToolChoice.Function.Name)
	}))
	defer server.Close()
	f := newArtCritiqueLifecycleFixture(t, server.URL)
	models, err := f.generator.ArtCritiqueModels(f.viewer)
	if err != nil || len(models) != 1 || len(models[0].Stages) != 9 {
		t.Fatalf("member model listing: %+v %v", models, err)
	}
	modelJSON, _ := json.Marshal(models)
	if bytes.Contains(modelJSON, []byte("fixture-key")) || bytes.Contains(modelJSON, []byte(server.URL)) || bytes.Contains(modelJSON, []byte("123456")) || bytes.Contains(modelJSON, []byte("apiCost")) {
		t.Fatalf("member model listing leaked cost or credentials: %s", modelJSON)
	}
	quote := f.quote(t, f.request)
	if _, _, err := f.workspace.ReserveArtCritiqueStage(f.token, f.generator, f.request, quote, false); !errors.Is(err, ErrInvalid) {
		t.Fatalf("unconfirmed reserve: %v", err)
	}
	if _, _, err := f.workspace.ReserveArtCritiqueStage(f.viewer, f.generator, f.request, quote, true); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer reserve: %v", err)
	}
	stale := quote
	stale.Pricing.RateRevision++
	if _, _, err := f.workspace.ReserveArtCritiqueStage(f.token, f.generator, f.request, stale, true); !errors.Is(err, ErrGenerationChanged) || f.balance(t) != 30 {
		t.Fatalf("stale quote: %v", err)
	}
	forgedQuote := quote
	forgedQuote.Pricing.Points = 0
	if _, _, err := f.workspace.ReserveArtCritiqueStage(f.token, f.generator, f.request, forgedQuote, true); !errors.Is(err, ErrGenerationChanged) || f.balance(t) != 30 {
		t.Fatalf("forged points accepted: %v", err)
	}
	forgedRequest := f.request
	forgedRequest.Text = "篡改已确认的实际请求"
	if _, _, err := f.workspace.ReserveArtCritiqueStage(f.token, f.generator, forgedRequest, quote, true); !errors.Is(err, ErrInvalid) || f.balance(t) != 30 {
		t.Fatalf("changed request accepted after quote: %v", err)
	}
	if _, _, err := f.workspace.ReserveArtCritiqueStage(f.other, f.generator, f.request, quote, true); !errors.Is(err, ErrGenerationChanged) || f.balance(t) != 30 {
		t.Fatalf("another member reused quote: %v", err)
	}
	reserved, replayed, err := f.workspace.ReserveArtCritiqueStage(f.token, f.generator, f.request, quote, true)
	if err != nil || replayed || reserved.State != "ready" || reserved.Points != 5 || f.balance(t) != 25 {
		t.Fatalf("reserve: %+v %v %v", reserved, replayed, err)
	}
	again, replayed, err := f.workspace.ReserveArtCritiqueStage(f.token, f.generator, f.request, quote, true)
	if err != nil || !replayed || again.State != "ready" || f.balance(t) != 25 {
		t.Fatalf("duplicate reserve: %+v %v %v", again, replayed, err)
	}
	altered := f.request
	altered.Text = "另一个请求"
	if _, _, err := f.workspace.ReserveArtCritiqueStage(f.token, f.generator, altered, quote, true); !errors.Is(err, ErrPointOperationConflict) {
		t.Fatalf("altered operation: %v", err)
	}
	if _, err := f.workspace.ArtCritiqueStageByOperation(f.other, f.request); !errors.Is(err, ErrPointOperationConflict) {
		t.Fatalf("other member read: %v", err)
	}
	otherRun := f.request
	otherRun.OperationID = "other-run:" + otherRun.Stage
	otherQuote, err := f.workspace.QuoteArtCritiqueStage(f.other, f.generator, otherRun)
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := f.workspace.ReserveArtCritiqueStage(f.other, f.generator, otherRun, otherQuote, true); !errors.Is(err, ErrGenerationReview) || f.balance(t) != 25 {
		t.Fatalf("another member bypassed active run: %v", err)
	}
	done, err := f.workspace.DispatchArtCritiqueStage(context.Background(), f.token, f.generator, f.request)
	if err != nil || done.State != "received" || done.Response == nil || calls.Load() != 1 || f.balance(t) != 25 {
		t.Fatalf("dispatch: %+v %v calls=%d", done, err, calls.Load())
	}
	recovered, err := f.workspace.ArtCritiqueStageByOperation(f.token, f.request)
	if err != nil || recovered.State != "received" || recovered.Confirmation != quote.Confirmation {
		t.Fatalf("recover: %+v %v", recovered, err)
	}
	if _, err := f.workspace.DispatchArtCritiqueStage(context.Background(), f.token, f.generator, f.request); err != nil || calls.Load() != 1 {
		t.Fatalf("resend: %v calls=%d", err, calls.Load())
	}
	second := f.request
	second.Stage = "review_art_composition"
	second.OperationID = "run:" + second.Stage
	second.Tool = artCritiqueToolFor(second.Stage)
	second.System = artCritiqueContract.Stages[second.Stage].System
	second.Text = artCritiqueFixtureText(t, second.Stage)
	third := second
	third.Stage = "review_art_color"
	third.OperationID = "run:" + third.Stage
	third.Tool = artCritiqueToolFor(third.Stage)
	third.System = artCritiqueContract.Stages[third.Stage].System
	third.Text = artCritiqueFixtureText(t, third.Stage)
	thirdQuote := f.quote(t, third)
	if _, _, err := f.workspace.ReserveArtCritiqueStage(f.token, f.generator, third, thirdQuote, true); !errors.Is(err, ErrGenerationReview) || f.balance(t) != 25 {
		t.Fatalf("skipped stage: %v", err)
	}
	secondQuote := f.quote(t, second)
	if _, replay, err := f.workspace.ReserveArtCritiqueStage(f.token, f.generator, second, secondQuote, true); err != nil || replay || f.balance(t) != 20 {
		t.Fatalf("next stage reserve: %v %v", replay, err)
	}
	if _, err := f.workspace.CancelArtCritiqueRun(f.token, f.request); !errors.Is(err, ErrGenerationReview) || f.balance(t) != 20 {
		t.Fatalf("old stage cancelled current stage: %v", err)
	}
	active, err := f.workspace.ActiveArtCritiqueRun(f.token, f.request.CanvasID, f.request.NodeID)
	if err != nil || active.Request == nil || active.Request.OperationID != second.OperationID || active.Receipt == nil || active.Receipt.State != "ready" {
		t.Fatalf("active stage recovery: %+v %v", active, err)
	}
	cancelled, err := f.workspace.CancelArtCritiqueRun(f.token, second)
	if err != nil || cancelled.State != "not_sent" || f.balance(t) != 25 {
		t.Fatalf("cancel before sending: %+v %v", cancelled, err)
	}
	if _, err := f.workspace.CancelArtCritiqueRun(f.token, second); err != nil || f.balance(t) != 25 {
		t.Fatalf("duplicate refund: %v", err)
	}
}

func TestArtCritiqueLifecycleUncertainSendIsNeverRefundedOrRetried(t *testing.T) {
	var calls atomic.Int32
	entered, release := make(chan struct{}), make(chan struct{})
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		_, _ = io.Copy(io.Discard, r.Body)
		close(entered)
		<-release
	}))
	var releaseOnce sync.Once
	stop := func() { releaseOnce.Do(func() { close(release) }) }
	defer func() { stop(); server.Close() }()
	f := newArtCritiqueLifecycleFixture(t, server.URL)
	quote := f.quote(t, f.request)
	if _, _, err := f.workspace.ReserveArtCritiqueStage(f.token, f.generator, f.request, quote, true); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	type outcome struct {
		view ArtCritiqueReceipt
		err  error
	}
	done := make(chan outcome, 1)
	go func() {
		view, err := f.workspace.DispatchArtCritiqueStage(ctx, f.token, f.generator, f.request)
		done <- outcome{view, err}
	}()
	select {
	case <-entered:
	case result := <-done:
		t.Fatalf("dispatch stopped before fixture model: %+v %v", result.view, result.err)
	case <-time.After(10 * time.Second):
		cancel()
		t.Fatal("fixture model was not called")
	}
	inFlight, err := f.workspace.DispatchArtCritiqueStage(context.Background(), f.token, f.generator, f.request)
	if err != nil || inFlight.State != "sending" || calls.Load() != 1 || f.balance(t) != 25 {
		cancel()
		t.Fatalf("concurrent resume dispatched again: %+v %v calls=%d", inFlight, err, calls.Load())
	}
	cancel()
	result := <-done
	stop()
	if result.err != nil || result.view.State != "unknown" || f.balance(t) != 25 || calls.Load() != 1 {
		t.Fatalf("unknown send: %+v %v", result.view, result.err)
	}
	cancelled, err := f.workspace.CancelArtCritiqueRun(f.token, f.request)
	if err != nil || cancelled.State != "unknown" || f.balance(t) != 25 {
		t.Fatalf("unknown was refunded: %+v %v", cancelled, err)
	}
	active, err := f.workspace.ActiveArtCritiqueRun(f.token, f.request.CanvasID, f.request.NodeID)
	if err != nil || active.State != "review" || active.Request == nil || active.Request.OperationID != f.request.OperationID || active.Receipt == nil || active.Receipt.State != "unknown" {
		t.Fatalf("original uncertain run not recoverable: %+v %v", active, err)
	}
	if _, err := f.workspace.ActiveArtCritiqueRun(f.other, f.request.CanvasID, f.request.NodeID); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("another member read the original operation: %v", err)
	}
	otherRun := f.request
	otherRun.OperationID = "new-run:" + otherRun.Stage
	if _, _, err := f.workspace.ReserveArtCritiqueStage(f.token, f.generator, otherRun, f.quote(t, otherRun), true); !errors.Is(err, ErrGenerationReview) || f.balance(t) != 25 {
		t.Fatalf("new run bypassed uncertain operation: %v", err)
	}
	if _, err := f.service.PointAccount(f.team.ID, f.owner); err != nil || f.balance(t) != 25 {
		t.Fatalf("automatic reconciliation refunded unknown: %v", err)
	}
	var stage artcritique.Stage
	if err := f.db.Where("team_id = ? AND operation_id = ?", f.team.ID, f.request.OperationID).First(&stage).Error; err != nil {
		t.Fatal(err)
	}
	forbiddenTasks := &artCritiqueForbiddenTasks{}
	f.generator.tasks = forbiddenTasks
	for _, token := range []string{f.token, f.other, f.viewer} {
		if _, err := f.generator.Status(token, stage.ChargeID); !errors.Is(err, ErrForbidden) {
			t.Fatalf("generic status accepted art critique: %v", err)
		}
		if _, err := f.generator.StatusByTask(token, stage.TaskID); !errors.Is(err, ErrForbidden) {
			t.Fatalf("generic task status accepted art critique: %v", err)
		}
		if _, err := f.generator.Cancel(context.Background(), token, stage.TaskID); !errors.Is(err, ErrForbidden) {
			t.Fatalf("generic cancel accepted art critique: %v", err)
		}
		if _, err := f.generator.RecoverDelivery(context.Background(), token, stage.TaskID); !errors.Is(err, ErrForbidden) {
			t.Fatalf("generic delivery recovery accepted art critique: %v", err)
		}
	}
	if forbiddenTasks.calls != 0 || f.balance(t) != 25 {
		t.Fatalf("generic operation reached task service or changed balance: calls=%d", forbiddenTasks.calls)
	}
	replay := textreplay.New(textreplay.NewStore(repository.New(f.db)), textreplay.Dependencies{})
	if _, err := replay.Complete(f.team.ID, stage.TaskID, "伪造结果"); err == nil {
		t.Fatal("generic text replay completed an uncertain critique task")
	}
	if _, err := f.service.ResolveGeneration(f.team.ID, stage.ChargeID, f.owner, "refunded", "fixture review"); !errors.Is(err, ErrGenerationReview) || f.balance(t) != 25 {
		t.Fatalf("manual refund accepted unknown: %v", err)
	}
	view, err := f.workspace.DispatchArtCritiqueStage(context.Background(), f.token, f.generator, f.request)
	if err != nil || view.State != "unknown" || calls.Load() != 1 {
		t.Fatalf("unknown retried: %+v %v calls=%d", view, err, calls.Load())
	}
	restarted := NewCanvasWorkspace(f.db, f.workspace.canvas, f.workspace.resources, f.workspace.policy)
	recovered, err := restarted.ArtCritiqueStageByOperation(f.token, f.request)
	if err != nil || recovered.State != "unknown" || calls.Load() != 1 {
		t.Fatalf("restart recovery: %+v %v", recovered, err)
	}
	if err := f.db.Model(&model.Task{}).Where("id = ?", stage.TaskID).Updates(map[string]any{"status": model.TaskStatusCancelled, "started_at": nil}).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := f.service.PointAccount(f.team.ID, f.owner); err != nil || f.balance(t) != 25 {
		t.Fatalf("generic terminal task caused uncertain refund: %v", err)
	}
	if _, err := f.service.ResolveGeneration(f.team.ID, stage.ChargeID, f.owner, "refunded", "fixture review"); !errors.Is(err, ErrGenerationReview) || f.balance(t) != 25 {
		t.Fatalf("generic manual refund bypassed critique guard: %v", err)
	}
}

func TestArtCritiqueLifecycleAppliesOnlySettledRunAndReplaysReceipt(t *testing.T) {
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		data, _ := io.ReadAll(r.Body)
		var body struct {
			ToolChoice struct {
				Function struct {
					Name string `json:"name"`
				} `json:"function"`
			} `json:"tool_choice"`
		}
		if json.Unmarshal(data, &body) != nil {
			t.Error("invalid fixture request")
		}
		payload := `{"candidates":[]}`
		if body.ToolChoice.Function.Name == "analyze_art_scene" {
			payload = `{"scene":{"imageType":"landscape","style":[],"subjects":[],"intendedFocus":"风景","compositionType":[],"lightingType":[],"mood":"平静","estimatedIntent":"空间感","sceneDepth":"medium"}}`
		} else if body.ToolChoice.Function.Name == "review_art_color" {
			payload = `{"candidates":[{"id":"low","checkId":"palette","kind":"issue","category":"color","title":"低置信度","observation":"颜色","reason":"不足","evidence":["弱证据"],"severity":0.3,"confidence":0.2,"targetDescription":"右侧"}]}`
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = fmt.Fprintf(w, `{"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"fake","type":"function","function":{"name":%q,"arguments":%q}}]}}]}`, body.ToolChoice.Function.Name, payload)
	}))
	defer server.Close()
	f := newArtCritiqueLifecycleFixture(t, server.URL)
	state := json.RawMessage(`{"schemaVersion":1,"status":"completed","sourceNodeId":"source","sourceFingerprint":"fixture-fingerprint","lastRunId":"run","lastRunModel":"fixture::vision","analysisStage":"completed","updatedAt":"2026-01-01T00:00:00Z","report":{"schemaVersion":1,"rubricVersion":"2026-08-v1","sourceFingerprint":"fixture-fingerprint","createdAt":"2026-01-01T00:00:00Z","summary":"已完成对风景的多维检查，本轮未发现需要优先修改的可靠问题。","strengths":[],"issues":[],"scene":{"imageType":"landscape","style":[],"subjects":[],"intendedFocus":"风景","compositionType":[],"lightingType":[],"mood":"平静","estimatedIntent":"空间感","sceneDepth":"medium"}}}`)
	var delivery ArtCritiqueDeliveryRequest
	for index, name := range artCritiqueStageOrder[:5] {
		request := f.request
		request.Stage, request.OperationID, request.Tool = name, "run:"+name, artCritiqueToolFor(name)
		request.System = artCritiqueContract.Stages[name].System
		request.Text = artCritiqueFixtureText(t, name)
		quote := f.quote(t, request)
		delivery = ArtCritiqueDeliveryRequest{RunID: "run", CanvasID: request.CanvasID, CanvasRevision: request.CanvasRevision, NodeID: request.NodeID, SourceNodeID: request.SourceNodeID, ResourceID: quote.ResourceID, ContentSHA256: quote.ContentSHA256, State: state}
		if _, _, err := f.workspace.ReserveArtCritiqueStage(f.token, f.generator, request, quote, true); err != nil {
			t.Fatal(err)
		}
		if _, err := f.workspace.DispatchArtCritiqueStage(context.Background(), f.token, f.generator, request); err != nil {
			t.Fatal(err)
		}
		if index < 4 {
			if _, err := f.workspace.ApplyArtCritiqueRun(f.token, delivery); !errors.Is(err, ErrGenerationReview) {
				t.Fatalf("incomplete run applied: %v", err)
			}
		}
	}
	if _, err := f.workspace.ApplyArtCritiqueRun(f.other, delivery); err == nil {
		t.Fatal("another member applied the original run")
	}
	forged := delivery
	forged.State = bytes.Replace(state, []byte("本轮未发现需要优先修改的可靠问题"), []byte("客户端伪造的批改结论"), 1)
	if _, err := f.workspace.ApplyArtCritiqueRun(f.token, forged); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("forged report was accepted: %v", err)
	}
	forged.State = bytes.Replace(state, []byte(`"intendedFocus":"风景"`), []byte(`"intendedFocus":"伪造场景"`), 1)
	if _, err := f.workspace.ApplyArtCritiqueRun(f.token, forged); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("forged model scene was accepted: %v", err)
	}
	forged.State = bytes.Replace(state, []byte(`"issues":[]`), []byte(`"issues":[{"title":"伪造问题"}]`), 1)
	if _, err := f.workspace.ApplyArtCritiqueRun(f.token, forged); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("forged issue was accepted: %v", err)
	}
	applied, err := f.workspace.ApplyArtCritiqueRun(f.token, delivery)
	if err != nil || applied.Revision != delivery.CanvasRevision+1 || applied.Replayed || calls.Load() != 5 || f.balance(t) != 5 {
		t.Fatalf("apply: %+v %v", applied, err)
	}
	doc, err := f.workspace.Canvas(f.token, delivery.CanvasID)
	if err != nil || !bytes.Contains(doc, []byte("本轮未发现需要优先修改的可靠问题")) {
		t.Fatalf("report not applied: %s %v", doc, err)
	}
	for _, token := range []string{f.token, f.other, f.viewer} {
		verified, err := f.workspace.VerifyArtCritiqueCanvasReport(token, delivery.CanvasID, delivery.NodeID)
		if err != nil || verified.Status != "verified" || verified.RunID != delivery.RunID || verified.CanvasRevision != applied.Revision || verified.DeliveredRevision != applied.Revision || len(verified.StateSHA256) != 64 || !bytes.Contains(verified.VerifiedState, []byte("风景")) {
			t.Fatalf("team report verification: %+v %v", verified, err)
		}
		public, _ := json.Marshal(verified)
		if bytes.Contains(public, []byte("fixture-key")) || bytes.Contains(public, []byte("123456")) || bytes.Contains(public, []byte(server.URL)) {
			t.Fatalf("report verification leaked private fields: %s", public)
		}
	}
	foreignTeam, err := f.service.Create("owner", "独立测试团队")
	if err != nil {
		t.Fatal(err)
	}
	_, foreign := workflowRunMember(t, f.service, foreignTeam.ID, f.owner, "art-foreign-report", RoleEditor)
	if _, err := f.workspace.VerifyArtCritiqueCanvasReport(foreign, delivery.CanvasID, delivery.NodeID); err == nil {
		t.Fatal("another team verified this report")
	}
	if _, _, err := f.workspace.CommitCanvas(f.other, delivery.CanvasID, applied.Revision, json.RawMessage(`{"title":"其他成员的新编辑"}`)); err != nil {
		t.Fatal(err)
	}
	replayed, err := f.workspace.ApplyArtCritiqueRun(f.token, delivery)
	if err != nil || !replayed.Replayed || replayed.Revision != applied.Revision {
		t.Fatalf("apply recovery: %+v %v", replayed, err)
	}
	doc, err = f.workspace.Canvas(f.token, delivery.CanvasID)
	if err != nil || !bytes.Contains(doc, []byte("其他成员的新编辑")) || calls.Load() != 5 {
		t.Fatalf("replayed apply overwrote later edit: %s %v", doc, err)
	}
	verified, err := f.workspace.VerifyArtCritiqueCanvasReport(f.viewer, delivery.CanvasID, delivery.NodeID)
	if err != nil || verified.Status != "verified" || verified.CanvasRevision != applied.Revision+1 {
		t.Fatalf("later unrelated edit invalidated genuine receipt: %+v %v", verified, err)
	}
	replacementBytes := artCritiqueTestPNG(t, 26)
	replacement, err := f.workspace.resources.UploadLocalFile(f.team.ID, "replacement.png", int64(len(replacementBytes)), "image", 2, 2, 0, bytes.NewReader(replacementBytes))
	if err != nil {
		t.Fatal(err)
	}
	if err := f.db.Model(&model.Resource{}).Where("id = ? AND user_id = ?", delivery.ResourceID, f.team.ID).Update("object_key", replacement.ObjectKey).Error; err != nil {
		t.Fatal(err)
	}
	stale, err := f.workspace.VerifyArtCritiqueCanvasReport(f.viewer, delivery.CanvasID, delivery.NodeID)
	if err != nil || stale.Status != "stale" || stale.RunID != delivery.RunID {
		t.Fatalf("changed resource not marked stale: %+v %v", stale, err)
	}
	var canvasRow model.CanvasProject
	if err := f.db.Where("id = ? AND user_id = ?", delivery.CanvasID, f.team.ID).First(&canvasRow).Error; err != nil {
		t.Fatal(err)
	}
	legacy := bytes.Replace([]byte(canvasRow.PayloadJSON), []byte("本轮未发现需要优先修改的可靠问题"), []byte("伪造的旧报告"), 1)
	if err := f.db.Model(&canvasRow).Update("payload_json", string(legacy)).Error; err != nil {
		t.Fatal(err)
	}
	unverified, err := f.workspace.VerifyArtCritiqueCanvasReport(f.viewer, delivery.CanvasID, delivery.NodeID)
	if err != nil || unverified.Status != "unverified" || len(unverified.VerifiedState) != 0 {
		t.Fatalf("tampered legacy report displayed as trusted: %+v %v", unverified, err)
	}
}

func TestArtCritiqueLegacyReportWithoutReceiptIsUnverified(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) {}))
	defer server.Close()
	f := newArtCritiqueLifecycleFixture(t, server.URL)
	missing, err := f.workspace.VerifyArtCritiqueCanvasReport(f.viewer, f.request.CanvasID, f.request.NodeID)
	if err != nil || missing.Status != "missing" {
		t.Fatalf("empty node: %+v %v", missing, err)
	}
	quote := f.quote(t, f.request)
	legacyState := map[string]any{"schemaVersion": 1, "status": "completed", "sourceNodeId": "source", "sourceFingerprint": "legacy", "lastRunId": "legacy-run", "report": map[string]any{"schemaVersion": 1, "sourceFingerprint": "legacy", "summary": "旧报告", "strengths": []any{}, "issues": []any{}}}
	patch, _ := json.Marshal(map[string]any{"nodes": []any{map[string]any{"id": "source", "type": "image", "metadata": map[string]any{"storageKey": "resource:" + quote.ResourceID, "assetId": "lifecycle-asset"}}, map[string]any{"id": "critique", "type": "ai-art-critique", "metadata": map[string]any{"artCritique": legacyState}}}})
	if _, _, err := f.workspace.canvas.WithRepository(repository.New(f.db)).CommitUserCanvasDocument(f.team.ID, f.request.CanvasID, f.request.CanvasRevision, patch); err != nil {
		t.Fatal(err)
	}
	for _, token := range []string{f.token, f.other, f.viewer} {
		result, err := f.workspace.VerifyArtCritiqueCanvasReport(token, f.request.CanvasID, f.request.NodeID)
		if err != nil || result.Status != "unverified" || len(result.VerifiedState) != 0 || result.RunID != "" {
			t.Fatalf("legacy report treated as verified: %+v %v", result, err)
		}
	}
}

func TestArtCritiqueLifecycleRejectsUnverifiablePriorResults(t *testing.T) {
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		data, _ := io.ReadAll(r.Body)
		var body struct {
			ToolChoice struct {
				Function struct {
					Name string `json:"name"`
				} `json:"function"`
			} `json:"tool_choice"`
		}
		if json.Unmarshal(data, &body) != nil {
			t.Error("invalid fixture request")
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = fmt.Fprintf(w, `{"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"fake","type":"function","function":{"name":%q,"arguments":"{}"}}]}}]}`, body.ToolChoice.Function.Name)
	}))
	defer server.Close()
	f := newArtCritiqueLifecycleFixture(t, server.URL)
	if _, _, err := f.service.GrantPoints(f.team.ID, f.owner, "more-fixture-funds", 30, ""); err != nil {
		t.Fatal(err)
	}
	for _, name := range artCritiqueStageOrder[:5] {
		request := f.request
		request.Stage, request.OperationID, request.Tool = name, "run:"+name, artCritiqueToolFor(name)
		request.System = artCritiqueContract.Stages[name].System
		request.Text = artCritiqueFixtureText(t, name)
		quote := f.quote(t, request)
		if _, _, err := f.workspace.ReserveArtCritiqueStage(f.token, f.generator, request, quote, true); err != nil {
			t.Fatal(err)
		}
		view, err := f.workspace.DispatchArtCritiqueStage(context.Background(), f.token, f.generator, request)
		if err != nil || view.State != "received" {
			t.Fatalf("stage %s: %+v %v", name, view, err)
		}
	}
	next := f.request
	next.Stage = artCritiqueStageOrder[5]
	next.OperationID, next.Tool = "run:"+next.Stage, artCritiqueToolFor(next.Stage)
	next.System, next.Text = artCritiqueContract.Stages[next.Stage].System, artCritiqueFixtureText(t, next.Stage)
	if _, err := f.workspace.QuoteArtCritiqueStage(f.token, f.generator, next); !errors.Is(err, ErrGenerationReview) || calls.Load() != 5 || f.balance(t) != 35 {
		t.Fatalf("invalid prior output allowed another stage: %v calls=%d", err, calls.Load())
	}
}

func TestArtCritiqueLifecycleVerifiesNineStageModelResult(t *testing.T) {
	_, originalStages, state := artCritiqueExtendedFixture(t, 9)
	payloads := map[string][]byte{}
	for _, stage := range originalStages {
		payload, err := artCritiqueResponsePayload(stage)
		if err != nil {
			t.Fatal(err)
		}
		payloads[stage.Name] = payload
	}
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		data, _ := io.ReadAll(r.Body)
		var body struct {
			ToolChoice struct {
				Function struct {
					Name string `json:"name"`
				} `json:"function"`
			} `json:"tool_choice"`
		}
		if json.Unmarshal(data, &body) != nil || payloads[body.ToolChoice.Function.Name] == nil {
			t.Error("unexpected fixture model stage")
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = fmt.Fprintf(w, `{"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"fake","type":"function","function":{"name":%q,"arguments":%q}}]}}]}`, body.ToolChoice.Function.Name, string(payloads[body.ToolChoice.Function.Name]))
	}))
	defer server.Close()
	f := newArtCritiqueLifecycleFixture(t, server.URL)
	if _, _, err := f.service.GrantPoints(f.team.ID, f.owner, "nine-stage-funds", 30, ""); err != nil {
		t.Fatal(err)
	}
	var lastQuote ArtCritiqueStageQuote
	for index, name := range artCritiqueStageOrder {
		request := f.request
		request.Stage, request.OperationID, request.Tool = name, "run:"+name, artCritiqueToolFor(name)
		request.System = artCritiqueContract.Stages[name].System
		request.Text = artCritiqueFixtureText(t, name)
		if index >= 5 {
			forged := request
			forged.Text = string(bytes.Replace([]byte(request.Text), []byte("左侧"), []byte("伪造"), 1))
			if forged.Text == request.Text {
				t.Fatal("fixture does not contain upstream context")
			}
			before := f.balance(t)
			if _, err := f.workspace.QuoteArtCritiqueStage(f.token, f.generator, forged); !errors.Is(err, ErrGenerationReview) || f.balance(t) != before || calls.Load() != int32(index) {
				t.Fatalf("forged upstream context allowed for %s: %v", name, err)
			}
			if _, err := f.workspace.QuoteArtCritiqueStage(f.other, f.generator, request); !errors.Is(err, ErrGenerationReview) || f.balance(t) != before {
				t.Fatalf("another member used prior context for %s: %v", name, err)
			}
		}
		lastQuote = f.quote(t, request)
		if _, _, err := f.workspace.ReserveArtCritiqueStage(f.token, f.generator, request, lastQuote, true); err != nil {
			t.Fatal(err)
		}
		if received, err := f.workspace.DispatchArtCritiqueStage(context.Background(), f.token, f.generator, request); err != nil || received.State != "received" {
			t.Fatalf("stage %s: %+v %v", name, received, err)
		}
	}
	encoded, _ := json.Marshal(state)
	delivery := ArtCritiqueDeliveryRequest{RunID: "run", CanvasID: f.request.CanvasID, CanvasRevision: f.request.CanvasRevision, NodeID: f.request.NodeID, SourceNodeID: f.request.SourceNodeID, ResourceID: lastQuote.ResourceID, ContentSHA256: lastQuote.ContentSHA256, State: encoded}
	forged := delivery
	forged.State = bytes.Replace(encoded, []byte("只调整左侧布局并保留主体。"), []byte("伪造修改建议"), 1)
	if _, err := f.workspace.ApplyArtCritiqueRun(f.token, forged); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("forged edit prompt accepted: %v", err)
	}
	applied, err := f.workspace.ApplyArtCritiqueRun(f.token, delivery)
	if err != nil || applied.Revision != delivery.CanvasRevision+1 || calls.Load() != 9 || f.balance(t) != 15 {
		t.Fatalf("verified nine-stage delivery: %+v %v calls=%d", applied, err, calls.Load())
	}
}

func TestArtCritiqueLifecycleVerifiesMultipleModelIssues(t *testing.T) {
	data, err := os.ReadFile("art_critique_test_multi.json")
	if err != nil {
		t.Fatal(err)
	}
	var sample struct {
		Texts     map[string]string          `json:"texts"`
		Responses map[string]json.RawMessage `json:"responses"`
		Report    json.RawMessage            `json:"report"`
	}
	if json.Unmarshal(data, &sample) != nil || len(sample.Texts) != 9 || len(sample.Responses) != 9 {
		t.Fatal("invalid multi-issue fixture")
	}
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		body, _ := io.ReadAll(r.Body)
		var input struct {
			ToolChoice struct {
				Function struct {
					Name string `json:"name"`
				} `json:"function"`
			} `json:"tool_choice"`
		}
		if json.Unmarshal(body, &input) != nil || sample.Responses[input.ToolChoice.Function.Name] == nil {
			t.Error("unexpected model stage")
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = fmt.Fprintf(w, `{"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"fake","type":"function","function":{"name":%q,"arguments":%q}}]}}]}`, input.ToolChoice.Function.Name, string(sample.Responses[input.ToolChoice.Function.Name]))
	}))
	defer server.Close()
	f := newArtCritiqueLifecycleFixture(t, server.URL)
	if _, _, err := f.service.GrantPoints(f.team.ID, f.owner, "multi-stage-funds", 30, ""); err != nil {
		t.Fatal(err)
	}
	var lastQuote ArtCritiqueStageQuote
	for index, name := range artCritiqueStageOrder {
		request := f.request
		request.Stage, request.OperationID, request.Tool = name, "run:"+name, artCritiqueToolFor(name)
		request.System, request.Text = artCritiqueContract.Stages[name].System, sample.Texts[name]
		if index >= 5 {
			forged := request
			forged.Text = string(bytes.Replace([]byte(request.Text), []byte("右侧"), []byte("伪造"), 1))
			if forged.Text == request.Text {
				t.Fatal("fixture lacks second issue")
			}
			before := f.balance(t)
			if _, err := f.workspace.QuoteArtCritiqueStage(f.token, f.generator, forged); !errors.Is(err, ErrGenerationReview) || f.balance(t) != before {
				t.Fatalf("forged multi-issue context for %s: %v", name, err)
			}
		}
		lastQuote = f.quote(t, request)
		if _, _, err := f.workspace.ReserveArtCritiqueStage(f.token, f.generator, request, lastQuote, true); err != nil {
			t.Fatal(err)
		}
		if received, err := f.workspace.DispatchArtCritiqueStage(context.Background(), f.token, f.generator, request); err != nil || received.State != "received" {
			t.Fatalf("stage %s: %+v %v", name, received, err)
		}
	}
	state, _ := json.Marshal(map[string]any{"schemaVersion": 1, "status": "completed", "sourceNodeId": "source", "sourceFingerprint": "fixture", "lastRunId": "run", "lastRunModel": "fixture::vision", "analysisStage": "completed", "updatedAt": "2026-01-01T00:00:00Z", "report": sample.Report})
	delivery := ArtCritiqueDeliveryRequest{RunID: "run", CanvasID: f.request.CanvasID, CanvasRevision: f.request.CanvasRevision, NodeID: f.request.NodeID, SourceNodeID: f.request.SourceNodeID, ResourceID: lastQuote.ResourceID, ContentSHA256: lastQuote.ContentSHA256, State: state}
	forged := delivery
	forged.State = bytes.Replace(state, []byte("仅降低右侧色块饱和度。"), []byte("伪造修改提示"), 1)
	if _, err := f.workspace.ApplyArtCritiqueRun(f.token, forged); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("forged multi-issue report accepted: %v", err)
	}
	forged.State = bytes.Replace(state, []byte("可以尝试柔和光线"), []byte("伪造风格方向"), 1)
	if _, err := f.workspace.ApplyArtCritiqueRun(f.token, forged); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("forged option accepted: %v", err)
	}
	applied, err := f.workspace.ApplyArtCritiqueRun(f.token, delivery)
	if err != nil || applied.Revision != delivery.CanvasRevision+1 || calls.Load() != 9 || f.balance(t) != 15 {
		t.Fatalf("multi-issue delivery: %+v %v calls=%d", applied, err, calls.Load())
	}
	verified, err := f.workspace.VerifyArtCritiqueCanvasReport(f.viewer, delivery.CanvasID, delivery.NodeID)
	if err != nil || verified.Status != "verified" {
		t.Fatalf("multi-issue report readback: %+v %v", verified, err)
	}
}

func TestArtCritiqueLifecycleRequiresCompletePricingBeforeFirstReserve(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { w.WriteHeader(http.StatusOK) }))
	defer server.Close()
	f := newArtCritiqueLifecycleFixture(t, server.URL)
	rates := make([]points.ArtCritiqueRate, 0, len(artCritiqueStageOrder))
	for _, name := range artCritiqueStageOrder[:8] {
		item := f.rate
		item.Stage = name
		rates = append(rates, item)
	}
	if _, err := points.New(f.db).SaveArtCritiqueRates(1, rates, "owner"); err != nil {
		t.Fatal(err)
	}
	if models, err := f.generator.ArtCritiqueModels(f.token); err != nil || len(models) != 0 {
		t.Fatalf("incomplete model listed: %+v %v", models, err)
	}
	quote := f.quote(t, f.request)
	if _, _, err := f.workspace.ReserveArtCritiqueStage(f.token, f.generator, f.request, quote, true); !errors.Is(err, ErrGenerationPricing) || f.balance(t) != 30 {
		t.Fatalf("incomplete pricing reserved: %v", err)
	}
	last := f.rate
	last.Stage = artCritiqueStageOrder[8]
	last.MaxImagePixels = 3
	rates = append(rates, last)
	if _, err := points.New(f.db).SaveArtCritiqueRates(2, rates, "owner"); err != nil {
		t.Fatal(err)
	}
	quote = f.quote(t, f.request)
	if _, _, err := f.workspace.ReserveArtCritiqueStage(f.token, f.generator, f.request, quote, true); !errors.Is(err, ErrGenerationPricing) || f.balance(t) != 30 {
		t.Fatalf("later stage image limit ignored: %v", err)
	}
}

func TestArtCritiqueLifecycleConcurrentReservationChargesOnce(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { w.WriteHeader(http.StatusOK) }))
	defer server.Close()
	f := newArtCritiqueLifecycleFixture(t, server.URL)
	quote := f.quote(t, f.request)
	var wg sync.WaitGroup
	results := make(chan error, 2)
	for i := 0; i < 2; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			_, _, err := f.workspace.ReserveArtCritiqueStage(f.token, f.generator, f.request, quote, true)
			results <- err
		}()
	}
	wg.Wait()
	close(results)
	succeeded := 0
	for err := range results {
		if err == nil {
			succeeded++
		}
	}
	var stages, charges int64
	if err := f.db.Model(&artcritique.Stage{}).Where("team_id = ?", f.team.ID).Count(&stages).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.db.Model(&model.TeamGenerationCharge{}).Where("team_id = ? AND kind = ?", f.team.ID, "art-critique").Count(&charges).Error; err != nil {
		t.Fatal(err)
	}
	if succeeded < 1 || stages != 1 || charges != 1 || f.balance(t) != 25 {
		t.Fatalf("concurrent reserve: successes=%d stages=%d charges=%d balance=%d", succeeded, stages, charges, f.balance(t))
	}
	if view, err := f.workspace.ArtCritiqueStageByOperation(f.token, f.request); err != nil || view.State != "ready" {
		t.Fatalf("original operation not recoverable: %+v %v", view, err)
	}
}

func TestArtCritiqueLifecycleCancelDuringSendNeverRefundsInFlight(t *testing.T) {
	var calls atomic.Int32
	entered, release := make(chan struct{}), make(chan struct{})
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		_, _ = io.Copy(io.Discard, r.Body)
		close(entered)
		<-release
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"fake","type":"function","function":{"name":"analyze_art_scene","arguments":"{}"}}]}}]}`))
	}))
	var releaseOnce sync.Once
	stop := func() { releaseOnce.Do(func() { close(release) }) }
	defer func() { stop(); server.Close() }()
	f := newArtCritiqueLifecycleFixture(t, server.URL)
	quote := f.quote(t, f.request)
	if _, _, err := f.workspace.ReserveArtCritiqueStage(f.token, f.generator, f.request, quote, true); err != nil {
		t.Fatal(err)
	}
	type outcome struct {
		view ArtCritiqueReceipt
		err  error
	}
	done := make(chan outcome, 1)
	go func() {
		view, err := f.workspace.DispatchArtCritiqueStage(context.Background(), f.token, f.generator, f.request)
		done <- outcome{view, err}
	}()
	select {
	case <-entered:
	case result := <-done:
		t.Fatalf("dispatch stopped before model: %+v %v", result.view, result.err)
	case <-time.After(10 * time.Second):
		t.Fatal("fixture model was not called")
	}
	cancelled, err := f.workspace.CancelArtCritiqueRun(f.token, f.request)
	if err != nil || cancelled.State != "sending" || f.balance(t) != 25 {
		t.Fatalf("in-flight refund: %+v %v", cancelled, err)
	}
	stop()
	result := <-done
	if result.err != nil || result.view.State != "received" || f.balance(t) != 25 || calls.Load() != 1 {
		t.Fatalf("in-flight settlement: %+v %v", result.view, result.err)
	}
	next := f.request
	next.Stage = "review_art_composition"
	next.OperationID = "run:" + next.Stage
	next.Tool = artCritiqueToolFor(next.Stage)
	next.System = artCritiqueContract.Stages[next.Stage].System
	next.Text = artCritiqueFixtureText(t, next.Stage)
	if _, _, err := f.workspace.ReserveArtCritiqueStage(f.token, f.generator, next, f.quote(t, next), true); !errors.Is(err, ErrGenerationChanged) || calls.Load() != 1 {
		t.Fatalf("cancelled run continued: %v", err)
	}
}

func TestArtCritiqueLifecycleBlocksChangedPriceConfigAndResourceBeforeSend(t *testing.T) {
	for _, kind := range []string{"price", "config", "resource"} {
		t.Run(kind, func(t *testing.T) {
			var calls atomic.Int32
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { calls.Add(1); w.WriteHeader(http.StatusOK) }))
			defer server.Close()
			f := newArtCritiqueLifecycleFixture(t, server.URL)
			quote := f.quote(t, f.request)
			if _, _, err := f.workspace.ReserveArtCritiqueStage(f.token, f.generator, f.request, quote, true); err != nil {
				t.Fatal(err)
			}
			switch kind {
			case "price":
				rate := f.rate
				rate.PointsPerCall = 9
				if _, err := points.New(f.db).SaveArtCritiqueRates(1, []points.ArtCritiqueRate{rate}, "owner"); err != nil {
					t.Fatal(err)
				}
			case "config":
				*f.revision = 2
			case "resource":
				data := artCritiqueTestPNG(t, 26)
				replacement, err := f.workspace.resources.UploadLocalFile(f.team.ID, "replacement.png", int64(len(data)), "image", 2, 2, 0, bytes.NewReader(data))
				if err != nil {
					t.Fatal(err)
				}
				var previous model.Resource
				if err := f.db.First(&previous, "id = ?", quote.ResourceID).Error; err != nil {
					t.Fatal(err)
				}
				if previous.Size != int64(len(data)) {
					t.Fatal("fixture sizes differ")
				}
				if err := f.db.Model(&model.Resource{}).Where("id = ?", quote.ResourceID).Update("object_key", replacement.ObjectKey).Error; err != nil {
					t.Fatal(err)
				}
			}
			if _, err := f.workspace.DispatchArtCritiqueStage(context.Background(), f.token, f.generator, f.request); !errors.Is(err, ErrGenerationChanged) || calls.Load() != 0 {
				t.Fatalf("%s change was sent: %v", kind, err)
			}
			if view, err := f.workspace.CancelArtCritiqueRun(f.token, f.request); err != nil || view.State != "not_sent" || f.balance(t) != 30 {
				t.Fatalf("%s refund: %+v %v", kind, view, err)
			}
		})
	}
}

func TestArtCritiqueLifecycleRejectsChangedCanvasAndMissingIndex(t *testing.T) {
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { calls.Add(1); w.WriteHeader(http.StatusOK) }))
	defer server.Close()
	f := newArtCritiqueLifecycleFixture(t, server.URL)
	quote := f.quote(t, f.request)
	if err := f.db.Migrator().DropIndex(&artcritique.Stage{}, "idx_art_stage_operation"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := f.workspace.ReserveArtCritiqueStage(f.token, f.generator, f.request, quote, true); !errors.Is(err, ErrGenerationMode) || f.balance(t) != 30 {
		t.Fatalf("missing unique index: %v", err)
	}
	if err := f.db.Migrator().CreateIndex(&artcritique.Stage{}, "idx_art_stage_operation"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := f.workspace.ReserveArtCritiqueStage(f.token, f.generator, f.request, quote, true); err != nil {
		t.Fatal(err)
	}
	if _, _, err := f.workspace.CommitCanvas(f.other, f.request.CanvasID, f.request.CanvasRevision, json.RawMessage(`{"title":"后续编辑"}`)); err != nil {
		t.Fatal(err)
	}
	if _, err := f.workspace.DispatchArtCritiqueStage(context.Background(), f.token, f.generator, f.request); !errors.Is(err, ErrGenerationChanged) || calls.Load() != 0 {
		t.Fatalf("changed canvas was sent: %v", err)
	}
	if view, err := f.workspace.CancelArtCritiqueRun(f.token, f.request); err != nil || view.State != "not_sent" || f.balance(t) != 30 {
		t.Fatalf("unsent refund: %+v %v", view, err)
	}
}
