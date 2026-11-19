import { expect, test } from 'bun:test';
import { AsyncLocalStorage } from 'node:async_hooks';
import { newTurnAccumulator, resetTurnAccumulator } from './canvas-turn.mjs';
import { createOperationBridge } from './operation-bridge.mjs';
import { createTeamAssistantTransport, teamAssistantBuildTools } from './team-assistant-transport.mjs';

const turnId = 'a'.repeat(48);
const token = 'b'.repeat(43);
const canvasId = 'team-canvas';
const descriptors = [
  { id: 'canvas.get', scope: 'canvas', summary: '读取画布', readOnly: true, replay: 'safe', assistantModes: ['canvas', 'read-only'], params: { type: 'object', properties: { canvasId: { type: 'string' } }, required: ['canvasId'] } },
  { id: 'canvas.nodes.create', scope: 'canvas', summary: '创建节点', readOnly: false, replay: 'safe', assistantModes: ['canvas'], params: { type: 'object', properties: { canvasId: { type: 'string' }, expectedRevision: { type: 'integer' }, nodes: { type: 'array' } }, required: ['canvasId', 'expectedRevision', 'nodes'] } },
];

function fixture() {
  const state = { revision: 1, requests: [], bindingRequests: [], receipts: new Map(), writes: 0, revoked: false, turnCanvas: canvasId, permission: 'edit' };
  const fetchImpl = async (target, options) => {
    state.requests.push({ target, options });
    if (state.revoked) return Response.json({ code: 401, reason: 'credentials', msg: '账号已停用' }, { status: 401 });
    if (options.method === 'GET') {
      const tools = descriptors.filter(item => state.permission === 'edit' || item.readOnly);
      return Response.json({ code: 0, data: target.includes('/capabilities?') ? { canvasId: state.turnCanvas, permission: state.permission, tools } : { turn: { turnId, canvasId: state.turnCanvas, permission: state.permission, state: 'open' }, tools } });
    }
    const body = JSON.parse(options.body);
    if (body.params.canvasId !== canvasId) return Response.json({ code: 403, reason: 'team_canvas_scope_denied', msg: '只能访问当前画布' }, { status: 403 });
    if (body.operation === 'canvas.get') return Response.json({ code: 0, data: { result: { canvasId, canvas: { id: canvasId, revision: state.revision, nodes: [], connections: [] } }, replayed: false } });
    if (state.permission === 'read') return Response.json({ code: 403, reason: 'forbidden', msg: '没有写入权限' }, { status: 403 });
    const previous = state.receipts.get(body.operationId);
    if (previous) {
      if (previous.params !== JSON.stringify(body.params)) return Response.json({ code: 409, reason: 'operation_id_reused_with_different_payload', msg: '冲突' }, { status: 409 });
      return Response.json({ code: 0, data: { operationId: body.operationId, result: previous.result, replayed: true } });
    }
    if (body.params.expectedRevision !== state.revision) return Response.json({ code: 409, reason: 'stale_revision', msg: '画布已变化' }, { status: 409 });
    state.writes++;
    const result = { canvasId, revision: ++state.revision, created: [{ id: 'created-node', title: '新节点', type: 'text' }] };
    state.receipts.set(body.operationId, { params: JSON.stringify(body.params), result });
    return Response.json({ code: 0, data: { operationId: body.operationId, result, replayed: false } });
  };
  let binding = { turnId, canvasId, token };
  const transport = createTeamAssistantTransport({ baseUrl: 'http://127.0.0.1:1234/api/team', getBinding: id => { state.bindingRequests.push(id); return binding; }, fetchImpl });
  return { state, transport, setBinding: value => { binding = value; } };
}

