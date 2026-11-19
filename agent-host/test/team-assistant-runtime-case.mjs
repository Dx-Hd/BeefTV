import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createTeamAssistantRuntime } from '../team-assistant-runtime.mjs';

const root = fs.mkdtempSync(path.join(os.tmpdir(), 'team-assistant-runtime-'));
const dir = path.join(root, 'long-workspace-'.repeat(8));
fs.mkdirSync(dir);
if (process.platform === 'win32') assert.ok(path.join(dir, 'team-assistant-v1', 'a'.repeat(64), 'sessions', 'a'.repeat(24), 'durable', `${'a'.repeat(36)}.sqlite-wal`).length > 260);
const tokens = { editor: 'a'.repeat(43), viewer: 'b'.repeat(43), other: 'c'.repeat(43) };
const auth = { teamId: 'team', memberId: 'editor', canvasId: 'canvas', token: tokens.editor };
const turnId = 'd'.repeat(48), paths = [], proposals = new Map();
let modelCalls = 0, charges = 0;
const tools = [
  { id: 'canvas.get', scope: 'canvas', summary: '读取画布', readOnly: true, replay: 'safe', assistantModes: ['canvas', 'read-only'], params: { type: 'object', properties: { canvasId: { type: 'string' } }, required: ['canvasId'] } },
  { id: 'canvas.nodes.create', scope: 'canvas', summary: '创建节点', readOnly: false, replay: 'safe', assistantModes: ['canvas'], params: { type: 'object', properties: { canvasId: { type: 'string' }, expectedRevision: { type: 'integer' }, nodes: { type: 'array' } }, required: ['canvasId', 'expectedRevision', 'nodes'] } },
];
const ok = data => Response.json({ code: 0, data });
async function fakeFetch(target, options = {}) {
  const url = new URL(target), pathname = url.pathname;
  paths.push(pathname);
  assert.ok(pathname.startsWith('/api/team/'));
  const token = new Headers(options.headers).get('Authorization')?.replace('Bearer ', '');
  const role = token === tokens.viewer ? 'viewer' : 'editor';
  const memberId = token === tokens.editor ? 'editor' : token === tokens.viewer ? 'viewer' : 'other';
  if (!Object.values(tokens).includes(token)) return Response.json({ code: 401 }, { status: 401 });
  const body = options.body ? JSON.parse(options.body) : {};
  if (pathname === '/api/team/me') return ok({ id: memberId, teamId: 'team', role, active: true });
  if (pathname === '/api/team/canvases/canvas/revision') return ok({ revision: 1 });
  if (pathname === '/api/team/text-models') return ok({ models: [{ modelKey: 'fixture::model', displayName: 'fixture', capability: 'text', protocol: 'chat-completion', maxOutputTokens: 80 }] });
  if (pathname === '/api/team/assistant/capabilities') return ok({ canvasId: 'canvas', permission: role === 'viewer' ? 'read' : 'edit', tools: tools.filter(tool => role !== 'viewer' || tool.readOnly) });
  if (pathname === `/api/team/assistant/turns/${turnId}` && options.method === 'GET') return ok({ turn: { turnId, canvasId: 'canvas', permission: 'edit', state: 'open' }, tools });
  if (pathname === `/api/team/assistant/turns/${turnId}/session` || pathname === `/api/team/assistant/turns/${turnId}/end`) return ok({ bound: true });
  if (pathname === `/api/team/assistant/turns/${turnId}/tools`) {
    if (body.operation !== 'canvas.get') throw new Error('unexpected tool');
    return ok({ result: { canvasId: 'canvas', canvas: { id: 'canvas', title: '测试画布', revision: 1, nodes: [], connections: [] } }, replayed: false });
  }
  if (pathname.endsWith('/model/quote')) {
    const quote = { callId: body.callId, modelKey: body.modelKey, canvasRevision: body.canvasRevision, configRevision: 1, rateRevision: 1, points: 7, maxOutputTokens: body.maxOutputTokens, state: 'quoted' };
    proposals.set(body.callId, { quote, state: 'quoted' }); return ok(quote);
  }
  if (pathname.endsWith('/model/confirm-quote')) {
    const proposal = proposals.get(body.request.callId);
    assert.equal(proposal.state, 'quoted'); proposal.state = 'confirmed';
    return ok({ ...proposal.quote, state: 'confirmed_unreserved' });
  }
  if (pathname.endsWith('/model/reserve')) {
    const proposal = proposals.get(body.request.callId);
    assert.equal(proposal.state, 'confirmed'); proposal.state = 'reserved'; charges++;
    return ok({ callId: body.request.callId, points: 7, state: 'ready' });
  }
  if (pathname.endsWith('/model/dispatch')) {
    const proposal = proposals.get(body.request.callId);
    assert.equal(proposal.state, 'reserved'); proposal.state = 'received';
    modelCalls++;
    const content = modelCalls === 1
      ? ['{"id":"fixture","object":"chat.completion.chunk","model":"model","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"index":0,"id":"read-one","type":"function","function":{"name":"canvas_get","arguments":"{}"}}]},"finish_reason":null}]}', '{"id":"fixture","object":"chat.completion.chunk","model":"model","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}']
      : ['{"id":"fixture","object":"chat.completion.chunk","model":"model","choices":[{"index":0,"delta":{"role":"assistant","content":"synthetic answer"},"finish_reason":null}]}', '{"id":"fixture","object":"chat.completion.chunk","model":"model","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}'];
    return new Response(content.map(value => `data: ${value}\n\n`).join('') + 'data: [DONE]\n\n', { headers: { 'Content-Type': 'text/event-stream' } });
  }
  throw new Error(`unexpected test path ${pathname}`);
}
const originalFetch = globalThis.fetch;
const host = createTeamAssistantRuntime({ dataDir: dir, baseUrl: 'http://127.0.0.1:1234/api/team', fetchImpl: fakeFetch });
globalThis.fetch = (input, options) => host.isModelURL(input) ? host.handleModel(input, options) : Promise.reject(new Error('unexpected outbound'));
try {
  assert.equal((await host.status(auth)).available, true);
  const { sessionId } = await host.createSession(auth);
  const events = [];
  await host.chat(auth, { turnId, sessionId, requestId: 'request', modelKey: 'fixture::model', message: '请读取画布', selectedNodeIds: [] }, event => {
    events.push(event);
    if (event.type === 'team_model_quote' && event.quote) void host.decide(auth, event.quote, true);
  });
  const end = events.findLast(item => item.type === 'turn_end');
  assert.equal(end?.reply, 'synthetic answer');
  assert.ok(end.toolCalls.some(item => item.tool === 'canvas.get' && !item.isError));
  assert.equal(modelCalls, 2);
  assert.equal(charges, 2);
  assert.equal(events.filter(item => item.type === 'team_model_quote' && item.quote).length, 2);
  assert.ok((await host.history(auth, sessionId)).turns.some(item => item.turnId === turnId));
  const other = { ...auth, memberId: 'other', token: tokens.other };
  await assert.rejects(() => host.history(other, sessionId));
  const viewer = { ...auth, memberId: 'viewer', token: tokens.viewer };
  await assert.rejects(() => host.chat(viewer, { turnId, sessionId, requestId: 'viewer', modelKey: 'fixture::model', message: '查看', selectedNodeIds: [] }, () => {}));
  assert.equal(charges, 2);
  assert.ok(paths.every(value => value.startsWith('/api/team/')));
  console.log('team runtime passed');
} finally {
  await host.dispose();
  globalThis.fetch = originalFetch;
  fs.rmSync(root, { recursive: true, force: true });
}
