package team

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/binary"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
)

type assistantDispatchFixture struct {
	assistantCanvasFixture
	scope     *AssistantCanvas
	generator *Generation
	request   AssistantModelRequest
}

func newAssistantDispatchFixture(t *testing.T, target string) assistantDispatchFixture {
	t.Helper()
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	f := newAssistantCanvasFixture(t)
	if err := f.workspace.db.AutoMigrate(&model.TeamAssistantModelCall{}); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(f.workspace.db).SaveTextRates(0, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 7, MaxOutputTokens: 100}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := f.service.GrantPoints(f.teamID, f.owner, "fund", 30, ""); err != nil {
		t.Fatal(err)
	}
	scope, err := f.workspace.BindAssistantCanvas(context.Background(), f.editor, "assistant-canvas", AssistantEdit)
	if err != nil {
		t.Fatal(err)
	}
	const sessionID = "durable:11111111-2222-3333-4444-555555555555"
	if err := scope.BindSession(context.Background(), f.editor, sessionID); err != nil {
		t.Fatal(err)
	}
	binder := assistantPricingFixtureBinder{revision: 1, config: generation.Config{APIFormat: "openai", InterfaceType: "chat-completion", BaseURL: target, APIKey: "synthetic-key", Model: "model", Count: "1"}}
	request := AssistantModelRequest{CallID: "host-call-1", SessionID: sessionID, ModelKey: "fixture::model", CanvasRevision: 1, MaxOutputTokens: 80, Wire: json.RawMessage(`{"model":"model","messages":[{"role":"user","content":"测试"},{"role":"assistant","tool_calls":[{"id":"t1","type":"function","function":{"name":"canvas_get","arguments":"{}"}}]},{"role":"tool","tool_call_id":"t1","content":"画布内容"}],"tools":[{"type":"function","function":{"name":"canvas_get","parameters":{"type":"object"}}}],"stream":true,"max_tokens":80}`)}
	return assistantDispatchFixture{assistantCanvasFixture: f, scope: scope, generator: NewGeneration(f.workspace.db, binder, nil), request: request}
}

func (f assistantDispatchFixture) quoteAndConfirm(t *testing.T) AssistantModelQuote {
	t.Helper()
	quote, err := f.scope.QuoteAssistantModel(context.Background(), f.editor, f.generator, f.request)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := f.scope.ConfirmAssistantModelQuote(context.Background(), f.editor, f.generator, f.request, quote); err != nil {
		t.Fatal(err)
	}
	return quote
}

func (f assistantDispatchFixture) reserve(t *testing.T, quote AssistantModelQuote) AssistantModelReservation {
	t.Helper()
	result, err := f.scope.ReserveAssistantModel(context.Background(), f.editor, f.generator, f.request, quote)
	if err != nil {
		t.Fatal(err)
	}
	return result
}

func (f assistantDispatchFixture) balance(t *testing.T) int64 {
	t.Helper()
	var account model.TeamPointAccount
	if err := f.workspace.db.First(&account, "team_id = ?", f.teamID).Error; err != nil {
		t.Fatal(err)
	}
	return account.Balance
}

func assistantReply(w http.ResponseWriter) {
	w.Header().Set("Content-Type", "text/event-stream")
	_, _ = io.WriteString(w, "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"id\":\"next\",\"function\":{\"name\":\"canvas_get\",\"arguments\":\"{}\"}}]},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n")
}

func TestTeamAssistantModelDispatchConfirmedAndReplay(t *testing.T) {
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		body, _ := io.ReadAll(r.Body)
		if r.Method != http.MethodPost || r.URL.Path != "/v1/chat/completions" || r.Header.Get("Authorization") != "Bearer synthetic-key" || !strings.Contains(string(body), `"role":"tool"`) {
			t.Errorf("incorrect synthetic upstream request")
		}
		assistantReply(w)
	}))
	defer server.Close()
	f := newAssistantDispatchFixture(t, server.URL)
	ctx := context.Background()
	quote, err := f.scope.QuoteAssistantModel(ctx, f.editor, f.generator, f.request)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := f.scope.DispatchAssistantModel(ctx, f.editor, f.generator, f.request, quote); operations.AsError(err).Reason != "model_confirmation_required" {
		t.Fatalf("unconfirmed dispatch: %v", err)
	}
	if _, err := f.scope.ReserveAssistantModel(ctx, f.editor, f.generator, f.request, quote); operations.AsError(err).Reason != "model_confirmation_required" {
		t.Fatalf("unconfirmed reserve: %v", err)
	}
	if calls.Load() != 0 || f.balance(t) != 30 {
		t.Fatal("unconfirmed request changed state")
	}
	badQuote := quote
	badQuote.Points++
	if _, err := f.scope.ConfirmAssistantModelQuote(ctx, f.editor, f.generator, f.request, badQuote); operations.AsError(err).Reason != "confirmation_mismatch" {
		t.Fatalf("wrong confirmation: %v", err)
	}
	if _, err := f.scope.ConfirmAssistantModelQuote(ctx, f.editor, f.generator, f.request, quote); err != nil {
		t.Fatal(err)
	}
	reservation := f.reserve(t, quote)
	duplicate := f.reserve(t, quote)
	if reservation.Points != 7 || reservation.Replayed || !duplicate.Replayed || duplicate.TaskID != reservation.TaskID || f.balance(t) != 23 {
		t.Fatalf("reservation or replay: %+v %+v", reservation, duplicate)
	}
	if task, err := repository.New(f.workspace.db).ClaimNextTask("worker", time.Minute); err != nil || task != nil {
		t.Fatalf("assistant task entered worker queue: %+v %v", task, err)
	}
	view, err := f.service.PointAccount(f.teamID, f.owner)
	if err != nil || view.Account.Balance != 23 {
		t.Fatalf("account reconcile during reserve: %+v %v", view, err)
	}
	usage, err := f.service.MemberPointUsage(f.teamID, f.owner)
	if err != nil {
		t.Fatal(err)
	}
	found := false
	for _, item := range usage {
		if item.MemberID == f.editorID && item.Reserved == 7 {
			found = true
		}
	}
	if !found {
		t.Fatalf("assistant reserve absent from quota: %+v", usage)
	}
	first, err := f.scope.DispatchAssistantModel(ctx, f.editor, f.generator, f.request, quote)
	if err != nil || first.Replayed || calls.Load() != 1 || !strings.Contains(string(first.Body), "tool_calls") {
		t.Fatalf("dispatch: %+v %v calls=%d", first, err, calls.Load())
	}
	replayed, err := f.scope.DispatchAssistantModel(ctx, f.editor, f.generator, f.request, quote)
	if err != nil || !replayed.Replayed || string(replayed.Body) != string(first.Body) || calls.Load() != 1 || f.balance(t) != 23 {
		t.Fatalf("original response replay: %+v %v calls=%d", replayed, err, calls.Load())
	}
	changed := f.request
	changed.Wire = json.RawMessage(strings.Replace(string(changed.Wire), "画布内容", "其他内容", 1))
	if _, err := f.scope.DispatchAssistantModel(ctx, f.editor, f.generator, changed, quote); err == nil || calls.Load() != 1 {
		t.Fatalf("changed request replay accepted: %v", err)
	}
	var call model.TeamAssistantModelCall
	if err := f.workspace.db.First(&call, "turn_id = ? AND call_id = ?", f.scope.TurnID(), f.request.CallID).Error; err != nil {
		t.Fatal(err)
	}
	var charge model.TeamGenerationCharge
	if err := f.workspace.db.First(&charge, "id = ?", call.ChargeID).Error; err != nil || charge.Status != "settled" {
		t.Fatalf("settlement: %+v %v", charge, err)
	}
	if strings.Contains(call.ResponseBody, "synthetic-key") || strings.Contains(call.SessionHash, f.editor) {
		t.Fatal("model call record exposed credentials")
	}
	if err := f.workspace.db.Model(&model.TeamAssistantModelCall{}).Where("turn_id = ? AND call_id = ?", call.TurnID, call.CallID).Update("response_body", "changed").Error; err != nil {
		t.Fatal(err)
	}
	if _, err := f.scope.DispatchAssistantModel(ctx, f.editor, f.generator, f.request, quote); operations.AsError(err).Reason != "model_receipt_unavailable" || calls.Load() != 1 {
		t.Fatalf("damaged receipt replay: %v calls=%d", err, calls.Load())
	}
}