test('现有操作桥通过团队回合读取、写入和幂等重放', async () => {
  const f = fixture();
  const turn = resetTurnAccumulator(newTurnAccumulator(), 1, turnId);
  const log = [];
  const bridge = createOperationBridge({ opsUrl: 'http://unused', hostToken: 'unused', turnBudgetContext: new AsyncLocalStorage(), transport: f.transport });
  expect(await bridge.loadDescriptors()).toBe(2);
  const tools = bridge.buildTools(canvasId, log, { aborted: false, permissionMode: 'canvas' }, turn, 'durable-session');
  const read = tools.find(item => item.name === 'canvas_get');
  const create = tools.find(item => item.name === 'canvas_nodes_create');
  expect(read).toBeDefined();
  expect(create).toBeDefined();
  const view = await read.execute('read', {});
  expect(JSON.stringify(view)).toContain(canvasId);
  const input = { expectedRevision: 1, nodes: [{ title: '新节点', type: 'text' }], operationId: 'model-forged' };
  const first = await create.execute('tool-1', input);
  const replay = await create.execute('tool-1', input);
  expect(f.state.writes).toBe(1);
  expect(JSON.parse(first.content[0].text).replayed).toBe(false);
  expect(JSON.parse(replay.content[0].text).replayed).toBe(true);
  const sent = f.state.requests.filter(item => item.options.method === 'POST').map(item => JSON.parse(item.options.body));
  expect(sent[1].operationId).not.toBe('model-forged');
  expect(sent[1].operationId).toBe(sent[2].operationId);
  expect(sent[1].params.canvasId).toBe(canvasId);
  expect(sent[1].params.operationId).toBeUndefined();
  expect(f.state.requests.every(item => item.options.headers.Authorization === `Bearer ${token}` && item.options.redirect === 'error')).toBe(true);
  expect(f.state.bindingRequests).toEqual([undefined, turnId, turnId, turnId]);
  expect(JSON.stringify({ first, replay, log })).not.toContain(token);
});

test('团队桥拒绝越权回合、其他操作和已经撤销的成员', async () => {
  const f = fixture();
  await expect(f.transport('POST', '/ops/canvas.get', { params: { canvasId } }, undefined, 'c'.repeat(48))).rejects.toMatchObject({ reason: 'team_turn_scope_denied' });
  await expect(f.transport('POST', '/ops/canvas.generation.submit', { params: {} }, undefined, turnId)).rejects.toMatchObject({ reason: 'team_operation_denied' });
  await expect(f.transport('POST', '/assistant/runtime/turns', {}, undefined, turnId)).rejects.toMatchObject({ reason: 'team_operation_denied' });
  expect(f.state.requests).toHaveLength(0);
  await expect(f.transport('POST', '/ops/canvas.get', { params: { canvasId: 'personal' } }, undefined, turnId)).rejects.toMatchObject({ reason: 'team_canvas_scope_denied' });
  expect(f.state.requests).toHaveLength(0);
  f.state.revoked = true;
  await expect(f.transport('POST', '/ops/canvas.get', { params: { canvasId } }, undefined, turnId)).rejects.toMatchObject({ reason: 'credentials' });
  f.setBinding({ turnId, canvasId, token: '' });
  await expect(f.transport('GET', '/ops')).rejects.toMatchObject({ reason: 'team_binding_missing' });
});

test('尚无回合时按团队画布发现工具，不能借此执行操作', async () => {
  const f = fixture();
  f.setBinding({ canvasId, token });
  const bridge = createOperationBridge({ turnBudgetContext: new AsyncLocalStorage(), transport: f.transport });
  expect(await bridge.loadDescriptors()).toBe(2);
  expect(f.state.requests[0].target).toBe(`http://127.0.0.1:1234/api/team/assistant/capabilities?canvasId=${canvasId}`);
  await expect(f.transport('POST', '/ops/canvas.get', { params: { canvasId } }, undefined, turnId)).rejects.toMatchObject({ reason: 'team_binding_missing' });
  f.state.permission = 'read';
  expect(await bridge.loadDescriptors()).toBe(1);
  f.state.turnCanvas = 'other-canvas';
  await expect(bridge.loadDescriptors()).rejects.toMatchObject({ reason: 'team_scope_invalid' });
});

