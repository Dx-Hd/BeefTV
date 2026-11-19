function failure(reason, message) {
  return Object.assign(new Error(`${reason}: ${message}`), { reason });
}

export const TEAM_AUDIO_MARKER = 'BEEFTV_TEAM_AUDIO_V1:';

export function adaptTeamAssistantAudio(payload, modelId) {
  const adaptText = text => {
    if (!text.includes(TEAM_AUDIO_MARKER)) return [{ type: 'text', text }];
    if (!/^gemini-/i.test(modelId)) throw failure('team_audio_unsupported', '当前模型不能读取音频');
    const pattern = /BEEFTV_TEAM_AUDIO_V1:([A-Za-z0-9+/]+={0,2})/g;
    const result = [];
    let offset = 0;
    for (const match of text.matchAll(pattern)) {
      if (match.index > offset) result.push({ type: 'text', text: text.slice(offset, match.index) });
      const bytes = Buffer.from(match[1], 'base64');
      if (!bytes.length || bytes.length > 3 * 1024 * 1024 || bytes.toString('base64') !== match[1]) throw failure('team_audio_invalid', '音频内容无效');
      result.push({ type: 'input_audio', input_audio: { data: match[1], format: 'wav' } });
      offset = match.index + match[0].length;
    }
    if (!result.some(item => item.type === 'input_audio') || text.slice(offset).includes(TEAM_AUDIO_MARKER)) throw failure('team_audio_invalid', '音频内容无效');
    if (offset < text.length) result.push({ type: 'text', text: text.slice(offset) });
    if (result.some(item => item.type === 'text' && item.text.includes(TEAM_AUDIO_MARKER))) throw failure('team_audio_invalid', '音频内容无效');
    return result;
  };
  return { ...payload, messages: (payload.messages || []).map(message => {
    if (message.role !== 'user') return message;
    if (typeof message.content === 'string' && message.content.includes(TEAM_AUDIO_MARKER)) return { ...message, content: adaptText(message.content) };
    if (!Array.isArray(message.content)) return message;
    return { ...message, content: message.content.flatMap(part => part?.type === 'text' && typeof part.text === 'string' && part.text.includes(TEAM_AUDIO_MARKER) ? adaptText(part.text) : [part]) };
  }) };
}

export function adaptTeamAssistantAudioWire(wire, modelId) {
  if (!wire.includes(TEAM_AUDIO_MARKER)) return wire;
  const payload = JSON.parse(wire);
  if (JSON.stringify(payload) !== wire) throw failure('team_audio_payload_changed', '音频请求无法安全转换');
  return JSON.stringify(adaptTeamAssistantAudio(payload, modelId));
}