func TestTeamAssistantModelReadOnlyEditorAndViewer(t *testing.T) {
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { calls.Add(1); assistantReply(w) }))
	defer server.Close()
	f := newAssistantDispatchFixture(t, server.URL)
	ctx := context.Background()
	scope, err := f.workspace.BindAssistantCanvas(ctx, f.editor, "assistant-canvas", AssistantRead)
	if err != nil {
		t.Fatal(err)
	}
	if err := scope.BindSession(ctx, f.editor, f.request.SessionID); err != nil {
		t.Fatal(err)
	}
	quote, err := scope.QuoteAssistantModel(ctx, f.editor, f.generator, f.request)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := scope.ConfirmAssistantModelQuote(ctx, f.editor, f.generator, f.request, quote); err != nil {
		t.Fatal(err)
	}
	if _, err := scope.ReserveAssistantModel(ctx, f.editor, f.generator, f.request, quote); err != nil {
		t.Fatal(err)
	}
	if _, err := scope.DispatchAssistantModel(ctx, f.editor, f.generator, f.request, quote); err != nil || calls.Load() != 1 || f.balance(t) != 23 {
		t.Fatalf("read-only editor dispatch: %v calls=%d", err, calls.Load())
	}
	if _, err := assistantWrite(t, scope, f.editor, "canvas.nodes.create", "readonly-write", map[string]any{"canvasId": "assistant-canvas", "expectedRevision": 1, "nodes": []any{map[string]any{"title": "不应创建", "type": "text"}}}); err == nil {
		t.Fatal("read-only assistant modified canvas")
	}
	viewer, err := f.workspace.BindAssistantCanvas(ctx, f.viewer, "assistant-canvas", AssistantRead)
	if err != nil {
		t.Fatal(err)
	}
	if err := viewer.BindSession(ctx, f.viewer, f.request.SessionID); err != nil {
		t.Fatal(err)
	}
	if _, err := viewer.QuoteAssistantModel(ctx, f.viewer, f.generator, f.request); !errors.Is(err, ErrForbidden) || calls.Load() != 1 || f.balance(t) != 23 {
		t.Fatalf("viewer spent team points: %v calls=%d", err, calls.Load())
	}
}

func TestTeamAssistantModelCompletedReplayAfterReopen(t *testing.T) {
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { calls.Add(1); assistantReply(w) }))
	defer server.Close()
	f := newAssistantDispatchFixture(t, server.URL)
	quote := f.quoteAndConfirm(t)
	f.reserve(t, quote)
	original, err := f.scope.DispatchAssistantModel(context.Background(), f.editor, f.generator, f.request, quote)
	if err != nil {
		t.Fatal(err)
	}
	dsn := f.workspace.db.Dialector.(*sqlite.Dialector).DSN
	old, err := f.workspace.db.DB()
	if err != nil {
		t.Fatal(err)
	}
	if err := old.Close(); err != nil {
		t.Fatal(err)
	}
	db, err := gorm.Open(sqlite.Open(dsn), &gorm.Config{})
	if err != nil {
		t.Fatal(err)
	}
	connection, _ := db.DB()
	connection.SetMaxOpenConns(1)
	t.Cleanup(func() { _ = connection.Close() })
	workspace := NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	scope, err := workspace.RestoreAssistantCanvas(context.Background(), f.editor, f.scope.TurnID())
	if err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(db).SaveTextRates(1, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 8, MaxOutputTokens: 100}}, "owner"); err != nil {
		t.Fatal(err)
	}
	binder := f.generator.binder.(assistantPricingFixtureBinder)
	binder.config.APIKey = "rotated-synthetic-key"
	generator := NewGeneration(db, binder, nil)
	reservation, err := scope.ReserveAssistantModel(context.Background(), f.editor, generator, f.request, quote)
	if err != nil || !reservation.Replayed || reservation.State != model.TeamTextReceived {
		t.Fatalf("reservation replay after reopen: %+v %v", reservation, err)
	}
	response, err := scope.DispatchAssistantModel(context.Background(), f.editor, generator, f.request, quote)
	if err != nil || !response.Replayed || string(response.Body) != string(original.Body) || calls.Load() != 1 {
		t.Fatalf("completed replay after reopen: %+v %v calls=%d", response, err, calls.Load())
	}
}

