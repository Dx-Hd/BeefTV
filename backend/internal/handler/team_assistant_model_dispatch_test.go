package handler

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/assistant"
	"infinite-canvas/backend/internal/assistantruntime"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
	"gorm.io/gorm"
)

type assistantDispatchHTTPBinder struct{ target string }
type assistantDispatchHTTPDomain struct {
	operations.Domain
	target string
}

func (b assistantDispatchHTTPBinder) BindDomain(*gorm.DB) operations.Domain {
	return assistantDispatchHTTPDomain{target: b.target}
}

func (d assistantDispatchHTTPDomain) TeamTextModel(key string) (generation.Config, int64, error) {
	if key != "fixture::model" {
		return generation.Config{}, 0, team.ErrGenerationMode
	}
	return generation.Config{APIFormat: "openai", InterfaceType: "chat-completion", BaseURL: d.target, APIKey: "synthetic-key", Model: "model", Count: "1"}, 1, nil
}

func (assistantDispatchHTTPDomain) AdmitTeamText(string, string, string, string, generation.Input, int64) (*model.Task, generation.Input, error) {
	return nil, generation.Input{}, errors.New("assistant calls must not use the task worker")
}

func TestTeamAssistantModelDurableHTTP(t *testing.T) {
	node, err := exec.LookPath("node")
	if err != nil {
		t.Skip("node is required for the Durable host integration test")
	}
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	var calls atomic.Int32
	modelServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		call := calls.Add(1)
		body, _ := io.ReadAll(r.Body)
		w.Header().Set("Content-Type", "text/event-stream")
		if call%2 == 1 {
			_, _ = io.WriteString(w, "data: {\"id\":\"fixture\",\"object\":\"chat.completion.chunk\",\"model\":\"model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"tool_calls\":[{\"index\":0,\"id\":\"read-one\",\"type\":\"function\",\"function\":{\"name\":\"canvas_get\",\"arguments\":\"{}\"}}]},\"finish_reason\":null}]}\n\ndata: {\"id\":\"fixture\",\"object\":\"chat.completion.chunk\",\"model\":\"model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n")
			return
		}
		if (call != 2 && call != 4 && call != 6) || !strings.Contains(string(body), `"role":"tool"`) || !strings.Contains(string(body), "团队画布") || strings.Contains(string(body), "synthetic-secret") {
			t.Errorf("second synthetic request lacked a sanitized canvas result: %s", body)
		}
		_, _ = io.WriteString(w, "data: {\"id\":\"fixture\",\"object\":\"chat.completion.chunk\",\"model\":\"model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"synthetic answer\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"fixture\",\"object\":\"chat.completion.chunk\",\"model\":\"model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
	}))
	defer modelServer.Close()
	f := newAssistantHTTPFixture(t)
	generator := team.NewGeneration(f.db, assistantDispatchHTTPBinder{target: modelServer.URL}, nil)
	router := gin.New()
	var pauseRecovery atomic.Bool
	recoveryEntered, releaseRecovery := make(chan struct{}), make(chan struct{})
	var releaseRecoveryOnce sync.Once
	router.Use(func(c *gin.Context) {
		if c.Request.Method == http.MethodGet && strings.HasPrefix(c.Request.URL.Path, "/api/team/assistant/turns/") && pauseRecovery.Swap(false) {
			close(recoveryEntered)
			select {
			case <-releaseRecovery:
			case <-c.Request.Context().Done():
				c.Abort()
				return
			}
		}
		c.Next()
	})
	RegisterTeamAssistantRoutes(router.Group("/api/team"), f.service, f.workspace, generator)
	RegisterTeamAssistantModelDispatchRoutes(router.Group("/api/team"), f.service, f.workspace, generator)
	router.POST("/api/team/__fixture__/pause-recovery", func(c *gin.Context) { pauseRecovery.Store(true); c.Status(http.StatusNoContent) })
	router.GET("/api/team/__fixture__/await-recovery", func(c *gin.Context) {
		select {
		case <-recoveryEntered:
			c.Status(http.StatusNoContent)
		case <-c.Request.Context().Done():
		}
	})
	router.POST("/api/team/__fixture__/release-recovery", func(c *gin.Context) {
		releaseRecoveryOnce.Do(func() { close(releaseRecovery) })
		c.Status(http.StatusNoContent)
	})
	router.GET("/api/team/me", func(c *gin.Context) {
		member, err := f.service.Authenticate(strings.TrimPrefix(c.GetHeader("Authorization"), "Bearer "))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, member)
	})
	router.GET("/api/team/canvases/:id/revision", func(c *gin.Context) {
		revision, err := f.workspace.CanvasRevision(strings.TrimPrefix(c.GetHeader("Authorization"), "Bearer "), c.Param("id"))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"revision": revision})
	})
	router.GET("/api/team/text-models", func(c *gin.Context) {
		if _, err := f.service.Authenticate(strings.TrimPrefix(c.GetHeader("Authorization"), "Bearer ")); err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"models": []gin.H{{"modelKey": "fixture::model", "displayName": "测试模型", "capability": "text", "protocol": "chat-completion", "maxOutputTokens": 80, "pointsPerCall": 7, "configRevision": 1, "rateRevision": 1}}})
	})
	f.router = router
	turn := assistantHTTPBegin(t, f, f.editor, "team-canvas", team.AssistantEdit)
	server := httptest.NewServer(router)
	defer server.Close()
	defer releaseRecoveryOnce.Do(func() { close(releaseRecovery) })
	input, err := json.Marshal(map[string]string{"baseUrl": server.URL + "/api/team", "modelUrl": modelServer.URL, "turnId": turn, "token": f.editor, "directory": t.TempDir()})
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 90*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, node, "--input-type=module", "--eval", `
import assert from 'node:assert/strict';
import path from 'node:path';
import {AsyncLocalStorage} from 'node:async_hooks';
import {ModelRuntime} from '@earendil-works/pi-coding-agent';
import {createModels} from '@earendil-works/pi-ai/models';
import {createDurableSessionStore} from './durable-session-owner.mjs';
import {createOperationBridge} from './operation-bridge.mjs';
import {createTeamAssistantTransport, teamAssistantBuildTools} from './team-assistant-transport.mjs';
import {createTeamAssistantModelTransport} from './team-assistant-model-transport.mjs';
import {createTeamAssistantModelIdentity} from './team-assistant-model-identity.mjs';
import {createTeamAssistantConfirmations} from './team-assistant-confirmation.mjs';
import {teamAssistantStorage} from './team-assistant-scope.mjs';
let raw = ''; for await (const chunk of process.stdin) raw += chunk;
const input = JSON.parse(raw);
const realFetch = globalThis.fetch;
let modelRequests = 0;
let durableSessionId = '';
const registered = new Set(), observed = new Set();
let approvals = 0;
const confirmations = createTeamAssistantConfirmations({baseUrl: input.baseUrl, fetchImpl: realFetch, onQuote: quote => {
  assert.equal(quote.points, 7);
  assert.ok(!JSON.stringify(quote).includes(input.token));
  approvals++;
  queueMicrotask(() => void confirmations.decide({...quote, token: input.token}, quote, true).catch(error => console.error('approval:', error.reason)));
}});
globalThis.fetch = async (target, options) => {
  try {
  modelRequests++;
  const wire = JSON.parse(options.body);
  const callId = wire.user;
  assert.ok(registered.has(callId), 'unregistered Durable model request');
  observed.add(callId);
  const binding = {turnId: input.turnId, token: input.token, callId, sessionId: durableSessionId, modelKey: 'fixture::model', canvasRevision: 1,
    maxOutputTokens: wire.max_tokens ?? wire.max_completion_tokens};
  const confirmation = await confirmations.ask(binding, options.body, options.signal);
  const relay = createTeamAssistantModelTransport({baseUrl: input.baseUrl, getBinding: () => ({...binding, confirmation}), fetchImpl: realFetch});
  return await relay(target, options);
  } catch (error) { console.error('synthetic relay error:', error?.message); throw error; }
};
let store;
try {
  const runtime = await ModelRuntime.create({authPath: path.join(input.directory, 'auth.json'), modelsPath: null, refreshOnCreate: false});
  runtime.registerProvider('fixture', {api: 'openai-completions', apiKey: 'synthetic-host-key', baseUrl: input.modelUrl + '/v1',
    models: [{id: 'model', name: 'model', reasoning: false, input: ['text'], contextWindow: 10000, maxTokens: 80,
      cost: {input: 0, output: 0, cacheRead: 0, cacheWrite: 0}}]});
  const models = createModels(); models.setProvider(runtime.getProvider('fixture'));
  const teamTransport = createTeamAssistantTransport({baseUrl: input.baseUrl,
    getBinding: () => ({turnId: input.turnId, canvasId: 'team-canvas', token: input.token}), fetchImpl: realFetch});
  const operations = createOperationBridge({transport: teamTransport, turnBudgetContext: new AsyncLocalStorage()});
  await operations.loadDescriptors();
  const scoped = teamAssistantStorage(input.directory, {teamId: 'synthetic-team', memberId: 'synthetic-member', canvasId: 'team-canvas'});
  store = createDurableSessionStore({...scoped,
    getModels: () => models, getModelRef: () => ({provider: 'fixture', modelId: 'model'}), buildTools: teamAssistantBuildTools(operations), thinkingLevel: 'off',
    authorizeTurn: async () => ({open: true, canvasId: 'team-canvas', permissionMode: 'canvas'}), completeTurn: async () => {},
    extensions: () => [createTeamAssistantModelIdentity({getBinding: () => ({turnId: input.turnId, sessionId: durableSessionId}),
      register: ({callId}) => registered.add(callId)})],
    settings: {retry: {maxRetries: 0}, stream: {maxRetries: 0}}});
  const entry = await store.ensureSession('team-canvas');
  durableSessionId = entry.sessionId;
  const foreignPaths = teamAssistantStorage(input.directory, {teamId: 'synthetic-team', memberId: 'other-member', canvasId: 'team-canvas'});
  const foreignStore = createDurableSessionStore({...foreignPaths, getModels: () => models,
    getModelRef: () => ({provider: 'fixture', modelId: 'model'}), buildTools: teamAssistantBuildTools(operations),
    authorizeTurn: async () => ({open: true, canvasId: 'team-canvas', permissionMode: 'canvas'})});
  assert.equal(store.hasSession('team-canvas', durableSessionId), true);
  assert.equal(foreignStore.hasSession('team-canvas', durableSessionId), false);
  await foreignStore.disposeAll();
  const bound = await realFetch(input.baseUrl + '/assistant/turns/' + input.turnId + '/session', {
    method: 'POST', headers: {'Content-Type': 'application/json', Authorization: 'Bearer ' + input.token},
    body: JSON.stringify({sessionId: durableSessionId})});
  assert.equal(bound.ok, true);
  const submission = await store.submit(entry, {turnId: input.turnId, requestId: 'synthetic-request', permissionMode: 'canvas',
    content: 'synthetic message', userText: 'synthetic message', revisionBefore: 1});
  const record = await store.wait(entry, submission);
  assert.equal(record.error, null, String(record.error));
  assert.equal(record.reply, 'synthetic answer');
  assert.equal(modelRequests, 2);
  assert.equal(approvals, 2);
  assert.equal(observed.size, 2);
  assert.ok(record.toolCalls.some(call => call.tool === 'canvas.get' && !call.isError), JSON.stringify(record.toolCalls));
} finally {
  await store?.disposeAll();
  globalThis.fetch = realFetch;
}
`)
	cmd.Dir = filepath.Join("..", "..", "..", "agent-host")
	cmd.Stdin = bytes.NewReader(input)
	if output, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("synthetic Durable team model integration failed: %v\n%s", err, output)
	}
	secondTurn := assistantHTTPBegin(t, f, f.editor, "team-canvas", team.AssistantEdit)
	runtimeInput, err := json.Marshal(map[string]string{"baseUrl": server.URL + "/api/team", "turnId": secondTurn, "token": f.editor,
		"teamId": f.teamID, "memberId": f.editorID, "directory": t.TempDir()})
	if err != nil {
		t.Fatal(err)
	}
	runtimeCmd := exec.CommandContext(ctx, node, "test/team-assistant-runtime-http-case.mjs")
	runtimeCmd.Dir = filepath.Join("..", "..", "..", "agent-host")
	runtimeCmd.Stdin = bytes.NewReader(runtimeInput)
	if output, err := runtimeCmd.CombinedOutput(); err != nil {
		t.Fatalf("synthetic team runtime integration failed: %v\n%s", err, output)
	}
	if _, _, err := f.service.GrantPoints(f.teamID, f.owner, "server-fixture-grant", 30, ""); err != nil {
		t.Fatal(err)
	}
	serverTurn := assistantHTTPBegin(t, f, f.editor, "team-canvas", team.AssistantEdit)
	recoveryTurn := assistantHTTPBegin(t, f, f.editor, "team-canvas", team.AssistantEdit)
	serverInput, err := json.Marshal(map[string]string{"baseUrl": server.URL + "/api/team", "turnId": serverTurn, "recoveryTurnId": recoveryTurn, "token": f.editor,
		"teamId": f.teamID, "memberId": f.editorID, "directory": t.TempDir()})
	if err != nil {
		t.Fatal(err)
	}
	serverCmd := exec.CommandContext(ctx, node, "test/team-assistant-server-http-case.mjs")
	serverCmd.Dir = filepath.Join("..", "..", "..", "agent-host")
	serverCmd.Stdin = bytes.NewReader(serverInput)
	if output, err := serverCmd.CombinedOutput(); err != nil {
		t.Fatalf("synthetic team server integration failed: %v\n%s", err, output)
	}
	if calls.Load() != 6 {
		t.Fatalf("synthetic model received %d requests", calls.Load())
	}
	var charges []model.TeamGenerationCharge
	if err := f.db.Where("team_id = ?", f.teamID).Find(&charges).Error; err != nil || len(charges) != 6 {
		t.Fatalf("Durable model charges: %+v %v", charges, err)
	}
	for _, charge := range charges {
		if charge.Status != "settled" || charge.Points != 7 {
			t.Fatalf("Durable model charge: %+v", charge)
		}
	}
}