export function createTeamAssistantModelTransport({ baseUrl, getBinding, fetchImpl }) {
  const url = new URL(baseUrl);
  if (!['http:', 'https:'].includes(url.protocol) || !url.hostname || url.username || url.password || url.search || url.hash || typeof getBinding !== 'function' || typeof fetchImpl !== 'function') {
    throw failure('team_model_transport_invalid', '团队助手连接不可用');
  }
  const base = url.href.replace(/\/+$/, '');

  return async (input, options = {}) => {
    const binding = await getBinding();
    if (!binding || !/^[0-9a-f]{48}$/.test(binding.turnId || '') || typeof binding.token !== 'string' || !/^[A-Za-z0-9_-]{43}$/.test(binding.token) ||
        !/^durable:[a-f0-9]{64}$/.test(binding.callId || '') ||
        !/^durable:[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}$/.test(binding.sessionId || '') ||
        typeof binding.modelKey !== 'string' || !binding.modelKey || !Number.isSafeInteger(binding.canvasRevision) || binding.canvasRevision < 1 ||
        !Number.isSafeInteger(binding.maxOutputTokens) || binding.maxOutputTokens < 1 || !binding.confirmation || typeof binding.confirmation !== 'object') {
      throw failure('team_model_binding_missing', '团队助手模型调用未绑定确认记录');
    }
    const confirmation = binding.confirmation;
    if (confirmation.callId !== binding.callId || confirmation.modelKey !== binding.modelKey || confirmation.canvasRevision !== binding.canvasRevision ||
        confirmation.maxOutputTokens !== binding.maxOutputTokens || !Number.isSafeInteger(confirmation.points) || confirmation.points < 0 ||
        !Number.isSafeInteger(confirmation.configRevision) || !Number.isSafeInteger(confirmation.rateRevision)) {
      throw failure('team_model_binding_invalid', '模型确认内容与当前调用不一致');
    }
    const method = String(options.method || (input instanceof Request ? input.method : 'GET')).toUpperCase();
    const wire = options.body;
    if (method !== 'POST' || typeof wire !== 'string' || Buffer.byteLength(wire, 'utf8') > 8 << 20) {
      throw failure('team_model_request_invalid', '助手模型请求格式无效');
    }
    let parsed;
    try { parsed = JSON.parse(wire); } catch { throw failure('team_model_request_invalid', '助手模型请求格式无效'); }
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed) || parsed.user !== binding.callId) throw failure('team_model_request_invalid', '助手模型请求格式无效');
    const request = JSON.stringify({ callId: binding.callId, sessionId: binding.sessionId, modelKey: binding.modelKey,
      canvasRevision: binding.canvasRevision, maxOutputTokens: binding.maxOutputTokens });
    const body = `{"request":${request.slice(0, -1)},"wire":${wire}},"confirmation":${JSON.stringify(confirmation)}}`;
    const endpoint = `${base}/assistant/turns/${encodeURIComponent(binding.turnId)}/model`;
    const callerSignals = [options.signal, input instanceof Request ? input.signal : undefined].filter(Boolean);
    const callerSignal = callerSignals.length ? AbortSignal.any(callerSignals) : undefined;

    async function send(path, timeout) {
      const signals = [callerSignal, timeout ? AbortSignal.timeout(timeout) : undefined].filter(Boolean);
      try {
        return await fetchImpl(`${endpoint}/${path}`, {
          method: 'POST', headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${binding.token}` },
          body, ...(signals.length ? { signal: AbortSignal.any(signals) } : {}), redirect: 'error',
        });
      } catch {
        if (callerSignal?.aborted) throw Object.assign(new Error('aborted'), { name: 'AbortError' });
        throw failure('team_model_transport_failed', '团队助手模型连接失败，请核对原调用状态');
      }
    }

    async function rejectResponse(response) {
      let envelope;
      try { envelope = await response.json(); } catch { throw failure('team_model_response_invalid', '团队助手模型响应无效'); }
      const reason = typeof envelope?.reason === 'string' && /^[a-z0-9_]+$/.test(envelope.reason) && !envelope.reason.includes(binding.token) ? envelope.reason : `http_${response.status}`;
      const message = typeof envelope?.msg === 'string' ? envelope.msg.replaceAll(binding.token, '[redacted]') : '团队助手模型调用失败';
      throw failure(reason, message);
    }

    const reservation = await send('reserve', 30000);
    if (!reservation.ok) await rejectResponse(reservation);
    let receipt;
    try { receipt = await reservation.json(); } catch { throw failure('team_model_response_invalid', '团队助手预留响应无效'); }
    if (receipt?.code !== 0 || receipt.data?.callId !== binding.callId || receipt.data?.points !== confirmation.points) {
      throw failure('team_model_response_invalid', '团队助手预留响应无效');
    }
    if (!['ready', 'received'].includes(receipt.data.state)) {
      throw failure('team_model_pending', '模型请求已发送或不可重试，请核对原调用状态');
    }
    const response = await send('dispatch');
    if (!response.ok) await rejectResponse(response);
    if (!/^text\/event-stream(?:\s*;|\s*$)/i.test(response.headers.get('content-type') || '')) {
      throw failure('team_model_response_invalid', '团队助手模型响应无效');
    }
    return response;
  };
}