func TestTeamAssistantModelDispatchRevocationAndChangedSnapshot(t *testing.T) {
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { calls.Add(1); assistantReply(w) }))
	defer server.Close()
	t.Run("member downgraded after reserve", func(t *testing.T) {
		f := newAssistantDispatchFixture(t, server.URL)
		quote := f.quoteAndConfirm(t)
		f.reserve(t, quote)
		if err := f.service.UpdateMember(f.teamID, f.editorID, f.owner, RoleViewer, nil); err != nil {
			t.Fatal(err)
		}
		if _, err := f.scope.DispatchAssistantModel(context.Background(), f.editor, f.generator, f.request, quote); !errors.Is(err, ErrForbidden) || calls.Load() != 0 {
			t.Fatalf("downgraded dispatch: %v", err)
		}
		if f.balance(t) != 23 {
			t.Fatal("revocation changed the reservation")
		}
		cancelled, err := f.scope.CancelAssistantModelReservation(context.Background(), f.editor, f.request.CallID)
		if err != nil || cancelled.State != model.TeamTextNotSent || f.balance(t) != 30 {
			t.Fatalf("refund unsent after downgrade: %+v %v", cancelled, err)
		}
	})
	t.Run("changed rate and config", func(t *testing.T) {
		f := newAssistantDispatchFixture(t, server.URL)
		quote := f.quoteAndConfirm(t)
		f.reserve(t, quote)
		binder := f.generator.binder.(assistantPricingFixtureBinder)
		binder.config.APIKey = "different-synthetic-key"
		changedGenerator := NewGeneration(f.workspace.db, binder, nil)
		if _, err := f.scope.DispatchAssistantModel(context.Background(), f.editor, changedGenerator, f.request, quote); operations.AsError(err).Reason != "model_quote_changed" || calls.Load() != 0 {
			t.Fatalf("changed credential fingerprint: %v", err)
		}
		if _, err := points.New(f.workspace.db).SaveTextRates(1, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 8, MaxOutputTokens: 100}}, "owner"); err != nil {
			t.Fatal(err)
		}
		if _, err := f.scope.DispatchAssistantModel(context.Background(), f.editor, f.generator, f.request, quote); operations.AsError(err).Reason != "model_quote_changed" || calls.Load() != 0 {
			t.Fatalf("stale rate dispatch: %v", err)
		}
		if _, err := f.scope.CancelAssistantModelReservation(context.Background(), f.editor, f.request.CallID); err != nil || f.balance(t) != 30 {
			t.Fatalf("stale reserve refund: %v", err)
		}
	})
	t.Run("member revoked", func(t *testing.T) {
		f := newAssistantDispatchFixture(t, server.URL)
		quote := f.quoteAndConfirm(t)
		f.reserve(t, quote)
		if err := f.service.UpdateMember(f.teamID, f.editorID, f.owner, RoleEditor, teamBool(false)); err != nil {
			t.Fatal(err)
		}
		if _, err := f.scope.DispatchAssistantModel(context.Background(), f.editor, f.generator, f.request, quote); !errors.Is(err, ErrCredentials) || calls.Load() != 0 {
			t.Fatalf("revoked dispatch: %v", err)
		}
	})
}

