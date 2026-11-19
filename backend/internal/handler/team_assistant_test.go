package handler

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

type assistantHTTPBinder struct{}

type assistantHTTPDomain struct{ operations.Domain }

func (assistantHTTPBinder) BindDomain(*gorm.DB) operations.Domain { return assistantHTTPDomain{} }

func (assistantHTTPDomain) TeamTextModel(key string) (generation.Config, int64, error) {
	if key != "fixture::model" {
		return generation.Config{}, 0, team.ErrGenerationMode
	}
	return generation.Config{APIFormat: "openai", InterfaceType: "chat-completion", BaseURL: "https://example.invalid", APIKey: "synthetic-key", Model: "model", Count: "1"}, 1, nil
}

func (assistantHTTPDomain) AdmitTeamText(string, string, string, string, generation.Input, int64) (*model.Task, generation.Input, error) {
	return nil, generation.Input{}, errors.New("synthetic task admission must not run")
}

type assistantHTTPFixture struct {
	router      http.Handler
	db          *gorm.DB
	service     *team.Service
	workspace   *team.CanvasWorkspace
	owner       team.Principal
	teamID      string
	editorID    string
	editor      string
	otherEditor string
	viewer      string
	outsider    string
}

func newAssistantHTTPFixture(t *testing.T) assistantHTTPFixture {
	t.Helper()
	gin.SetMode(gin.TestMode)
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "assistant-http.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	if err := database.ConfigurePool(db); err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := database.MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err := db.AutoMigrate(&model.TeamAssistantTurn{}, &model.TeamAssistantOperation{}, &model.TeamAssistantReceipt{}, &model.TeamAssistantModelProposal{}, &model.TeamAssistantModelCall{}); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Workspace{ID: "owner", Name: "owner"}).Error; err != nil {
		t.Fatal(err)
	}
	service := team.New(db)
	owner := team.Principal{WorkspaceID: "owner"}
	group, err := service.Create("owner", "团队")
	if err != nil {
		t.Fatal(err)
	}
	other, err := service.Create("owner", "其他团队")
	if err != nil {
		t.Fatal(err)
	}
	join := func(teamID, login, role string) (string, string) {
		t.Helper()
		_, invitation, err := service.Invite(teamID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		member, token, err := service.Join(invitation, login, login, "synthetic-password")
		if err != nil {
			t.Fatal(err)
		}
		return member.ID, token
	}
	editorID, editor := join(group.ID, "editor", team.RoleEditor)
	_, otherEditor := join(group.ID, "editor-two", team.RoleEditor)
	_, viewer := join(group.ID, "viewer", team.RoleViewer)
	_, outsider := join(other.ID, "outsider", team.RoleEditor)
	canvasService := canvas.New(repository.New(db), nil)
	workspace := team.NewCanvasWorkspace(db, canvasService, nil, nil)
	for _, asset := range []struct{ token, id, content string }{
		{editor, "team-asset", "团队素材"}, {editor, "unreferenced-asset", "未引用素材"}, {outsider, "foreign-asset", "外部素材"},
	} {
		raw, _ := json.Marshal(map[string]any{"id": asset.id, "kind": "text", "title": asset.id, "coverUrl": "", "data": map[string]any{"content": asset.content}, "tags": []string{}})
		if _, err := workspace.CreateAsset(asset.token, raw); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := canvasService.UpsertUserAsset("owner", json.RawMessage(`{"id":"personal-asset","kind":"text","title":"个人素材","coverUrl":"","data":{"content":"个人数据"},"tags":[]}`)); err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.CreateCanvas(editor, json.RawMessage(`{"id":"team-canvas","revision":0,"title":"团队画布","nodes":[{"id":"text","type":"text","title":"文字","metadata":{"content":"原内容","apiKey":"synthetic-secret","assetId":"team-asset"}},{"id":"foreign-reference","type":"text","title":"外部引用","metadata":{"assetId":"foreign-asset"}},{"id":"personal-reference","type":"text","title":"个人引用","metadata":{"assetId":"personal-asset"}}],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.CreateCanvas(editor, json.RawMessage(`{"id":"same-team-canvas","revision":0,"title":"其他画布","nodes":[],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.CreateCanvas(outsider, json.RawMessage(`{"id":"foreign-canvas","revision":0,"title":"外部","nodes":[],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	if _, err := canvasService.UpsertUserCanvasProject("owner", json.RawMessage(`{"id":"personal-canvas","revision":0,"title":"个人","nodes":[],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(db).SaveTextRates(0, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 7, MaxOutputTokens: 100}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := service.GrantPoints(group.ID, owner, "grant", 30, ""); err != nil {
		t.Fatal(err)
	}
	generator := team.NewGeneration(db, assistantHTTPBinder{}, nil)
	router := gin.New()
	RegisterTeamAssistantRoutes(router.Group("/api/team"), service, workspace, generator)
	return assistantHTTPFixture{router: router, db: db, service: service, workspace: workspace, owner: owner, teamID: group.ID, editorID: editorID, editor: editor, otherEditor: otherEditor, viewer: viewer, outsider: outsider}
}

func TestTeamAssistantCapabilitiesBeforeTurn(t *testing.T) {
	f := newAssistantHTTPFixture(t)
	for _, item := range []struct{ token, permission string }{{f.editor, team.AssistantEdit}, {f.viewer, team.AssistantRead}} {
		var result struct {
			CanvasID   string                  `json:"canvasId"`
			Permission string                  `json:"permission"`
			Tools      []operations.Descriptor `json:"tools"`
		}
		assistantHTTPData(t, f.request(t, http.MethodGet, "/api/team/assistant/capabilities?canvasId=team-canvas", item.token, nil), &result)
		if result.CanvasID != "team-canvas" || result.Permission != item.permission || len(result.Tools) == 0 {
			t.Fatalf("invalid discovery: %+v", result)
		}
		for _, descriptor := range result.Tools {
			if item.permission == team.AssistantRead && !descriptor.ReadOnly {
				t.Fatalf("viewer discovered a write tool: %+v", descriptor)
			}
		}
	}
	if response := f.request(t, http.MethodGet, "/api/team/assistant/capabilities?canvasId=foreign-canvas", f.editor, nil); response.Code == http.StatusOK {
		t.Fatal("discovered another team's canvas")
	}
	if response := f.request(t, http.MethodGet, "/api/team/assistant/capabilities?canvasId=team-canvas", "", nil); response.Code == http.StatusOK {
		t.Fatal("unauthenticated discovery accepted")
	}
	var count int64
	if err := f.db.Model(&model.TeamAssistantTurn{}).Count(&count).Error; err != nil || count != 0 {
		t.Fatalf("discovery created turns: %d %v", count, err)
	}
}

func (f assistantHTTPFixture) request(t *testing.T, method, path, token string, body any) *httptest.ResponseRecorder {
	t.Helper()
	var raw []byte
	var err error
	if data, ok := body.(json.RawMessage); ok {
		raw = data
	} else if body != nil {
		raw, err = json.Marshal(body)
		if err != nil {
			t.Fatal(err)
		}
	}
	req := httptest.NewRequest(method, path, bytes.NewReader(raw))
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	if token != "" {
		req.Header.Set("Authorization", "Bearer "+token)
	}
	result := httptest.NewRecorder()
	f.router.ServeHTTP(result, req)
	return result
}

func assistantHTTPData(t *testing.T, response *httptest.ResponseRecorder, value any) {
	t.Helper()
	if response.Code != http.StatusOK {
		t.Fatalf("HTTP %d: %s", response.Code, response.Body.String())
	}
	var envelope struct {
		Data json.RawMessage `json:"data"`
	}
	if err := json.Unmarshal(response.Body.Bytes(), &envelope); err != nil {
		t.Fatal(err)
	}
	if err := json.Unmarshal(envelope.Data, value); err != nil {
		t.Fatal(err)
	}
}

func assistantHTTPBegin(t *testing.T, f assistantHTTPFixture, token, canvasID, permission string) string {
	t.Helper()
	response := f.request(t, "POST", "/api/team/assistant/turns", token, map[string]any{"canvasId": canvasID, "permission": permission})
	var result struct {
		TurnID string `json:"turnId"`
	}
	assistantHTTPData(t, response, &result)
	if result.TurnID == "" {
		t.Fatal("missing turn ID")
	}
	return result.TurnID
}

func TestTeamAssistantHTTPHostTransportIntegration(t *testing.T) {
	bun, err := exec.LookPath("bun")
	if err != nil {
		t.Skip("bun is required for the assistant host integration test")
	}
	f := newAssistantHTTPFixture(t)
	editorTurn := assistantHTTPBegin(t, f, f.editor, "team-canvas", team.AssistantEdit)
	viewerTurn := assistantHTTPBegin(t, f, f.viewer, "team-canvas", team.AssistantRead)
	server := httptest.NewServer(f.router)
	t.Cleanup(server.Close)
	input, err := json.Marshal(map[string]string{"baseUrl": server.URL + "/api/team", "canvasId": "team-canvas", "editorTurn": editorTurn, "editorToken": f.editor, "viewerTurn": viewerTurn, "viewerToken": f.viewer})
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, bun, "--eval", `
import assert from 'node:assert/strict';
import { AsyncLocalStorage } from 'node:async_hooks';
import { createOperationBridge } from './operation-bridge.mjs';
import { createTeamAssistantTransport } from './team-assistant-transport.mjs';
import { newTurnAccumulator, resetTurnAccumulator } from './canvas-turn.mjs';
const input = JSON.parse(await Bun.stdin.text());
const setup = (turnId, token, mode) => {
  const transport = createTeamAssistantTransport({baseUrl: input.baseUrl, getBinding: () => ({turnId, canvasId: input.canvasId, token}), fetchImpl: globalThis.fetch});
  const bridge = createOperationBridge({transport, turnBudgetContext: new AsyncLocalStorage()});
  const turn = resetTurnAccumulator(newTurnAccumulator(), 1, turnId);
  return {bridge, transport, turn, mode};
};
const editor = setup(input.editorTurn, input.editorToken, 'canvas');
assert.ok(await editor.bridge.loadDescriptors() >= 5);
const tools = editor.bridge.buildTools(input.canvasId, [], {aborted: false, permissionMode: editor.mode}, editor.turn, 'durable:synthetic');
const read = tools.find(tool => tool.name === 'canvas_get');
const update = tools.find(tool => tool.name === 'canvas_node_update');
assert.ok(read && update);
const view = await read.execute('read', {});
assert.ok(JSON.stringify(view).includes('team-canvas'));
assert.ok(!JSON.stringify(view).includes('synthetic-secret'));
const args = {nodeId: 'text', expectedRevision: 1, patch: {content: '宿主写入'}, operationId: 'forged'};
const first = JSON.parse((await update.execute('call-1', args)).content[0].text);
const replay = JSON.parse((await update.execute('call-1', args)).content[0].text);
assert.equal(first.replayed, false);
assert.equal(replay.replayed, true);
assert.equal(first.operationId, 'durable:synthetic:call-1');
assert.equal(replay.operationId, first.operationId);
assert.equal(replay.result.revision, first.result.revision);
await assert.rejects(() => read.execute('foreign', {canvasId: 'personal-canvas'}), error => error.reason === 'team_canvas_scope_denied');
const viewer = setup(input.viewerTurn, input.viewerToken, 'read-only');
assert.ok(await viewer.bridge.loadDescriptors() >= 1);
const viewerTools = viewer.bridge.buildTools(input.canvasId, [], {aborted: false, permissionMode: viewer.mode}, viewer.turn, 'durable:viewer');
assert.ok(viewerTools.length > 0 && viewerTools.every(tool => tool.readOnly));
await assert.rejects(() => viewer.transport('POST', '/ops/canvas.node.update', {opId: 'forged', params: {canvasId: input.canvasId, nodeId: 'text', expectedRevision: 2, patch: {title: 'forbidden'}}}, undefined, input.viewerTurn));
const stolenTurn = setup(input.editorTurn, input.viewerToken, 'read-only');
await assert.rejects(() => stolenTurn.bridge.loadDescriptors());
`)
	cmd.Dir = filepath.Join("..", "..", "..", "agent-host")
	cmd.Stdin = bytes.NewReader(input)
	if output, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("synthetic host integration failed: %v\n%s", err, output)
	}
}

func TestTeamAssistantHTTPAuthenticationAndScope(t *testing.T) {
	f := newAssistantHTTPFixture(t)
	base := "/api/team/assistant/turns"
	if result := f.request(t, "POST", base, "", map[string]any{"canvasId": "team-canvas", "permission": "edit"}); result.Code != http.StatusUnauthorized {
		t.Fatalf("anonymous turn: %d %s", result.Code, result.Body.String())
	}
	for _, id := range []string{"foreign-canvas", "personal-canvas"} {
		if result := f.request(t, "POST", base, f.editor, map[string]any{"canvasId": id, "permission": "edit"}); result.Code != http.StatusNotFound && result.Code != http.StatusForbidden {
			t.Fatalf("bound foreign canvas %s: %d %s", id, result.Code, result.Body.String())
		}
	}
	if result := f.request(t, "POST", base, f.viewer, map[string]any{"canvasId": "team-canvas", "permission": "edit"}); result.Code != http.StatusForbidden {
		t.Fatalf("viewer edit turn: %d %s", result.Code, result.Body.String())
	}
	ambiguous := json.RawMessage(`{"canvasId":"team-canvas","CanvasId":"same-team-canvas","permission":"edit"}`)
	if result := f.request(t, "POST", base, f.editor, ambiguous); result.Code != http.StatusBadRequest {
		t.Fatalf("ambiguous binding: %d %s", result.Code, result.Body.String())
	}
	turn := assistantHTTPBegin(t, f, f.editor, "team-canvas", team.AssistantEdit)
	path := base + "/" + turn
	for _, token := range []string{f.otherEditor, f.outsider} {
		if result := f.request(t, "GET", path, token, nil); result.Code != http.StatusForbidden {
			t.Fatalf("foreign member restored turn: %d %s", result.Code, result.Body.String())
		}
	}
	restored := f.request(t, "GET", path, f.editor, nil)
	if restored.Code != http.StatusOK || restored.Header().Get("Cache-Control") != "no-store" || !strings.Contains(restored.Body.String(), `"canvasId":"team-canvas"`) {
		t.Fatalf("restore: %d %s", restored.Code, restored.Body.String())
	}
	if result := f.request(t, "POST", path+"/tools", f.editor, map[string]any{"operation": "canvas.get", "params": map[string]any{"canvasId": "same-team-canvas"}}); result.Code != http.StatusForbidden {
		t.Fatalf("other canvas read: %d %s", result.Code, result.Body.String())
	}
	read := f.request(t, "POST", path+"/tools", f.editor, map[string]any{"operation": "canvas.get", "params": map[string]any{"canvasId": "team-canvas"}})
	if read.Code != http.StatusOK || strings.Contains(read.Body.String(), "synthetic-secret") || !strings.Contains(read.Body.String(), "[redacted]") {
		t.Fatalf("canvas read: %d %s", read.Code, read.Body.String())
	}
	asset := func(id string) *httptest.ResponseRecorder {
		return f.request(t, "POST", path+"/tools", f.editor, map[string]any{"operation": "asset.get", "params": map[string]any{"assetId": id}})
	}
	if result := asset("team-asset"); result.Code != http.StatusOK || !strings.Contains(result.Body.String(), "团队素材") {
		t.Fatalf("referenced team asset: %d %s", result.Code, result.Body.String())
	}
	if result := asset("unreferenced-asset"); result.Code != http.StatusForbidden {
		t.Fatalf("unreferenced team asset: %d %s", result.Code, result.Body.String())
	}
	for _, id := range []string{"foreign-asset", "personal-asset"} {
		if result := asset(id); result.Code != http.StatusNotFound {
			t.Fatalf("foreign asset %s: %d %s", id, result.Code, result.Body.String())
		}
	}
	if result := f.request(t, "POST", path+"/tools", f.editor, map[string]any{"operation": "canvas.generation.submit", "params": map[string]any{}}); result.Code != http.StatusForbidden {
		t.Fatalf("generation tool: %d %s", result.Code, result.Body.String())
	}
	viewerTurn := assistantHTTPBegin(t, f, f.viewer, "team-canvas", team.AssistantRead)
	viewerPath := base + "/" + viewerTurn
	if result := f.request(t, "POST", viewerPath+"/tools", f.viewer, map[string]any{"operation": "canvas.node.update", "operationId": "viewer-write", "params": map[string]any{"canvasId": "team-canvas", "nodeId": "text", "expectedRevision": 1, "patch": map[string]any{"content": "禁止"}}}); result.Code != http.StatusForbidden {
		t.Fatalf("viewer wrote canvas: %d %s", result.Code, result.Body.String())
	}
	if result := f.request(t, "GET", "/api/ops", f.editor, nil); result.Code != http.StatusNotFound {
		t.Fatalf("personal operations exposed: %d", result.Code)
	}
}

func TestTeamAssistantHTTPQuoteReceiptAndRevocation(t *testing.T) {
	f := newAssistantHTTPFixture(t)
	turn := assistantHTTPBegin(t, f, f.editor, "team-canvas", team.AssistantEdit)
	path := "/api/team/assistant/turns/" + turn
	request := team.AssistantModelRequest{CallID: "call-1", ModelKey: "fixture::model", Prompt: "合成提示", CanvasRevision: 1, MaxOutputTokens: 80}
	var quote team.AssistantModelQuote
	assistantHTTPData(t, f.request(t, "POST", path+"/model/quote", f.editor, request), &quote)
	if quote.Points != 7 || quote.MaxOutputTokens != 80 || quote.State != "quoted" {
		t.Fatalf("quote: %+v", quote)
	}
	mismatch := quote
	mismatch.Points = 1
	if result := f.request(t, "POST", path+"/model/confirm-quote", f.editor, map[string]any{"request": request, "confirmation": mismatch}); result.Code != http.StatusBadRequest {
		t.Fatalf("incorrect confirmation: %d %s", result.Code, result.Body.String())
	}
	var confirmed team.AssistantModelQuote
	assistantHTTPData(t, f.request(t, "POST", path+"/model/confirm-quote", f.editor, map[string]any{"request": request, "confirmation": quote}), &confirmed)
	if confirmed.State != "confirmed_unreserved" {
		t.Fatalf("confirmation implies reservation: %+v", confirmed)
	}
	for _, suffix := range []string{"/model/send", "/model/submit", "/model/chat"} {
		if result := f.request(t, "POST", path+suffix, f.editor, map[string]any{}); result.Code != http.StatusNotFound {
			t.Fatalf("model sending route exposed: %s %d", suffix, result.Code)
		}
	}
	var charges, tasks int64
	if err := f.db.Model(&model.TeamGenerationCharge{}).Count(&charges).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.db.Model(&model.Task{}).Count(&tasks).Error; err != nil || charges != 0 || tasks != 0 {
		t.Fatalf("quote created paid work: charges=%d tasks=%d err=%v", charges, tasks, err)
	}
	var account model.TeamPointAccount
	if err := f.db.First(&account, "team_id = ?", f.teamID).Error; err != nil || account.Balance != 30 {
		t.Fatalf("quote changed balance: %+v %v", account, err)
	}
	params := map[string]any{"canvasId": "team-canvas", "nodeId": "text", "expectedRevision": 1, "patch": map[string]any{"content": "修改"}}
	if result := f.request(t, "POST", path+"/tools", f.editor, map[string]any{"operation": "canvas.node.update", "params": params}); result.Code != http.StatusBadRequest {
		t.Fatalf("missing operation ID: %d %s", result.Code, result.Body.String())
	}
	body := map[string]any{"operation": "canvas.node.update", "operationId": "stable-op", "params": params}
	var first, replay team.AssistantToolResult
	assistantHTTPData(t, f.request(t, "POST", path+"/tools", f.editor, body), &first)
	assistantHTTPData(t, f.request(t, "POST", path+"/tools", f.editor, body), &replay)
	if first.Replayed || !replay.Replayed || string(first.Result) != string(replay.Result) {
		t.Fatalf("tool replay: %+v %+v", first, replay)
	}
	if err := f.service.UpdateMember(f.teamID, f.editorID, f.owner, team.RoleViewer, nil); err != nil {
		t.Fatal(err)
	}
	if result := f.request(t, "POST", path+"/tools", f.editor, body); result.Code != http.StatusForbidden {
		t.Fatalf("downgraded replay: %d %s", result.Code, result.Body.String())
	}
	if result := f.request(t, "POST", path+"/tools", f.editor, map[string]any{"operation": "canvas.get", "params": map[string]any{"canvasId": "team-canvas"}}); result.Code != http.StatusOK {
		t.Fatalf("downgraded read: %d %s", result.Code, result.Body.String())
	}
	if err := f.service.UpdateMember(f.teamID, f.editorID, f.owner, team.RoleEditor, nil); err != nil {
		t.Fatal(err)
	}
	params["patch"] = map[string]any{"content": "不同内容"}
	if result := f.request(t, "POST", path+"/tools", f.editor, body); result.Code != http.StatusConflict {
		t.Fatalf("reused operation ID: %d %s", result.Code, result.Body.String())
	}
	if result := f.request(t, "POST", path+"/end", f.editor, map[string]any{}); result.Code != http.StatusOK {
		t.Fatalf("end: %d %s", result.Code, result.Body.String())
	}
	var receipt team.AssistantWriteReceipt
	assistantHTTPData(t, f.request(t, "POST", path+"/receipt", f.editor, map[string]any{"operationId": "stable-op"}), &receipt)
	if !receipt.Replayed || string(receipt.Result) != string(first.Result) {
		t.Fatalf("closed receipt: %+v", receipt)
	}
	if result := f.request(t, "POST", path+"/tools", f.editor, body); result.Code != http.StatusForbidden {
		t.Fatalf("closed turn wrote: %d %s", result.Code, result.Body.String())
	}
	if err := f.service.UpdateMember(f.teamID, f.editorID, f.owner, team.RoleViewer, teamBool(false)); err != nil {
		t.Fatal(err)
	}
	if result := f.request(t, "POST", path+"/receipt", f.editor, map[string]any{"operationId": "stable-op"}); result.Code != http.StatusUnauthorized {
		t.Fatalf("revoked member read receipt: %d %s", result.Code, result.Body.String())
	}
}
