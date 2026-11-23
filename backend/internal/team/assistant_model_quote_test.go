package team

import (
	"context"
	"encoding/json"
	"errors"
	"strings"
	"testing"

	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
)

type assistantPricingFixtureBinder struct {
	config   generation.Config
	revision int64
}

func (b assistantPricingFixtureBinder) BindDomain(*gorm.DB) operations.Domain {
	return assistantPricingFixtureDomain{config: b.config, revision: b.revision}
}

type assistantPricingFixtureDomain struct {
	operations.Domain
	config   generation.Config
	revision int64
}

func (d assistantPricingFixtureDomain) TeamTextModel(key string) (generation.Config, int64, error) {
	if key != "fixture::model" {
		return generation.Config{}, 0, ErrGenerationMode
	}
	return d.config, d.revision, nil
}

func (assistantPricingFixtureDomain) AdmitTeamText(string, string, string, string, generation.Input, int64) (*model.Task, generation.Input, error) {
	return nil, generation.Input{}, errors.New("synthetic admission must not run")
}

func assistantPricingGenerator(db *gorm.DB, revision int64) *Generation {
	binder := assistantPricingFixtureBinder{revision: revision, config: generation.Config{APIFormat: "openai", InterfaceType: "chat-completion", BaseURL: "https://example.invalid", APIKey: "synthetic-key", Model: "model", Count: "1"}}
	return NewGeneration(db, binder, nil)
}

func assistantFixtureRequest(callID string) AssistantModelRequest {
	return AssistantModelRequest{CallID: callID, ModelKey: "fixture::model", Prompt: "合成助手输入", CanvasRevision: 1, MaxOutputTokens: 80}
}

func TestTeamAssistantModelQuoteAndConfirmation(t *testing.T) {
	f := newAssistantCanvasFixture(t)
	ctx := context.Background()
	scope, err := f.workspace.BindAssistantCanvas(ctx, f.editor, "assistant-canvas", AssistantRead)
	if err != nil {
		t.Fatal(err)
	}
	generator := assistantPricingGenerator(f.workspace.db, 1)
	request := assistantFixtureRequest("model-call-1")
	if _, err := scope.QuoteAssistantModel(ctx, f.editor, generator, request); !errors.Is(err, ErrGenerationPricing) {
		t.Fatalf("unpriced model: %v", err)
	}
	if _, err := points.New(f.workspace.db).SaveTextRates(0, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 7, MaxOutputTokens: 100}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := f.service.GrantPoints(f.teamID, f.owner, "synthetic-grant", 30, ""); err != nil {
		t.Fatal(err)
	}
	tooLarge := request
	tooLarge.MaxOutputTokens = 101
	if _, err := scope.QuoteAssistantModel(ctx, f.editor, generator, tooLarge); !errors.Is(err, ErrGenerationPricing) {
		t.Fatalf("excess output accepted: %v", err)
	}
	if _, err := scope.ConfirmAssistantModelQuote(ctx, f.editor, generator, request, AssistantModelQuote{}); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("confirmed without quote: %v", err)
	}
	quote, err := scope.QuoteAssistantModel(ctx, f.editor, generator, request)
	if err != nil || quote.State != "quoted" || quote.Points != 7 || quote.MaxOutputTokens != 80 || quote.RateRevision != 1 || quote.ConfigRevision != 1 {
		t.Fatalf("quote: %+v %v", quote, err)
	}
	encoded, _ := json.Marshal(quote)
	if strings.Contains(string(encoded), "synthetic-key") || strings.Contains(string(encoded), request.Prompt) {
		t.Fatalf("quote exposed private request material: %s", encoded)
	}
	mismatch := quote
	mismatch.Points = 0
	if _, err := scope.ConfirmAssistantModelQuote(ctx, f.editor, generator, request, mismatch); operations.AsError(err).Reason != "confirmation_mismatch" {
		t.Fatalf("wrong price confirmed: %v", err)
	}
	changed := request
	changed.Prompt = "不同输入"
	if _, err := scope.ConfirmAssistantModelQuote(ctx, f.editor, generator, changed, quote); operations.AsError(err).Reason != "model_quote_changed" {
		t.Fatalf("changed prompt confirmed: %v", err)
	}
	confirmed, err := scope.ConfirmAssistantModelQuote(ctx, f.editor, generator, request, quote)
	if err != nil || confirmed.State != "confirmed_unreserved" {
		t.Fatalf("confirmation: %+v %v", confirmed, err)
	}
	replayed, err := scope.ConfirmAssistantModelQuote(ctx, f.editor, generator, request, quote)
	if err != nil || replayed != confirmed {
		t.Fatalf("confirmation replay: %+v %v", replayed, err)
	}
	for _, table := range []any{&model.TeamGenerationCharge{}, &model.Task{}, &model.TeamTextSubmission{}} {
		var count int64
		if err := f.workspace.db.Model(table).Count(&count).Error; err != nil || count != 0 {
			t.Fatalf("quote created a charge or task: %T count=%d err=%v", table, count, err)
		}
	}
	var account model.TeamPointAccount
	if err := f.workspace.db.First(&account, "team_id = ?", f.teamID).Error; err != nil || account.Balance != 30 {
		t.Fatalf("quote changed points: %+v %v", account, err)
	}
}