func TestTeamAssistantModelDispatchUncertainTimeoutAndReopen(t *testing.T) {
	entered, release := make(chan struct{}), make(chan struct{})
	var releaseOnce sync.Once
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		calls.Add(1)
		close(entered)
		<-release
		assistantReply(w)
	}))
	defer func() { releaseOnce.Do(func() { close(release) }); server.Close() }()
	f := newAssistantDispatchFixture(t, server.URL)
	quote := f.quoteAndConfirm(t)
	f.reserve(t, quote)
	ctx, cancel := context.WithTimeout(context.Background(), 1500*time.Millisecond)
	defer cancel()
	done := make(chan error, 1)
	go func() {
		_, err := f.scope.DispatchAssistantModel(ctx, f.editor, f.generator, f.request, quote)
		done <- err
	}()
	select {
	case <-entered:
	case <-time.After(5 * time.Second):
		t.Fatal("synthetic model was not called")
	}
	if _, err := f.scope.CancelAssistantModelReservation(context.Background(), f.editor, f.request.CallID); operations.AsError(err).Reason != "model_dispatch_pending" {
		t.Fatalf("in-flight refund allowed: %v", err)
	}
	if _, err := f.scope.DispatchAssistantModel(context.Background(), f.editor, f.generator, f.request, quote); operations.AsError(err).Reason != "model_dispatch_pending" || calls.Load() != 1 {
		t.Fatalf("in-flight duplicate: %v calls=%d", err, calls.Load())
	}
	if err := <-done; err == nil || !errors.Is(ctx.Err(), context.DeadlineExceeded) {
		t.Fatalf("timed-out model request did not remain uncertain: %v", err)
	}
	releaseOnce.Do(func() { close(release) })
	var call model.TeamAssistantModelCall
	if err := f.workspace.db.First(&call, "turn_id = ? AND call_id = ?", f.scope.TurnID(), f.request.CallID).Error; err != nil || call.State != model.TeamTextUnknown || f.balance(t) != 23 {
		t.Fatalf("uncertain state: %+v %v", call, err)
	}
	var charge model.TeamGenerationCharge
	if err := f.workspace.db.First(&charge, "id = ?", call.ChargeID).Error; err != nil {
		t.Fatal(err)
	}
	if blocked, err := generation.TeamTextRefundBlocked(f.workspace.db, charge); err != nil || !blocked {
		t.Fatalf("shared refund fence: blocked=%t err=%v", blocked, err)
	}
	if _, err := f.service.PointAccount(f.teamID, f.owner); err != nil || f.balance(t) != 23 {
		t.Fatalf("account reconciliation refunded uncertain send: %v", err)
	}
	dsn := f.workspace.db.Dialector.(*sqlite.Dialector).DSN
	connection, err := f.workspace.db.DB()
	if err != nil {
		t.Fatal(err)
	}
	if err := connection.Close(); err != nil {
		t.Fatal(err)
	}
	db, err := gorm.Open(sqlite.Open(dsn), &gorm.Config{})
	if err != nil {
		t.Fatal(err)
	}
	reopened, _ := db.DB()
	reopened.SetMaxOpenConns(1)
	t.Cleanup(func() { _ = reopened.Close() })
	workspace := NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	scope, err := workspace.RestoreAssistantCanvas(context.Background(), f.editor, f.scope.TurnID())
	if err != nil {
		t.Fatal(err)
	}
	generator := NewGeneration(db, assistantPricingFixtureBinder{revision: 1, config: generation.Config{APIFormat: "openai", InterfaceType: "chat-completion", BaseURL: server.URL, APIKey: "synthetic-key", Model: "model", Count: "1"}}, nil)
	if _, err := scope.DispatchAssistantModel(context.Background(), f.editor, generator, f.request, quote); operations.AsError(err).Reason != "model_dispatch_pending" || calls.Load() != 1 {
		t.Fatalf("uncertain resend after reopen: %v calls=%d", err, calls.Load())
	}
	if _, err := scope.CancelAssistantModelReservation(context.Background(), f.editor, f.request.CallID); operations.AsError(err).Reason != "model_dispatch_pending" {
		t.Fatalf("uncertain refund after reopen: %v", err)
	}
	statuses, err := scope.ModelCallStatuses(context.Background(), f.editor)
	if err != nil || len(statuses) != 1 || statuses[0].State != model.TeamTextUnknown || statuses[0].ChargeStatus != "reserved" || statuses[0].Points != 7 {
		t.Fatalf("uncertain status after reopen: %+v %v", statuses, err)
	}
	if _, err := scope.ModelCallStatuses(context.Background(), f.otherEditor); !errors.Is(err, ErrForbidden) {
		t.Fatalf("another member read model status: %v", err)
	}
	if err := db.Model(&model.TeamTextSubmission{}).Where("task_id = ?", call.TaskID).Update("charge_fingerprint", "corrupted").Error; err != nil {
		t.Fatal(err)
	}
	if _, err := scope.ModelCallStatuses(context.Background(), f.editor); operations.AsError(err).Reason != "model_receipt_unavailable" {
		t.Fatalf("corrupt charge binding was displayed: %v", err)
	}
}

func TestTeamAssistantModelDispatchInterruptedClaimAfterReopen(t *testing.T) {
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { calls.Add(1); assistantReply(w) }))
	defer server.Close()
	f := newAssistantDispatchFixture(t, server.URL)
	quote := f.quoteAndConfirm(t)
	f.reserve(t, quote)
	var call model.TeamAssistantModelCall
	var proposal model.TeamAssistantModelProposal
	if err := f.workspace.db.First(&call, "turn_id = ? AND call_id = ?", f.scope.TurnID(), f.request.CallID).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.workspace.db.First(&proposal, "turn_id = ? AND call_id = ?", f.scope.TurnID(), f.request.CallID).Error; err != nil {
		t.Fatal(err)
	}
	binder := f.generator.binder.(assistantPricingFixtureBinder)
	wire, _, err := assistantModelWireRequest(context.Background(), binder.config, f.request)
	if err != nil {
		t.Fatal(err)
	}
	if err := f.scope.claimAssistantModelSend(context.Background(), f.editor, f.generator, f.request, quote, call, proposal, "interrupted-send", wire); err != nil {
		t.Fatal(err)
	}
	dsn := f.workspace.db.Dialector.(*sqlite.Dialector).DSN
	old, err := f.workspace.db.DB()
	if err != nil {
		t.Fatal(err)
	}
	if err := old.Close(); err != nil {
		t.Fatal(err)
	}
	db, err := gorm.Open(sqlite.Open(dsn), &gorm.Config{})
	if err != nil {
		t.Fatal(err)
	}
	connection, _ := db.DB()
	connection.SetMaxOpenConns(1)
	t.Cleanup(func() { _ = connection.Close() })
	workspace := NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	scope, err := workspace.RestoreAssistantCanvas(context.Background(), f.editor, f.scope.TurnID())
	if err != nil {
		t.Fatal(err)
	}
	generator := NewGeneration(db, binder, nil)
	if _, err := scope.DispatchAssistantModel(context.Background(), f.editor, generator, f.request, quote); operations.AsError(err).Reason != "model_dispatch_pending" || calls.Load() != 0 {
		t.Fatalf("interrupted dispatch was sent again: %v calls=%d", err, calls.Load())
	}
	if _, err := scope.CancelAssistantModelReservation(context.Background(), f.editor, f.request.CallID); operations.AsError(err).Reason != "model_dispatch_pending" {
		t.Fatalf("interrupted dispatch was refunded: %v", err)
	}
	var charge model.TeamGenerationCharge
	if err := db.First(&charge, "id = ?", call.ChargeID).Error; err != nil {
		t.Fatal(err)
	}
	if blocked, err := generation.TeamTextRefundBlocked(db, charge); err != nil || !blocked {
		t.Fatalf("interrupted refund fence: blocked=%t err=%v", blocked, err)
	}
}