func TestTeamAssistantRuntimeProxyHTTP(t *testing.T) {
	node, err := exec.LookPath("node")
	if err != nil {
		t.Skip("node is required for the Durable host integration test")
	}
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	var calls atomic.Int32
	modelServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		call := calls.Add(1)
		body, _ := io.ReadAll(r.Body)
		w.Header().Set("Content-Type", "text/event-stream")
		if call%2 == 1 {
			name, arguments := "canvas_get", "{}"
			if call == 3 {
				name = "canvas_nodes_create"
				arguments = `{"canvasId":"team-canvas","expectedRevision":1,"nodes":[{"title":"synthetic-created","type":"text"}]}`
			}
			chunk, _ := json.Marshal(map[string]any{"id": "fixture", "object": "chat.completion.chunk", "model": "model", "choices": []any{map[string]any{
				"index": 0, "delta": map[string]any{"role": "assistant", "tool_calls": []any{map[string]any{"index": 0, "id": "read-one", "type": "function", "function": map[string]string{"name": name, "arguments": arguments}}}}, "finish_reason": nil,
			}}})
			_, _ = io.WriteString(w, "data: "+string(chunk)+"\n\ndata: {\"id\":\"fixture\",\"object\":\"chat.completion.chunk\",\"model\":\"model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n")
			return
		}
		if !strings.Contains(string(body), `"role":"tool"`) || !strings.Contains(string(body), "team-canvas") {
			t.Error("synthetic request did not include the team canvas tool result")
		}
		if call != 2 && call != 4 {
			t.Errorf("unexpected synthetic model call: %d", call)
		}
		_, _ = io.WriteString(w, "data: {\"id\":\"fixture\",\"object\":\"chat.completion.chunk\",\"model\":\"model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"synthetic answer\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"fixture\",\"object\":\"chat.completion.chunk\",\"model\":\"model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
	}))
	defer modelServer.Close()
	f := newAssistantHTTPFixture(t)
	generator := team.NewGeneration(f.db, assistantDispatchHTTPBinder{target: modelServer.URL}, nil)
	dataDir := t.TempDir()
	host := assistantruntime.New(assistantruntime.Options{DataDir: dataDir, HostToken: func() string { return "synthetic-host-token" },
		Environ: func() []string { return []string{"SystemRoot=C:\\Windows", "PATH=" + filepath.Dir(node)} }, ReadyTimeout: 20 * time.Second})
	entry, err := filepath.Abs(filepath.Join("..", "..", "..", "agent-host", "server.mjs"))
	if err != nil {
		t.Fatal(err)
	}
	if err := host.WriteConfig(assistantruntime.HostConfig{HostCommand: node, HostArgs: []string{entry}}); err != nil {
		t.Fatal(err)
	}
	router := gin.New()
	RegisterTeamAssistantRoutes(router.Group("/api/team"), f.service, f.workspace, generator)
	RegisterTeamAssistantModelDispatchRoutes(router.Group("/api/team"), f.service, f.workspace, generator)
	RegisterTeamAssistantRuntimeRoutes(router.Group("/api/team"), f.service, f.workspace, generator, host)
	router.GET("/api/team/me", func(c *gin.Context) {
		member, err := f.service.Authenticate(strings.TrimPrefix(c.GetHeader("Authorization"), "Bearer "))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, member)
	})
	router.GET("/api/team/canvases/:id/revision", func(c *gin.Context) {
		revision, err := f.workspace.CanvasRevision(strings.TrimPrefix(c.GetHeader("Authorization"), "Bearer "), c.Param("id"))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"revision": revision})
	})
	router.GET("/api/team/text-models", func(c *gin.Context) {
		if _, err := f.service.Authenticate(strings.TrimPrefix(c.GetHeader("Authorization"), "Bearer ")); err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"models": []gin.H{{"modelKey": "fixture::model", "displayName": "测试模型", "capability": "text", "protocol": "chat-completion", "maxOutputTokens": 80, "pointsPerCall": 7, "configRevision": 1, "rateRevision": 1}}})
	})
	bun, err := exec.LookPath("bun")
	if err != nil {
		t.Skip("bun is required for the isolated browser test")
	}
	webDir, err := filepath.Abs(filepath.Join("..", "..", "..", "web"))
	if err != nil {
		t.Fatal(err)
	}
	build := exec.Command(bun, "--no-env-file", "--no-install", "test/fixtures/compile-assistant-team-browser.mjs")
	build.Dir = webDir
	bundleBytes, err := build.Output()
	if err != nil {
		t.Fatalf("build synthetic assistant browser: %v", err)
	}
	var bundle struct {
		JS  string `json:"js"`
		CSS string `json:"css"`
	}
	if err := json.Unmarshal(bundleBytes, &bundle); err != nil {
		t.Fatal(err)
	}
	router.GET("/fixture/assistant.js", func(c *gin.Context) { c.Data(http.StatusOK, "text/javascript", []byte(bundle.JS)) })
	router.GET("/fixture/assistant.css", func(c *gin.Context) { c.Data(http.StatusOK, "text/css", []byte(bundle.CSS)) })
	router.GET("/fixture/team-assistant", func(c *gin.Context) {
		sessionToken := f.editor
		if c.Query("viewer") == "1" {
			sessionToken = f.viewer
		}
		member, err := f.service.Authenticate(sessionToken)
		if err != nil {
			t.Fatal(err)
		}
		fixture, err := json.Marshal(gin.H{"session": sessionToken, "member": member})
		if err != nil {
			t.Fatal(err)
		}
		c.Data(http.StatusOK, "text/html", []byte(`<html><link rel="stylesheet" href="/fixture/assistant.css"><div id="root"></div><script>window.teamAssistantFixture=`+string(fixture)+`</script><script type="module" src="/fixture/assistant.js"></script></html>`))
	})
	server := httptest.NewServer(router)
	defer func() {
		_ = host.StopContext(context.Background())
		server.Close()
	}()
	var personalFallback atomic.Int32
	personalServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if strings.HasPrefix(r.URL.Path, "/api/team/") || strings.HasPrefix(r.URL.Path, "/v1/") {
			personalFallback.Add(1)
		}
		http.NotFound(w, r)
	}))
	defer personalServer.Close()
	provider := assistant.Provider{Model: "synthetic-personal", BaseURL: personalServer.URL + "/v1", APIKey: "synthetic-personal-key", Protocol: "chat-completion"}
	if err := host.Launch(provider, personalServer.URL+"/api", ""); err != nil {
		t.Fatal(err)
	}
	personalRequest, err := host.NewChildRequest(context.Background(), http.MethodPost, "/sessions", strings.NewReader(`{"canvasId":"team-canvas"}`))
	if err != nil {
		t.Fatal(err)
	}
	personalRequest.Header.Set("Content-Type", "application/json")
	personalResponse, err := (&http.Client{Timeout: 10 * time.Second}).Do(personalRequest)
	if err != nil {
		t.Fatal(err)
	}
	var personalSession struct {
		SessionID string `json:"sessionId"`
	}
	if err := json.NewDecoder(personalResponse.Body).Decode(&personalSession); err != nil || personalResponse.StatusCode != http.StatusOK || personalSession.SessionID == "" {
		personalResponse.Body.Close()
		t.Fatalf("personal session unavailable: %+v %v", personalSession, err)
	}
	personalResponse.Body.Close()
	input, err := json.Marshal(map[string]string{"baseUrl": server.URL + "/api/team", "token": f.editor, "viewer": f.viewer, "other": f.otherEditor, "personalSession": personalSession.SessionID})
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 90*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, node, "test/team-assistant-proxy-http-case.mjs")
	cmd.Dir = filepath.Join("..", "..", "..", "agent-host")
	cmd.Stdin = bytes.NewReader(input)
	if output, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("synthetic proxy integration failed: %v\n%s", err, output)
	}
	browserInput, err := json.Marshal(map[string]string{"origin": server.URL})
	if err != nil {
		t.Fatal(err)
	}
	browser := exec.CommandContext(ctx, node, "test/fixtures/assistant-team-real-browser-driver.mjs")
	browser.Dir = webDir
	browser.Stdin = bytes.NewReader(browserInput)
	if output, err := browser.CombinedOutput(); err != nil {
		t.Fatalf("synthetic assistant browser failed: %v\n%s", err, output)
	}
	personalHistoryRequest, err := host.NewChildRequest(context.Background(), http.MethodGet, "/history?canvasId=team-canvas&sessionId="+personalSession.SessionID, nil)
	if err != nil {
		t.Fatal(err)
	}
	personalHistoryResponse, err := (&http.Client{Timeout: 10 * time.Second}).Do(personalHistoryRequest)
	if err != nil {
		t.Fatal(err)
	}
	var personalHistory struct {
		SessionID string            `json:"sessionId"`
		Turns     []json.RawMessage `json:"turns"`
	}
	if err := json.NewDecoder(personalHistoryResponse.Body).Decode(&personalHistory); err != nil || personalHistoryResponse.StatusCode != http.StatusOK || personalHistory.SessionID != personalSession.SessionID || len(personalHistory.Turns) != 0 {
		personalHistoryResponse.Body.Close()
		t.Fatalf("personal history crossed team scope: %+v %v", personalHistory, err)
	}
	personalHistoryResponse.Body.Close()
	if calls.Load() != 4 {
		t.Fatalf("synthetic model received %d requests", calls.Load())
	}
	if personalFallback.Load() != 0 {
		t.Fatalf("team traffic reached the personal backend: %d", personalFallback.Load())
	}
	document, err := f.workspace.Canvas(f.editor, "team-canvas")
	if err != nil || strings.Count(string(document), "synthetic-created") != 1 {
		t.Fatalf("team canvas write was not applied exactly once: %s %v", document, err)
	}
	var charges []model.TeamGenerationCharge
	if err := f.db.Where("team_id = ?", f.teamID).Find(&charges).Error; err != nil || len(charges) != 4 {
		t.Fatalf("proxy charges: %+v %v", charges, err)
	}
	for _, charge := range charges {
		if charge.Status != "settled" || charge.Points != 7 {
			t.Fatalf("proxy charge: %+v", charge)
		}
	}
}