func TestTeamAssistantModelQuoteStalenessAndAuthorization(t *testing.T) {
	f := newAssistantCanvasFixture(t)
	ctx := context.Background()
	if _, err := points.New(f.workspace.db).SaveTextRates(0, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 7, MaxOutputTokens: 100}}, "owner"); err != nil {
		t.Fatal(err)
	}
	generator := assistantPricingGenerator(f.workspace.db, 1)
	scope, err := f.workspace.BindAssistantCanvas(ctx, f.editor, "assistant-canvas", AssistantEdit)
	if err != nil {
		t.Fatal(err)
	}
	request := assistantFixtureRequest("stale-rate")
	quote, err := scope.QuoteAssistantModel(ctx, f.editor, generator, request)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := scope.QuoteAssistantModel(ctx, f.outsider, generator, request); !errors.Is(err, ErrForbidden) {
		t.Fatalf("other team quoted: %v", err)
	}
	viewer, err := f.workspace.BindAssistantCanvas(ctx, f.viewer, "assistant-canvas", AssistantRead)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := viewer.QuoteAssistantModel(ctx, f.viewer, generator, request); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer quoted charge: %v", err)
	}
	if err := f.service.UpdateMember(f.teamID, f.editorID, f.owner, RoleViewer, nil); err != nil {
		t.Fatal(err)
	}
	if _, err := scope.ConfirmAssistantModelQuote(ctx, f.editor, generator, request, quote); !errors.Is(err, ErrForbidden) {
		t.Fatalf("downgraded member confirmed: %v", err)
	}
	if err := f.service.UpdateMember(f.teamID, f.editorID, f.owner, RoleEditor, nil); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(f.workspace.db).SaveTextRates(1, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 9, MaxOutputTokens: 100}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, err := scope.ConfirmAssistantModelQuote(ctx, f.editor, generator, request, quote); operations.AsError(err).Reason != "model_quote_changed" {
		t.Fatalf("stale price confirmed: %v", err)
	}
	request = assistantFixtureRequest("stale-config")
	quote, err = scope.QuoteAssistantModel(ctx, f.editor, generator, request)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := scope.ConfirmAssistantModelQuote(ctx, f.editor, assistantPricingGenerator(f.workspace.db, 2), request, quote); operations.AsError(err).Reason != "model_quote_changed" {
		t.Fatalf("stale model config confirmed: %v", err)
	}
	if _, err := assistantWrite(t, scope, f.editor, "canvas.node.update", "change-canvas", map[string]any{"canvasId": "assistant-canvas", "nodeId": "text-node", "expectedRevision": 1, "patch": map[string]any{"content": "新内容"}}); err != nil {
		t.Fatal(err)
	}
	if _, err := scope.ConfirmAssistantModelQuote(ctx, f.editor, generator, request, quote); operations.AsError(err).Reason != "stale_revision" {
		t.Fatalf("stale canvas confirmed: %v", err)
	}
	closedRequest := assistantFixtureRequest("after-close")
	closedRequest.CanvasRevision = 2
	closedQuote, err := scope.QuoteAssistantModel(ctx, f.editor, generator, closedRequest)
	if err != nil {
		t.Fatal(err)
	}
	if err := scope.End(ctx, f.editor); err != nil {
		t.Fatal(err)
	}
	if _, err := scope.ConfirmAssistantModelQuote(ctx, f.editor, generator, closedRequest, closedQuote); operations.AsError(err).Reason != "team_turn_closed" {
		t.Fatalf("closed turn confirmed: %v", err)
	}
	if _, err := scope.QuoteAssistantModel(ctx, f.editor, generator, closedRequest); operations.AsError(err).Reason != "team_turn_closed" {
		t.Fatalf("closed turn quoted: %v", err)
	}
}

