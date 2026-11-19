import fs from 'node:fs';
import path from 'node:path';
import crypto from 'node:crypto';
import { AsyncLocalStorage } from 'node:async_hooks';
import { ModelRuntime } from '@earendil-works/pi-coding-agent';
import { createModels } from '@earendil-works/pi-ai/models';
import { createDurableSessionStore, durableLifecycleState, durableStreamEvents, publicDurableTurn } from './durable-session-owner.mjs';
import { createDurableTurnProjection } from './durable-turn-projection.mjs';
import { createDurableTurnBudget } from './durable-turn-budget.mjs';
import { budgetError, spendModelRequest } from './request-budget.mjs';
import { createOperationBridge } from './operation-bridge.mjs';
import { canvasKey } from './session-owner.mjs';
import { createTeamAssistantTransport, teamAssistantBuildTools } from './team-assistant-transport.mjs';
import { adaptTeamAssistantAudioWire, createTeamAssistantModelTransport, TEAM_AUDIO_MARKER } from './team-assistant-model-transport.mjs';
import { createTeamAssistantModelIdentity } from './team-assistant-model-identity.mjs';
import { createTeamAssistantConfirmations } from './team-assistant-confirmation.mjs';
import { teamAssistantStorage } from './team-assistant-scope.mjs';

const MODEL_ORIGIN = 'http://team-assistant.invalid';
const fail = (reason) => Object.assign(new Error(reason), { reason });
export function isTeamAssistantModelURL(input) {
  try { return new URL(typeof input === 'string' ? input : input.url).origin === MODEL_ORIGIN; } catch { return false; }
}
const scopeKey = auth => JSON.stringify([auth.teamId, auth.memberId, auth.canvasId]);
const validAuth = auth => auth && typeof auth.teamId === 'string' && typeof auth.memberId === 'string' &&
  typeof auth.canvasId === 'string' && /^[A-Za-z0-9_-]{43}$/.test(auth.token || '');