func TestTeamAssistantModelDispatchNoConnectionAndIncompleteStream(t *testing.T) {
	t.Run("no connection refunds once", func(t *testing.T) {
		server := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { t.Error("unexpected request") }))
		f := newAssistantDispatchFixture(t, server.URL)
		quote := f.quoteAndConfirm(t)
		f.reserve(t, quote)
		server.Close()
		_, err := f.scope.DispatchAssistantModel(context.Background(), f.editor, f.generator, f.request, quote)
		var notSent generation.RequestNotSentError
		if !errors.As(err, &notSent) || f.balance(t) != 30 {
			t.Fatalf("definite no connection: %v balance=%d", err, f.balance(t))
		}
		cancelled, err := f.scope.CancelAssistantModelReservation(context.Background(), f.editor, f.request.CallID)
		if err != nil || !cancelled.Replayed || f.balance(t) != 30 {
			t.Fatalf("refund replay: %+v %v", cancelled, err)
		}
	})
	t.Run("incomplete stream blocks refund", func(t *testing.T) {
		var calls atomic.Int32
		server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
			calls.Add(1)
			w.Header().Set("Content-Type", "text/event-stream")
			_, _ = io.WriteString(w, "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n")
		}))
		defer server.Close()
		f := newAssistantDispatchFixture(t, server.URL)
		quote := f.quoteAndConfirm(t)
		f.reserve(t, quote)
		_, err := f.scope.DispatchAssistantModel(context.Background(), f.editor, f.generator, f.request, quote)
		var unknown generation.SubmissionUnknownError
		if !errors.As(err, &unknown) || f.balance(t) != 23 || calls.Load() != 1 {
			t.Fatalf("incomplete stream: %v balance=%d", err, f.balance(t))
		}
		if _, err := f.scope.CancelAssistantModelReservation(context.Background(), f.editor, f.request.CallID); operations.AsError(err).Reason != "model_dispatch_pending" {
			t.Fatalf("incomplete stream refunded: %v", err)
		}
	})
}

func TestTeamAssistantModelReserveAtomicAndQuota(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { t.Error("unexpected model request") }))
	defer server.Close()
	f := newAssistantDispatchFixture(t, server.URL)
	quote := f.quoteAndConfirm(t)
	if err := f.workspace.db.Exec(`CREATE TRIGGER assistant_reserve_failure BEFORE INSERT ON dxtv_team_point_events WHEN NEW.kind = 'reserve' BEGIN SELECT RAISE(ABORT, 'synthetic reserve failure'); END`).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := f.scope.ReserveAssistantModel(context.Background(), f.editor, f.generator, f.request, quote); err == nil {
		t.Fatal("reserve succeeded despite failed ledger insert")
	}
	for _, value := range []any{&model.Task{}, &model.TeamGenerationCharge{}, &model.TeamTextSubmission{}, &model.TeamAssistantModelCall{}} {
		var count int64
		if err := f.workspace.db.Model(value).Count(&count).Error; err != nil || count != 0 {
			t.Fatalf("failed reserve left %T: %d %v", value, count, err)
		}
	}
	if f.balance(t) != 30 {
		t.Fatal("failed reserve charged points")
	}
	if err := f.workspace.db.Exec(`DROP TRIGGER assistant_reserve_failure`).Error; err != nil {
		t.Fatal(err)
	}
	limit := int64(7)
	if err := f.service.SetMemberPointLimit(f.teamID, f.editorID, f.owner, &limit, 0); err != nil {
		t.Fatal(err)
	}
	const count = 2
	results := make([]AssistantModelReservation, count)
	errorsByCall := make([]error, count)
	var wait sync.WaitGroup
	for i := range results {
		wait.Add(1)
		go func(i int) {
			defer wait.Done()
			results[i], errorsByCall[i] = f.scope.ReserveAssistantModel(context.Background(), f.editor, f.generator, f.request, quote)
		}(i)
	}
	wait.Wait()
	if errorsByCall[0] != nil || errorsByCall[1] != nil || results[0].TaskID != results[1].TaskID || results[0].Replayed == results[1].Replayed || f.balance(t) != 23 {
		t.Fatalf("concurrent reserve: %+v %+v %v", results, errorsByCall, f.balance(t))
	}
	second := f.request
	second.CallID = "second-call"
	secondQuote, err := f.scope.QuoteAssistantModel(context.Background(), f.editor, f.generator, second)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := f.scope.ConfirmAssistantModelQuote(context.Background(), f.editor, f.generator, second, secondQuote); err != nil {
		t.Fatal(err)
	}
	if _, err := f.scope.ReserveAssistantModel(context.Background(), f.editor, f.generator, second, secondQuote); !errors.Is(err, ErrGenerationQuota) || f.balance(t) != 23 {
		t.Fatalf("member quota bypassed: %v", err)
	}
}