func TestTeamAssistantModelQuotePersistsAcrossDatabaseReopen(t *testing.T) {
	f := newAssistantCanvasFixture(t)
	ctx := context.Background()
	if _, err := points.New(f.workspace.db).SaveTextRates(0, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 7, MaxOutputTokens: 100}}, "owner"); err != nil {
		t.Fatal(err)
	}
	scope, err := f.workspace.BindAssistantCanvas(ctx, f.editor, "assistant-canvas", AssistantEdit)
	if err != nil {
		t.Fatal(err)
	}
	request := assistantFixtureRequest("recover-quote")
	quote, err := scope.QuoteAssistantModel(ctx, f.editor, assistantPricingGenerator(f.workspace.db, 1), request)
	if err != nil {
		t.Fatal(err)
	}
	turnID := scope.TurnID()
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
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	connection.SetMaxOpenConns(1)
	t.Cleanup(func() { _ = connection.Close() })
	workspace := NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	restored, err := workspace.RestoreAssistantCanvas(ctx, f.editor, turnID)
	if err != nil {
		t.Fatal(err)
	}
	confirmed, err := restored.ConfirmAssistantModelQuote(ctx, f.editor, assistantPricingGenerator(db, 1), request, quote)
	if err != nil || confirmed.State != "confirmed_unreserved" {
		t.Fatalf("recovered confirmation: %+v %v", confirmed, err)
	}
}

type syntheticAssistantModel struct{ calls int }

func (m *syntheticAssistantModel) respond() []AssistantToolCall {
	m.calls++
	return []AssistantToolCall{
		{Operation: "canvas.get", Params: json.RawMessage(`{"canvasId":"assistant-canvas"}`)},
		{Operation: "canvas.get", Params: json.RawMessage(`{"canvasId":"personal-canvas"}`)},
		{Operation: "asset.list", Params: json.RawMessage(`{}`)},
		{Operation: "task.get", Params: json.RawMessage(`{}`)},
		{Operation: "canvas.generation.submit", Params: json.RawMessage(`{}`)},
		{Operation: "media.review", Params: json.RawMessage(`{}`)},
		{Operation: "canvas.nodes.create", Params: json.RawMessage(`{"canvasId":"assistant-canvas","expectedRevision":1,"nodes":[{"title":"合成创建","type":"text"}]}`)},
	}
}

func TestTeamAssistantFakeModelUsesOnlyTeamToolBridge(t *testing.T) {
	f := newAssistantCanvasFixture(t)
	ctx := context.Background()
	scope, err := f.workspace.BindAssistantCanvas(ctx, f.editor, "assistant-canvas", AssistantEdit)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(f.workspace.db).SaveTextRates(0, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 7, MaxOutputTokens: 100}}, "owner"); err != nil {
		t.Fatal(err)
	}
	request := assistantFixtureRequest("fake-model")
	generator := assistantPricingGenerator(f.workspace.db, 1)
	quote, err := scope.QuoteAssistantModel(ctx, f.editor, generator, request)
	if err != nil {
		t.Fatal(err)
	}
	if confirmed, err := scope.ConfirmAssistantModelQuote(ctx, f.editor, generator, request, quote); err != nil || confirmed.State != "confirmed_unreserved" {
		t.Fatalf("fake model quote confirmation: %+v %v", confirmed, err)
	}
	model := &syntheticAssistantModel{}
	calls := model.respond()
	if result, err := scope.DispatchTool(ctx, f.editor, "", calls[0]); err != nil || !strings.Contains(string(result.Result), "团队画布") {
		t.Fatalf("team canvas read: %+v %v", result, err)
	}
	if _, err := scope.DispatchTool(ctx, f.editor, "", calls[1]); operations.AsError(err).Reason != "team_canvas_scope_denied" {
		t.Fatalf("fake model read personal canvas: %v", err)
	}
	for _, call := range calls[2:6] {
		if _, err := scope.DispatchTool(ctx, f.editor, "", call); operations.AsError(err).Reason != "team_operation_denied" {
			t.Fatalf("fake model used %s: %v", call.Operation, err)
		}
	}
	create := calls[6]
	first, err := scope.DispatchTool(ctx, f.editor, "fake-model-create", create)
	if err != nil || first.Replayed {
		t.Fatalf("fake tool create: %+v %v", first, err)
	}
	second, err := scope.DispatchTool(ctx, f.editor, "fake-model-create", create)
	if err != nil || !second.Replayed || string(first.Result) != string(second.Result) {
		t.Fatalf("fake tool replay: %+v %v", second, err)
	}
	if _, err := scope.DispatchTool(ctx, f.outsider, "fake-model-create", create); !errors.Is(err, ErrForbidden) {
		t.Fatalf("other member used tool: %v", err)
	}
	viewer, err := f.workspace.BindAssistantCanvas(ctx, f.viewer, "assistant-canvas", AssistantRead)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := viewer.DispatchTool(ctx, f.viewer, "fake-model-create", create); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer used write tool: %v", err)
	}
	if model.calls != 1 {
		t.Fatalf("fake model call count: %d", model.calls)
	}
}