export function createTeamAssistantRuntime({ dataDir, baseUrl, fetchImpl, maxRequests = 40, maxToolSteps = 40 }) {
  const base = new URL(baseUrl);
  if (!['127.0.0.1', 'localhost', '[::1]'].includes(base.hostname) || !['http:', 'https:'].includes(base.protocol) ||
      base.username || base.password || base.search || base.hash || typeof fetchImpl !== 'function') throw fail('team_runtime_invalid');
  const apiBase = base.href.replace(/\/+$/, '');
  const scopes = new Map(), opening = new Map();
  const modelContext = new AsyncLocalStorage();
  const budgetContext = new AsyncLocalStorage();

  async function request(token, apiPath, options = {}) {
    let response;
    try {
      response = await fetchImpl(`${apiBase}${apiPath}`, { method: options.method || 'GET',
        headers: { Authorization: `Bearer ${token}`, ...(options.body === undefined ? {} : { 'Content-Type': 'application/json' }) },
        ...(options.body === undefined ? {} : { body: JSON.stringify(options.body) }),
        signal: options.signal ? AbortSignal.any([options.signal, AbortSignal.timeout(30000)]) : AbortSignal.timeout(30000), redirect: 'error' });
      const envelope = await response.json();
      if (!response.ok || envelope?.code !== 0 || envelope.data === undefined) throw fail('team_authorization_failed');
      return envelope.data;
    } catch (error) {
      if (options.signal?.aborted) throw Object.assign(new Error('aborted'), { name: 'AbortError' });
      if (error?.reason) throw error;
      throw fail('team_service_unavailable');
    }
  }

  async function verify(auth) {
    if (!validAuth(auth)) throw fail('team_scope_invalid');
    const member = await request(auth.token, '/me');
    if (member.id !== auth.memberId || member.teamId !== auth.teamId || !member.active || !['admin', 'editor', 'viewer'].includes(member.role)) throw fail('team_scope_invalid');
    const revision = await request(auth.token, `/canvases/${encodeURIComponent(auth.canvasId)}/revision`);
    if (!Number.isSafeInteger(revision.revision) || revision.revision < 1) throw fail('team_scope_invalid');
    return { member, revision: revision.revision };
  }

  async function createScope(auth, member) {
    const storage = teamAssistantStorage(dataDir, auth);
    fs.mkdirSync(storage.agentDir, { recursive: true, mode: 0o700 });
    const scope = { auth: { ...auth }, member, storage, calls: new Map(), models: new Map(), listeners: new Map(), selected: '' };
    const catalog = await request(auth.token, '/text-models');
    if (!Array.isArray(catalog.models)) throw fail('team_model_catalog_invalid');
    const runtime = await ModelRuntime.create({ authPath: path.join(storage.agentDir, 'auth.json'), modelsPath: null, refreshOnCreate: false });
    for (const item of catalog.models) {
      const parts = typeof item?.modelKey === 'string' ? item.modelKey.split('::') : [];
      if (parts.length !== 2 || parts.some(part => !part || part !== part.trim()) || item.capability !== 'text' || item.protocol !== 'chat-completion' ||
          !Number.isSafeInteger(item.maxOutputTokens) || item.maxOutputTokens < 1 || item.maxOutputTokens > 1000000 || scope.models.has(item.modelKey)) continue;
      const provider = `team-${crypto.createHash('sha256').update(item.modelKey).digest('hex').slice(0, 24)}`;
      runtime.registerProvider(provider, { api: 'openai-completions', apiKey: 'team-relay-only', baseUrl: `${MODEL_ORIGIN}/v1`,
        models: [{ id: parts[1], name: item.displayName || parts[1], reasoning: false, input: ['text', 'image'], contextWindow: 128000,
          maxTokens: item.maxOutputTokens, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } }] });
      scope.models.set(item.modelKey, { provider, modelId: parts[1] });
    }
    if (!scope.models.size) {
      runtime.registerProvider('team-unavailable', { api: 'openai-completions', apiKey: 'team-relay-only', baseUrl: `${MODEL_ORIGIN}/v1`,
        models: [{ id: 'unavailable', name: 'unavailable', reasoning: false, input: ['text'], contextWindow: 10000, maxTokens: 1,
          cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } }] });
    }
    scope.selected = scope.models.keys().next().value || '';
    scope.confirmations = createTeamAssistantConfirmations({ baseUrl: apiBase, fetchImpl, onQuote: quote => {
      const call = scope.calls.get(quote.callId);
      if (!call || call.turnId !== quote.turnId || call.sessionId !== quote.sessionId) throw fail('team_scope_invalid');
      for (const listener of scope.listeners.get(call.turnId) || []) listener({ type: 'team_model_quote', quote });
    } });
    const teamTransport = createTeamAssistantTransport({ baseUrl: apiBase, fetchImpl, getBinding: turnId => ({
      canvasId: auth.canvasId, token: scope.auth.token, ...(turnId ? { turnId } : {}),
    }) });
    const bridge = createOperationBridge({ transport: teamTransport, turnBudgetContext: budgetContext });
    await bridge.loadDescriptors();
    const modelsFor = entry => {
      const models = createModels();
      for (const ref of scope.models.size ? scope.models.values() : [{ provider: 'team-unavailable', modelId: 'unavailable' }]) {
        const provider = runtime.getProvider(ref.provider);
        const wrapped = fn => (...args) => {
          if (!entry.budget) entry.budget = createDurableTurnBudget(entry, { maxRequests, maxToolSteps });
          Object.assign(entry.budget, { sessionId: entry.sessionId, generation: entry.generation, turnId: entry.turn.turnId,
            canvasId: entry.canvasId, requestId: entry.input?.requestId });
          return modelContext.run({ scope, entry }, () => budgetContext.run(entry.budget, () => fn.apply(provider, args)));
        };
        models.setProvider({ ...provider, stream: wrapped(provider.stream), streamSimple: wrapped(provider.streamSimple) });
      }
      return models;
    };
    const authority = async (turnId, sessionId, allowClosed = false) => {
      const result = await request(scope.auth.token, `/assistant/turns/${encodeURIComponent(turnId)}`);
      const turn = result.turn;
      if (!turn || turn.turnId !== turnId || turn.canvasId !== auth.canvasId || !['read', 'edit'].includes(turn.permission) ||
          (!allowClosed && turn.state !== 'open')) throw fail('team_scope_invalid');
      if (sessionId && turn.state === 'open') {
        if (!scope.store.hasSession(auth.canvasId, sessionId)) throw fail('team_session_scope_denied');
        await request(scope.auth.token, `/assistant/turns/${encodeURIComponent(turnId)}/session`, { method: 'POST', body: { sessionId } });
      }
      return { turnId, canvasId: auth.canvasId, open: turn.state === 'open', permissionMode: turn.permission === 'read' ? 'read-only' : 'canvas' };
    };
    scope.store = createDurableSessionStore({ sessionRoot: storage.sessionRoot, workspaceRoot: storage.workspaceRoot, getModels: modelsFor,
      getModelRef: () => scope.models.get(scope.selected) || { provider: 'team-unavailable', modelId: 'unavailable' },
      buildTools: teamAssistantBuildTools(bridge), thinkingLevel: 'off',
      authorizeTurn: ({ turnId, sessionId }) => authority(turnId, sessionId, true),
      completeTurn: ({ turnId }) => request(scope.auth.token, `/assistant/turns/${encodeURIComponent(turnId)}/end`, { method: 'POST', body: {} }),
      readCanvas: async (entry, signal, turnId) => {
        const data = await bridge.opsRequest('POST', '/ops/canvas.get', { params: { canvasId: auth.canvasId } }, signal, turnId);
        const canvas = data?.result?.canvas;
        if (data?.result?.canvasId !== auth.canvasId || !canvas || !Number.isSafeInteger(canvas.revision) || !Array.isArray(canvas.nodes) || !Array.isArray(canvas.connections)) throw fail('team_canvas_unavailable');
        return canvas;
      },
      runWithBudget: (entry, fn) => {
        if (!entry.budget) entry.budget = createDurableTurnBudget(entry, { maxRequests, maxToolSteps });
        Object.assign(entry.budget, { sessionId: entry.sessionId, generation: entry.generation, turnId: entry.turn.turnId,
          canvasId: entry.canvasId, requestId: entry.input?.requestId });
        return budgetContext.run(entry.budget, fn);
      },
      extensions: entry => [createTeamAssistantModelIdentity({ getBinding: () => ({ turnId: entry.turn.turnId, sessionId: entry.sessionId }),
        register: call => { scope.calls.set(call.callId, { ...call, entry }); } })],
      settings: { retry: { maxRetries: 0 }, stream: { maxRetries: 0 }, compaction: { enabled: false } },
    });
    scope.authority = authority;
    return scope;
  }

  async function open(auth) {
    const { member, revision } = await verify(auth);
    const key = scopeKey(auth);
    let scope = scopes.get(key);
    if (!scope) {
      let pending = opening.get(key);
      if (!pending) { pending = createScope(auth, member); opening.set(key, pending); }
      try { scope = await pending; scopes.set(key, scope); } finally { if (opening.get(key) === pending) opening.delete(key); }
    }
    if (scope.auth.token !== auth.token && (scope.admitting || [...scope.store.sessions.values()].some(entry => entry.busy))) throw fail('team_session_busy');
    scope.auth = { ...auth };
    scope.member = member;
    return { scope, revision };
  }

  function currentId(scope) {
    try { return JSON.parse(fs.readFileSync(path.join(scope.storage.sessionRoot, canvasKey(scope.auth.canvasId), 'current.json'), 'utf8')).sessionId || ''; }
    catch (error) { if (error.code === 'ENOENT') return ''; throw fail('session_pointer_failed'); }
  }

  function follow(scope, entry, submission) {
    if (entry.running) return entry.running;
    entry.listeners = new Set();
    entry.lifecycle = null;
    entry.turnProjection = createDurableTurnProjection();
    entry.livePlan = entry.turn.plan ?? null;
    entry.running = scope.store.wait(entry, submission, { onEvent: event => {
      const events = durableStreamEvents(event, entry.lifecycle);
      entry.lifecycle = durableLifecycleState(entry.lifecycle, event);
      if (event.type === 'plan') entry.livePlan = event.plan;
      for (const value of [...entry.turnProjection.accept(event), ...events]) for (const listener of entry.listeners) listener(value);
    } }).finally(() => { entry.running = null; entry.lifecycle = null; });
    entry.running.catch(() => {});
    return entry.running;
  }

  async function handleModel(input, options = {}) {
    const context = modelContext.getStore();
    const raw = typeof input === 'string' ? input : input.url;
    if (!context || new URL(raw).origin !== MODEL_ORIGIN || typeof options.body !== 'string') throw fail('team_model_binding_missing');
    const { scope, entry } = context;
    let wire;
    try { wire = JSON.parse(options.body); } catch { throw fail('team_model_request_invalid'); }
    const call = scope.calls.get(wire?.user);
    const modelKey = entry.input?.modelKey;
    const modelRef = scope.models.get(modelKey);
    if (!call || call.entry !== entry || call.turnId !== entry.turn.turnId || call.sessionId !== entry.sessionId || !modelRef ||
        entry.input?.modelRef?.provider !== modelRef.provider || entry.input?.modelRef?.modelId !== modelRef.modelId) throw fail('team_model_binding_missing');
    const budget = spendModelRequest(entry.budget);
    if (!budget.allowed) { entry.budget.failure = budget; throw budgetError(budget); }
    const { revision } = await verify(scope.auth);
    options = { ...options, body: adaptTeamAssistantAudioWire(options.body, modelRef.modelId) };
    const binding = { turnId: call.turnId, sessionId: call.sessionId, callId: wire.user, token: scope.auth.token,
      modelKey, canvasRevision: revision, maxOutputTokens: wire.max_tokens ?? wire.max_completion_tokens };
    const confirmation = await scope.confirmations.ask(binding, options.body, options.signal);
    for (const listener of scope.listeners.get(call.turnId) || []) listener({ type: 'team_model_quote', quote: null });
    return createTeamAssistantModelTransport({ baseUrl: apiBase, fetchImpl, getBinding: () => ({ ...binding, confirmation }) })(input, options);
  }

  async function status(auth) {
    const { scope } = await open(auth);
    return { available: scope.models.size > 0, ...(scope.models.size ? {} : { reason: 'model_not_configured' }) };
  }

  async function sessions(auth) {
    const { scope } = await open(auth);
    return { currentSessionId: currentId(scope) || null, sessions: await scope.store.listCanvasSessions(auth.canvasId) };
  }

  async function createSession(auth) {
    const { scope } = await open(auth);
    if (scope.admitting) throw fail('session_busy');
    return { sessionId: (await scope.store.createSession(auth.canvasId)).sessionId };
  }

  async function activateSession(auth, sessionId) {
    const { scope } = await open(auth);
    if (scope.admitting) throw fail('session_busy');
    if (!scope.store.hasSession(auth.canvasId, sessionId)) throw fail('session_not_found');
    const entry = await scope.store.activateSession(auth.canvasId, sessionId);
    const submission = await scope.store.recover(entry);
    if (submission) follow(scope, entry, submission);
    return { sessionId: entry.sessionId };
  }

  async function history(auth, sessionId = '') {
    const { scope } = await open(auth);
    const target = sessionId || currentId(scope);
    if (!target) return { sessionId: '', turns: [] };
    if (!scope.store.hasSession(auth.canvasId, target)) throw fail('session_not_found');
    let entry = scope.store.sessions.get(auth.canvasId);
    if (target === currentId(scope) && (!entry || entry.sessionId !== target)) {
      entry = await scope.store.ensureCurrentSession(auth.canvasId, target);
      const submission = await scope.store.recover(entry);
      if (submission) follow(scope, entry, submission);
    }
    const live = entry?.sessionId === target ? entry : null;
    const value = await scope.store.history(auth.canvasId, target);
    for (const turn of value.turns) {
      if ((!turn.error && !turn.cancelled) || !/^[0-9a-f]{48}$/.test(turn.turnId || '')) continue;
      const result = await request(scope.auth.token, `/assistant/turns/${encodeURIComponent(turn.turnId)}/model/calls`);
      if (!Array.isArray(result.calls)) throw fail('team_receipt_unavailable');
      turn.teamModelCalls = result.calls.filter(call => ['ready', 'sending', 'unknown'].includes(call.state) && call.chargeStatus === 'reserved');
    }
    if (value.active && live) {
      value.active.teamModelQuote = [...scope.calls.values()]
        .filter(item => item.turnId === value.active.turnId && item.sessionId === target)
        .map(call => scope.confirmations.current({ ...call, token: scope.auth.token }))
        .find(Boolean) || null;
      if (live.lifecycle) value.active.lifecycle = live.lifecycle;
      if (live.turnProjection?.initialized) { value.active.streamed = live.turnProjection.text; value.active.reasoning = live.turnProjection.reasoning; }
    }
    return value;
  }

  async function chat(auth, body, emit) {
    const { scope, revision } = await open(auth);
    if (scope.member.role === 'viewer' || !scope.models.has(body.modelKey) || !/^[0-9a-f]{48}$/.test(body.turnId || '') ||
        typeof body.message !== 'string' || (!body.message.trim() && !body.attachments?.length) || body.message.length > 16000 || !/^[A-Za-z0-9_-]{1,128}$/.test(body.requestId || '') ||
        !Array.isArray(body.selectedNodeIds) || body.selectedNodeIds.some(id => typeof id !== 'string') ||
        !Array.isArray(body.attachments || []) || !Array.isArray(body.images || []) || (body.attachments || []).length !== (body.images || []).length ||
        (body.images || []).some((image, index) => !image || !((body.attachments[index]?.kind === 'image' && ['image/png', 'image/jpeg'].includes(image.mimeType)) || (body.attachments[index]?.kind === 'audio' && image.mimeType === 'audio/wav')) || typeof image.data !== 'string' || !/^[A-Za-z0-9+/]+={0,2}$/.test(image.data))) throw fail('team_request_invalid');
    if (scope.admitting || [...scope.store.sessions.values()].some(entry => entry.busy)) throw fail('session_busy');
    scope.admitting = true;
    try {
    if (!scope.store.hasSession(auth.canvasId, body.sessionId)) throw fail('session_not_found');
    const authority = await scope.authority(body.turnId, body.sessionId);
    const entry = await scope.store.ensureCurrentSession(auth.canvasId, body.sessionId);
    scope.selected = body.modelKey;
    const attachments = body.attachments || [];
    const content = attachments.length ? [
      { type: 'text', text: body.message.trim() || '请分析所提供的素材，并说明适合如何使用。' },
      ...attachments.flatMap((item, index) => [
        { type: 'text', text: `用户提供的素材：${JSON.stringify(item)}。请根据实际收到的内容判断。` },
        ...(item.kind === 'audio' ? [{ type: 'text', text: TEAM_AUDIO_MARKER + body.images[index].data }] : [{ type: 'image', mimeType: body.images[index].mimeType, data: body.images[index].data }]),
      ]),
    ] : body.message.trim();
    const submission = await scope.store.submit(entry, { turnId: body.turnId, requestId: body.requestId, userText: body.message.trim(), content,
      attachments, references: body.references || [], selectedNodeIds: body.selectedNodeIds, modelKey: body.modelKey, revisionBefore: revision, permissionMode: authority.permissionMode });
    emit({ type: 'session', sessionId: entry.sessionId });
    if (!submission) {
      const value = await scope.store.history(auth.canvasId, entry.sessionId);
      const turn = value.turns.find(item => item.requestId === body.requestId);
      if (!turn) throw fail('team_receipt_unavailable');
      emit({ ...turn, type: 'turn_end', sessionId: entry.sessionId });
      return;
    }
    const result = follow(scope, entry, submission);
    const listener = value => emit(value);
    entry.listeners.add(listener);
    const turnListeners = scope.listeners.get(body.turnId) || new Set();
    turnListeners.add(listener); scope.listeners.set(body.turnId, turnListeners);
    const call = [...scope.calls.values()].find(item => item.turnId === body.turnId && item.sessionId === entry.sessionId);
    const quote = call && scope.confirmations.current({ ...call, token: scope.auth.token });
    if (quote) listener({ type: 'team_model_quote', quote });
    try {
      const turn = await result;
      emit({ ...publicDurableTurn(turn), type: 'turn_end', sessionId: entry.sessionId });
    } finally {
      entry.listeners.delete(listener); turnListeners.delete(listener);
      if (!turnListeners.size) scope.listeners.delete(body.turnId);
    }
    } finally {
      scope.admitting = false;
      for (const [id, call] of scope.calls) if (call.turnId === body.turnId) scope.calls.delete(id);
    }
  }

  async function cancel(auth, { sessionId, requestId }) {
    const { scope } = await open(auth);
    if (!scope.store.hasSession(auth.canvasId, sessionId) || !/^[A-Za-z0-9_-]{1,128}$/.test(requestId || '')) throw fail('team_request_invalid');
    const result = await scope.store.cancelRequest(auth.canvasId, sessionId, requestId);
    if (result.state === 'running') {
      const turnId = await scope.store.fenceStop(result.entry, requestId);
      if (turnId) {
        try {
          await request(scope.auth.token, `/assistant/turns/${encodeURIComponent(turnId)}/end`, { method: 'POST', body: {} });
        } finally {
          await scope.store.stop(result.entry, requestId);
        }
      }
    }
    return { state: result.state === 'running' ? 'stopped' : result.state };
  }

  async function decide(auth, quote, accepted) {
    const { scope } = await open(auth);
    const call = scope.calls.get(quote?.callId);
    if (!call || call.turnId !== quote.turnId || call.sessionId !== quote.sessionId) throw fail('team_confirmation_changed');
    return scope.confirmations.decide({ ...call, token: auth.token }, quote, accepted);
  }

  async function dispose() { await Promise.all([...scopes.values()].map(scope => scope.store.disposeAll())); scopes.clear(); }
  return { status, sessions, createSession, activateSession, history, chat, cancel, decide, handleModel,
    isModelURL: isTeamAssistantModelURL, inModelContext: () => Boolean(modelContext.getStore()),
    busy: () => [...scopes.values()].some(scope => scope.admitting || [...scope.store.sessions.values()].some(entry => entry.busy || entry.recovering || entry.running || entry.waiters > 0)), dispose };
}