func TestTeamAssistantModelConcurrentReserveAcrossConnections(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { t.Error("unexpected model request") }))
	defer server.Close()
	f := newAssistantDispatchFixture(t, server.URL)
	quote := f.quoteAndConfirm(t)
	dsn := f.workspace.db.Dialector.(*sqlite.Dialector).DSN
	otherDB, err := gorm.Open(sqlite.Open(dsn), &gorm.Config{})
	if err != nil {
		t.Fatal(err)
	}
	connection, _ := otherDB.DB()
	connection.SetMaxOpenConns(1)
	t.Cleanup(func() { _ = connection.Close() })
	workspace := NewCanvasWorkspace(otherDB, canvas.New(repository.New(otherDB), nil), nil, nil)
	otherScope, err := workspace.RestoreAssistantCanvas(context.Background(), f.editor, f.scope.TurnID())
	if err != nil {
		t.Fatal(err)
	}
	otherGenerator := NewGeneration(otherDB, f.generator.binder, nil)
	start := make(chan struct{})
	results := make([]AssistantModelReservation, 2)
	errs := make([]error, 2)
	var wait sync.WaitGroup
	for index, target := range []struct {
		scope     *AssistantCanvas
		generator *Generation
	}{{f.scope, f.generator}, {otherScope, otherGenerator}} {
		wait.Add(1)
		go func(index int, scope *AssistantCanvas, generator *Generation) {
			defer wait.Done()
			<-start
			results[index], errs[index] = scope.ReserveAssistantModel(context.Background(), f.editor, generator, f.request, quote)
		}(index, target.scope, target.generator)
	}
	close(start)
	wait.Wait()
	if errs[0] != nil && errs[1] != nil {
		t.Fatalf("both reservations failed: %v", errs)
	}
	replay, err := f.scope.ReserveAssistantModel(context.Background(), f.editor, f.generator, f.request, quote)
	if err != nil || !replay.Replayed || f.balance(t) != 23 {
		t.Fatalf("cross-connection replay: %+v %v balance=%d", replay, err, f.balance(t))
	}
	var calls, charges int64
	if err := f.workspace.db.Model(&model.TeamAssistantModelCall{}).Count(&calls).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.workspace.db.Model(&model.TeamGenerationCharge{}).Count(&charges).Error; err != nil || calls != 1 || charges != 1 {
		t.Fatalf("cross-connection charged more than once: calls=%d charges=%d err=%v", calls, charges, err)
	}
}

func TestTeamAssistantModelClaimRechecksRevocation(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { t.Error("unexpected model request") }))
	defer server.Close()
	f := newAssistantDispatchFixture(t, server.URL)
	quote := f.quoteAndConfirm(t)
	f.reserve(t, quote)
	var call model.TeamAssistantModelCall
	var proposal model.TeamAssistantModelProposal
	if err := f.workspace.db.First(&call, "turn_id = ? AND call_id = ?", f.scope.TurnID(), f.request.CallID).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.workspace.db.First(&proposal, "turn_id = ? AND call_id = ?", f.scope.TurnID(), f.request.CallID).Error; err != nil {
		t.Fatal(err)
	}
	binder := f.generator.binder.(assistantPricingFixtureBinder)
	wire, _, err := assistantModelWireRequest(context.Background(), binder.config, f.request)
	if err != nil {
		t.Fatal(err)
	}
	if err := f.service.UpdateMember(f.teamID, f.editorID, f.owner, RoleViewer, nil); err != nil {
		t.Fatal(err)
	}
	if err := f.scope.claimAssistantModelSend(context.Background(), f.editor, f.generator, f.request, quote, call, proposal, "synthetic-send", wire); !errors.Is(err, ErrForbidden) {
		t.Fatalf("claim accepted downgraded member: %v", err)
	}
	var submission model.TeamTextSubmission
	if err := f.workspace.db.First(&submission, "task_id = ?", call.TaskID).Error; err != nil || submission.State != model.TeamTextReady || f.balance(t) != 23 {
		t.Fatalf("failed claim changed state: %+v %v", submission, err)
	}
}

func TestTeamAssistantModelStreamRequiresCompleteEvents(t *testing.T) {
	const final = "data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\n"
	if !assistantCompleteStream([]byte(final+"data: [DONE]\n\n"), "text/event-stream; charset=utf-8") {
		t.Fatal("complete stream rejected")
	}
	for _, stream := range []string{final + "data: [DONE]", final + "data: [DONE]\n", "data: [DONE]\n\n", final + "data: [DONE]\n\ndata: {}\n\n"} {
		if assistantCompleteStream([]byte(stream), "text/event-stream") {
			t.Fatalf("incomplete stream accepted: %q", stream)
		}
	}
}

func TestTeamAssistantModelSchemaIndexes(t *testing.T) {
	f := newAssistantCanvasFixture(t)
	if err := f.workspace.db.AutoMigrate(&model.TeamAssistantModelCall{}); err != nil {
		t.Fatal(err)
	}
	var indexes []struct {
		Name      string
		TableName string `gorm:"column:tbl_name"`
		SQL       *string
	}
	if err := f.workspace.db.Raw(`SELECT name, tbl_name, sql FROM sqlite_master WHERE type = 'index' AND tbl_name IN ('dxtv_team_assistant_turns', 'dxtv_team_assistant_operations', 'dxtv_team_assistant_receipts', 'dxtv_team_assistant_model_proposals', 'dxtv_team_assistant_model_calls') ORDER BY tbl_name, name`).Scan(&indexes).Error; err != nil {
		t.Fatal(err)
	}
	seen := map[string]bool{}
	for _, index := range indexes {
		seen[index.Name] = true
		t.Logf("%s: %s", index.TableName, index.Name)
	}
	for _, name := range []string{"idx_team_assistant_turn_scope", "idx_team_assistant_call_scope", "idx_dxtv_team_assistant_model_calls_task_id", "idx_dxtv_team_assistant_model_calls_charge_id"} {
		if !seen[name] {
			t.Fatalf("missing assistant index %s", name)
		}
	}
}