func TestTeamAssistantModelDispatchHTTP(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	var calls atomic.Int32
	modelServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		if r.Header.Get("Authorization") != "Bearer synthetic-key" {
			t.Error("incorrect synthetic model authorization")
		}
		w.Header().Set("Content-Type", "text/event-stream")
		_, _ = io.WriteString(w, "data: {\"choices\":[{\"delta\":{\"content\":\"answer\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
	}))
	defer modelServer.Close()
	f := newAssistantHTTPFixture(t)
	generator := team.NewGeneration(f.db, assistantDispatchHTTPBinder{target: modelServer.URL}, nil)
	router := gin.New()
	RegisterTeamAssistantRoutes(router.Group("/api/team"), f.service, f.workspace, generator)
	RegisterTeamAssistantModelDispatchRoutes(router.Group("/api/team"), f.service, f.workspace, generator)
	f.router = router
	turn := assistantHTTPBegin(t, f, f.editor, "team-canvas", team.AssistantEdit)
	const sessionID = "durable:11111111-2222-3333-4444-555555555555"
	var binding struct {
		Bound bool `json:"bound"`
	}
	assistantHTTPData(t, f.request(t, "POST", "/api/team/assistant/turns/"+turn+"/session", f.editor, map[string]string{"sessionId": sessionID}), &binding)
	if !binding.Bound {
		t.Fatal("session binding failed")
	}
	path := "/api/team/assistant/turns/" + turn + "/model"
	request := team.AssistantModelRequest{CallID: "durable-call", SessionID: sessionID, ModelKey: "fixture::model", CanvasRevision: 1, MaxOutputTokens: 80,
		Wire: json.RawMessage(`{"model":"model","messages":[{"role":"user","content":"synthetic message"}],"stream":true,"max_tokens":80}`)}
	var quote team.AssistantModelQuote
	assistantHTTPData(t, f.request(t, "POST", path+"/quote", f.editor, request), &quote)
	body := map[string]any{"request": request, "confirmation": quote}
	if result := f.request(t, "POST", path+"/dispatch", f.editor, body); result.Code != http.StatusForbidden || calls.Load() != 0 {
		t.Fatalf("unconfirmed HTTP dispatch: %d %s", result.Code, result.Body.String())
	}
	if result := f.request(t, "POST", path+"/reserve", f.otherEditor, body); result.Code != http.StatusForbidden {
		t.Fatalf("other member reserved: %d %s", result.Code, result.Body.String())
	}
	assistantHTTPData(t, f.request(t, "POST", path+"/confirm-quote", f.editor, body), &quote)
	body["confirmation"] = quote
	var reserved team.AssistantModelReservation
	assistantHTTPData(t, f.request(t, "POST", path+"/reserve", f.editor, body), &reserved)
	if reserved.Points != 7 || reserved.Replayed || reserved.State != model.TeamTextReady {
		t.Fatalf("reserve: %+v", reserved)
	}
	response := f.request(t, "POST", path+"/dispatch", f.editor, body)
	if response.Code != http.StatusOK || !strings.HasPrefix(response.Header().Get("Content-Type"), "text/event-stream") || !strings.Contains(response.Body.String(), "[DONE]") || calls.Load() != 1 {
		t.Fatalf("dispatch: %d %s calls=%d", response.Code, response.Body.String(), calls.Load())
	}
	replay := f.request(t, "POST", path+"/dispatch", f.editor, body)
	if replay.Code != http.StatusOK || replay.Header().Get("X-Assistant-Replayed") != "true" || replay.Body.String() != response.Body.String() || calls.Load() != 1 {
		t.Fatalf("replay: %d %s calls=%d", replay.Code, replay.Body.String(), calls.Load())
	}
	if result := f.request(t, "POST", path+"/dispatch", f.viewer, body); result.Code != http.StatusForbidden || calls.Load() != 1 {
		t.Fatalf("viewer dispatch: %d %s", result.Code, result.Body.String())
	}
	if strings.Contains(response.Body.String(), "synthetic-key") || strings.Contains(replay.Body.String(), f.editor) {
		t.Fatal("response leaked synthetic credentials")
	}
}