test('团队工具在宿主初始化时注册且运行时权限不变', async () => {
  const f = fixture();
  const bridge = createOperationBridge({ turnBudgetContext: new AsyncLocalStorage(), transport: f.transport });
  await bridge.loadDescriptors();
  const build = teamAssistantBuildTools(bridge);
  const turn = resetTurnAccumulator(newTurnAccumulator(), 1, turnId);
  const generation = { aborted: false, permissionMode: 'full-access' };
  expect(build(canvasId, [], generation, turn, 'session').map(tool => tool.name)).toEqual(['canvas_get', 'canvas_nodes_create']);
  expect(generation.permissionMode).toBe('full-access');
  generation.permissionMode = 'read-only';
  expect(build(canvasId, [], generation, turn, 'session').map(tool => tool.name)).toEqual(['canvas_get']);
});

test('查看权限只能加载和调用只读工具', async () => {
  const f = fixture();
  f.state.permission = 'read';
  const turn = resetTurnAccumulator(newTurnAccumulator(), 1, turnId);
  const bridge = createOperationBridge({ turnBudgetContext: new AsyncLocalStorage(), transport: f.transport });
  expect(await bridge.loadDescriptors()).toBe(1);
  const tools = bridge.buildTools(canvasId, [], { aborted: false, permissionMode: 'read-only' }, turn, 'viewer-session');
  expect(tools.map(tool => tool.name)).toEqual(['canvas_get']);
  await tools[0].execute('read', {});
  await expect(f.transport('POST', '/ops/canvas.nodes.create', { opId: 'forged', params: { canvasId } }, undefined, turnId)).rejects.toMatchObject({ reason: 'forbidden' });
  expect(f.state.writes).toBe(0);
});

test('团队桥不接受其他画布、只读权限的写入工具或不安全描述', async () => {
  const f = fixture();
  f.state.turnCanvas = 'different-canvas';
  await expect(f.transport('GET', '/ops')).rejects.toMatchObject({ reason: 'team_scope_invalid' });
  for (const [permission, tools] of [
    ['edit', [{ ...descriptors[1], id: 'canvas.generation.submit' }]],
    ['read', descriptors],
    ['edit', [{ ...descriptors[1], assistantModes: ['canvas', 'full-access'] }]],
    ['edit', [{ ...descriptors[1], replay: 'unsafe' }]],
    ['edit', [descriptors[0], descriptors[0]]],
  ]) {
    const bad = createTeamAssistantTransport({ baseUrl: 'http://127.0.0.1:1234/api/team', getBinding: () => ({ turnId, canvasId, token }), fetchImpl: async () => Response.json({ code: 0, data: { turn: { turnId, canvasId, state: 'open', permission }, tools } }) });
    await expect(bad('GET', '/ops')).rejects.toMatchObject({ reason: 'team_scope_invalid' });
  }
});

test('网络和服务端错误不会向模型泄露成员凭据', async () => {
  expect(() => createTeamAssistantTransport({ baseUrl: 'http://127.0.0.1:1234/api/team', getBinding: () => ({ turnId, canvasId, token }) })).toThrow('team_transport_invalid');
  const build = fetchImpl => createTeamAssistantTransport({ baseUrl: 'http://127.0.0.1:1234/api/team', getBinding: () => ({ turnId, canvasId, token }), fetchImpl });
  for (const transport of [
    build(async () => { throw new Error(`network ${token}`); }),
    build(async () => Response.json({ code: 401, reason: token, msg: `unexpected ${token}` }, { status: 401 })),
  ]) {
    try {
      await transport('GET', '/ops');
      throw new Error('expected rejection');
    } catch (error) {
      expect(error.message).not.toContain(token);
      expect(error.reason).not.toContain(token);
    }
  }
});
