const TEAM_READ_OPS = new Set(['canvas.get', 'asset.get']);
const TEAM_WRITE_OPS = new Set(['canvas.node.update', 'canvas.nodes.create', 'canvas.node.delete', 'canvas.edge.create']);

export function teamAssistantBuildTools(bridge) {
  return (canvasId, log, generation, turn, identityPrefix) => bridge.buildTools(canvasId, log, generation, turn, identityPrefix,
    generation.permissionMode === 'full-access' ? 'canvas' : '');
}

function teamError(reason, message) {
  return Object.assign(new Error(`${reason}: ${message}`), { reason });
}

export function createTeamAssistantTransport({ baseUrl, getBinding, fetchImpl }) {
  const url = new URL(baseUrl);
  if (!['http:', 'https:'].includes(url.protocol) || !url.hostname || url.username || url.password || url.search || url.hash || typeof getBinding !== 'function' || typeof fetchImpl !== 'function') {
    throw teamError('team_transport_invalid', '团队助手连接不可用');
  }
  const base = url.href.replace(/\/+$/, '');

  return async (method, apiPath, body, signal, turnId) => {
    const binding = await getBinding(turnId);
    const discovery = method === 'GET' && apiPath === '/ops' && body === undefined && !turnId && !binding?.turnId;
    if (!binding || (!discovery && !/^[0-9a-f]{48}$/.test(binding.turnId || '')) || typeof binding.canvasId !== 'string' || !binding.canvasId || typeof binding.token !== 'string' || !/^[A-Za-z0-9_-]{43}$/.test(binding.token)) {
      throw teamError('team_binding_missing', '团队助手回合不可用');
    }
    if (turnId && turnId !== binding.turnId) throw teamError('team_turn_scope_denied', '操作不属于当前团队回合');
    const turnPath = `${base}/assistant/turns/${encodeURIComponent(binding.turnId || '')}`;
    let target, payload;
    if (method === 'GET' && apiPath === '/ops' && body === undefined) {
      target = discovery ? `${base}/assistant/capabilities?canvasId=${encodeURIComponent(binding.canvasId)}` : turnPath;
    } else if (method === 'POST' && apiPath.startsWith('/ops/') && turnId === binding.turnId) {
      const operation = apiPath.slice('/ops/'.length);
      if (!TEAM_READ_OPS.has(operation) && !TEAM_WRITE_OPS.has(operation)) throw teamError('team_operation_denied', '团队助手不支持此操作');
      if (!body || typeof body !== 'object' || Array.isArray(body) || !body.params || typeof body.params !== 'object' || Array.isArray(body.params) || (body.opId !== undefined && typeof body.opId !== 'string')) {
        throw teamError('invalid_params', '团队工具参数无效');
      }
      if (operation.startsWith('canvas.') && body.params.canvasId !== binding.canvasId) {
        throw teamError('team_canvas_scope_denied', '只能访问当前团队画布');
      }
      target = `${turnPath}/tools`;
      payload = { operation, operationId: body.opId || '', params: body.params };
    } else {
      throw teamError('team_operation_denied', '团队助手不支持此操作');
    }
    const timeout = AbortSignal.timeout(30000);
    let response;
    try {
      response = await fetchImpl(target, {
        method,
        headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${binding.token}` },
        ...(payload ? { body: JSON.stringify(payload) } : {}),
        signal: signal ? AbortSignal.any([signal, timeout]) : timeout,
        redirect: 'error',
      });
    } catch {
      if (signal?.aborted) throw Object.assign(new Error('aborted'), { name: 'AbortError' });
      if (timeout.aborted) throw teamError('team_transport_timeout', '团队助手连接超时');
      throw teamError('team_transport_failed', '团队助手连接失败');
    }
    let envelope;
    try { envelope = await response.json(); } catch { throw teamError('team_response_invalid', '团队助手响应无效'); }
    if (!response.ok || !envelope || envelope.code !== 0) {
      const reason = typeof envelope?.reason === 'string' && /^[a-z0-9_]+$/.test(envelope.reason) && !envelope.reason.includes(binding.token) ? envelope.reason : `http_${response.status}`;
      const message = typeof envelope?.msg === 'string' ? envelope.msg.replaceAll(binding.token, '[redacted]') : '团队助手操作失败';
      throw teamError(reason, message);
    }
    if (method === 'GET') {
      const turn = discovery ? { canvasId: envelope.data?.canvasId, permission: envelope.data?.permission, state: 'open' } : envelope.data?.turn;
      const tools = envelope.data?.tools;
      const invalidTool = item => !item || (!TEAM_READ_OPS.has(item.id) && !TEAM_WRITE_OPS.has(item.id)) ||
        item.scope !== 'canvas' || item.readOnly !== TEAM_READ_OPS.has(item.id) || item.submitsGeneration ||
        item.replay !== 'safe' || typeof item.summary !== 'string' || !item.params || item.params.type !== 'object' ||
        !Array.isArray(item.assistantModes) || !item.assistantModes.includes('canvas') ||
        item.assistantModes.some(mode => mode !== 'canvas' && (mode !== 'read-only' || !item.readOnly)) ||
        (turn.permission === 'read' && !item.readOnly);
      if (!turn || (!discovery && turn.turnId !== binding.turnId) || turn.canvasId !== binding.canvasId || turn.state !== 'open' || !['read', 'edit'].includes(turn.permission) ||
          !Array.isArray(tools) || tools.some(invalidTool) || new Set(tools.map(item => item.id)).size !== tools.length) {
        throw teamError('team_scope_invalid', '团队助手能力范围无效');
      }
      return { ops: tools };
    }
    if (!envelope.data || typeof envelope.data !== 'object' || !Object.hasOwn(envelope.data, 'result')) throw teamError('team_response_invalid', '团队助手响应无效');
    return envelope.data;
  };
}