func TestTeamAssistantWAVBindingAndUnknownSend(t *testing.T) {
	wav := func(seconds int) []byte {
		const rate = 8000
		data := make([]byte, 44+rate*seconds*2)
		copy(data[:4], "RIFF")
		binary.LittleEndian.PutUint32(data[4:8], uint32(len(data)-8))
		copy(data[8:16], "WAVEfmt ")
		binary.LittleEndian.PutUint32(data[16:20], 16)
		binary.LittleEndian.PutUint16(data[20:22], 1)
		binary.LittleEndian.PutUint16(data[22:24], 1)
		binary.LittleEndian.PutUint32(data[24:28], rate)
		binary.LittleEndian.PutUint32(data[28:32], rate*2)
		binary.LittleEndian.PutUint16(data[32:34], 2)
		binary.LittleEndian.PutUint16(data[34:36], 16)
		copy(data[36:40], "data")
		binary.LittleEndian.PutUint32(data[40:44], uint32(len(data)-44))
		return data
	}
	data := wav(16)
	if _, err := assistantWAV(data, nil, nil); err == nil {
		t.Fatal("unbounded audio accepted")
	}
	start, end := 1.0, 2.0
	segment, err := assistantWAV(data, &start, &end)
	if err != nil || len(segment) != 44+8000*2 {
		t.Fatalf("valid audio segment: %d %v", len(segment), err)
	}
	malformed := append([]byte(nil), data...)
	binary.LittleEndian.PutUint32(malformed[28:32], 1)
	if _, err := assistantWAV(malformed, &start, &end); err == nil {
		t.Fatal("invalid WAV sample rate accepted")
	}
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		if !bytes.Contains(body, []byte(base64.StdEncoding.EncodeToString(segment))) || !bytes.Contains(body, []byte(`"type":"input_audio"`)) {
			t.Error("authorized audio was not delivered")
		}
		calls.Add(1)
		w.Header().Set("Content-Type", "text/event-stream")
		_, _ = io.WriteString(w, "data: {\"choices\":[]}")
	}))
	defer server.Close()
	f := newAssistantDispatchFixture(t, server.URL)
	local := app.NewLocal(repository.New(f.workspace.db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	resource, err := local.ResourceService().UploadLocalFile(f.teamID, "synthetic.wav", int64(len(data)), "audio", 0, 0, 16000, bytes.NewReader(data))
	if err != nil {
		t.Fatal(err)
	}
	asset, _ := json.Marshal(map[string]any{"id": "assistant-audio", "kind": "audio", "title": "synthetic", "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + resource.ID, "bytes": len(data), "mimeType": resource.MimeType}})
	if _, err := f.workspace.CreateAsset(f.editor, asset); err != nil {
		t.Fatal(err)
	}
	attachment := AssistantAttachment{ResourceID: resource.ID, AssetID: "assistant-audio", Kind: "audio", Name: "synthetic.wav", MimeType: resource.MimeType, Bytes: int64(len(data)), Purpose: "analysis", Start: &start, End: &end}
	wire, _ := json.Marshal(map[string]any{"model": "model", "stream": true, "max_tokens": 80, "messages": []any{map[string]any{"role": "user", "content": []any{map[string]any{"type": "input_audio", "input_audio": map[string]any{"data": base64.StdEncoding.EncodeToString(segment), "format": "wav"}}}}}})
	f.request.Wire = wire
	if _, err := f.scope.QuoteAssistantModel(context.Background(), f.editor, f.generator, f.request); operations.AsError(err).Reason != "team_media_scope_denied" {
		t.Fatalf("unbound audio accepted: %v", err)
	}
	inputGenerator := NewGeneration(f.workspace.db, operations.TeamTextDomainBinder{Base: local}, nil)
	media, err := f.scope.BindInput(context.Background(), f.editor, inputGenerator, f.request.SessionID, "", []AssistantAttachment{attachment}, nil)
	if err != nil || len(media) != 1 || media[0].Data != base64.StdEncoding.EncodeToString(segment) {
		t.Fatalf("audio binding: %+v %v", media, err)
	}
	quote := f.quoteAndConfirm(t)
	f.reserve(t, quote)
	if _, err := f.scope.DispatchAssistantModel(context.Background(), f.editor, f.generator, f.request, quote); err == nil || calls.Load() != 1 {
		t.Fatalf("incomplete response was not uncertain: %v calls=%d", err, calls.Load())
	}
	if _, err := f.scope.DispatchAssistantModel(context.Background(), f.editor, f.generator, f.request, quote); err == nil || calls.Load() != 1 || f.balance(t) != 23 {
		t.Fatalf("uncertain audio replayed or refunded: %v calls=%d balance=%d", err, calls.Load(), f.balance(t))
	}
}

func TestTeamAssistantImageBindingAndFrozenDispatch(t *testing.T) {
	const encoded = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jfWQAAAAASUVORK5CYII="
	imageBytes, err := base64.StdEncoding.DecodeString(encoded)
	if err != nil {
		t.Fatal(err)
	}
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		if !bytes.Contains(body, []byte(encoded)) {
			t.Error("model did not receive the authorized synthetic image")
		}
		calls.Add(1)
		assistantReply(w)
	}))
	defer server.Close()
	f := newAssistantDispatchFixture(t, server.URL)
	local := app.NewLocal(repository.New(f.workspace.db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	resource, err := local.ResourceService().UploadLocalFile(f.teamID, "synthetic.png", int64(len(imageBytes)), "image", 1, 1, 0, bytes.NewReader(imageBytes))
	if err != nil {
		t.Fatal(err)
	}
	asset, _ := json.Marshal(map[string]any{"id": "assistant-image", "kind": "image", "title": "synthetic", "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + resource.ID, "width": 1, "height": 1, "bytes": len(imageBytes), "mimeType": "image/png"}})
	if _, err := f.workspace.CreateAsset(f.editor, asset); err != nil {
		t.Fatal(err)
	}
	attachment := AssistantAttachment{ResourceID: resource.ID, AssetID: "assistant-image", Kind: "image", Name: "synthetic.png", MimeType: "image/png", Bytes: int64(len(imageBytes)), Purpose: "analysis"}
	inputGenerator := NewGeneration(f.workspace.db, operations.TeamTextDomainBinder{Base: local}, nil)
	ctx := context.Background()
	wire := func(data string) json.RawMessage {
		raw, _ := json.Marshal(map[string]any{"model": "model", "stream": true, "max_tokens": 80, "messages": []any{map[string]any{"role": "user", "content": []any{map[string]any{"type": "text", "text": "synthetic"}, map[string]any{"type": "image_url", "image_url": map[string]any{"url": "data:image/png;base64," + data}}}}}})
		return raw
	}
	f.request.Wire = wire(encoded)
	if _, err := f.scope.QuoteAssistantModel(ctx, f.editor, f.generator, f.request); operations.AsError(err).Reason != "team_media_scope_denied" {
		t.Fatalf("unbound image accepted: %v", err)
	}
	if _, err := f.scope.BindInput(ctx, f.otherEditor, inputGenerator, f.request.SessionID, "", []AssistantAttachment{attachment}, nil); err == nil {
		t.Fatal("other member bound this turn")
	}
	if _, err := f.scope.BindInput(ctx, f.viewer, inputGenerator, f.request.SessionID, "", []AssistantAttachment{attachment}, nil); err == nil {
		t.Fatal("viewer bound this turn")
	}
	foreign := attachment
	foreign.AssetID = "asset-foreign"
	if _, err := f.scope.BindInput(ctx, f.editor, inputGenerator, f.request.SessionID, "", []AssistantAttachment{foreign}, nil); err == nil {
		t.Fatal("foreign asset accepted")
	}
	foreignMember, err := f.service.Authenticate(f.outsider)
	if err != nil {
		t.Fatal(err)
	}
	foreignResource, err := local.ResourceService().UploadLocalFile(foreignMember.TeamID, "foreign.png", int64(len(imageBytes)), "image", 1, 1, 0, bytes.NewReader(imageBytes))
	if err != nil {
		t.Fatal(err)
	}
	foreign = attachment
	foreign.ResourceID = foreignResource.ID
	if _, err := f.scope.BindInput(ctx, f.editor, inputGenerator, f.request.SessionID, "", []AssistantAttachment{foreign}, nil); err == nil {
		t.Fatal("foreign resource accepted")
	}
	images, err := f.scope.BindInput(ctx, f.editor, inputGenerator, f.request.SessionID, "", []AssistantAttachment{attachment}, nil)
	if err != nil || len(images) != 1 || images[0].Data != encoded {
		t.Fatalf("bind image: %+v %v", images, err)
	}
	if _, err := f.scope.BindInput(ctx, f.editor, inputGenerator, f.request.SessionID, "", []AssistantAttachment{attachment}, nil); err != nil {
		t.Fatalf("same input replay failed: %v", err)
	}
	changed := attachment
	changed.Name = "changed.png"
	if _, err := f.scope.BindInput(ctx, f.editor, inputGenerator, f.request.SessionID, "", []AssistantAttachment{changed}, nil); err == nil {
		t.Fatal("changed input replaced existing binding")
	}
	if _, err := assistantExecute(t, f.scope, f.editor, "asset.get", map[string]string{"assetId": attachment.AssetID}); err != nil {
		t.Fatalf("explicitly attached asset unavailable: %v", err)
	}
	other, err := f.workspace.BindAssistantCanvas(ctx, f.editor, "assistant-canvas", AssistantEdit)
	if err != nil {
		t.Fatal(err)
	}
	const otherSession = "durable:aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
	if err := other.BindSession(ctx, f.editor, otherSession); err != nil {
		t.Fatal(err)
	}
	otherRequest := f.request
	otherRequest.SessionID = otherSession
	if _, err := other.QuoteAssistantModel(ctx, f.editor, f.generator, otherRequest); operations.AsError(err).Reason != "team_media_scope_denied" {
		t.Fatalf("image escaped to another session: %v", err)
	}
	quote := f.quoteAndConfirm(t)
	f.reserve(t, quote)
	tampered := f.request
	tampered.Wire = wire(base64.StdEncoding.EncodeToString([]byte("forged-image")))
	if _, err := f.scope.DispatchAssistantModel(ctx, f.editor, f.generator, tampered, quote); err == nil || calls.Load() != 0 {
		t.Fatalf("changed image dispatched: %v", err)
	}
	first, err := f.scope.DispatchAssistantModel(ctx, f.editor, f.generator, f.request, quote)
	if err != nil || first.Replayed || calls.Load() != 1 {
		t.Fatalf("authorized image dispatch: %+v %v", first, err)
	}
	replay, err := f.scope.DispatchAssistantModel(ctx, f.editor, f.generator, f.request, quote)
	if err != nil || !replay.Replayed || calls.Load() != 1 || f.balance(t) != 23 {
		t.Fatalf("image dispatch replay: %+v %v calls=%d balance=%d", replay, err, calls.Load(), f.balance(t))
	}
}

func TestTeamAssistantModelWireRejectsAmbiguousAndUnboundedRequests(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { t.Error("unexpected request") }))
	defer server.Close()
	f := newAssistantDispatchFixture(t, server.URL)
	for _, wire := range []string{
		`{"model":"model","messages":[{"role":"user","content":"x"}],"stream":true,"max_tokens":80,"max_completion_tokens":80}`,
		`{"model":"model","messages":[{"role":"user","content":"x"}],"stream":true,"max_tokens":81}`,
		`{"model":"model","messages":[{"role":"user","content":"x"}],"stream":true,"max_tokens":80,"n":2}`,
		`{"model":"model","messages":[{"role":"user","content":"x"}],"stream":true,"max_tokens":80,"Model":"other"}`,
		`{"model":"model","messages":[{"role":"user","content":"x"}],"stream":false,"max_tokens":80}`,
		`{"model":"model","messages":[{"role":"user","content":"x"}],"stream":true,"max_tokens":80,"unknown":true}`,
		`{"model":"model","messages":[{"role":"user","content":"x"}],"stream":true,"max_tokens":80,"store":true}`,
		`{"model":"model","messages":[{"role":"user","content":"x"}],"stream":true,"max_tokens":80,"store":null}`,
		`{"model":"model","messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://example.invalid/private"}}]}],"stream":true,"max_tokens":80}`,
		`{"model":"model","messages":[{"role":"user","content":"x","audio":{"data":"private"}}],"stream":true,"max_tokens":80}`,
	} {
		request := f.request
		request.Wire = json.RawMessage(wire)
		if _, err := f.scope.QuoteAssistantModel(context.Background(), f.editor, f.generator, request); !errors.Is(err, ErrGenerationMode) {
			t.Fatalf("unsafe request accepted: %s: %v", wire, err)
		}
	}
}
