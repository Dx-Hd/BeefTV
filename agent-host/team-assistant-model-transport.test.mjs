import { expect, test } from 'bun:test';
import { adaptTeamAssistantAudio, adaptTeamAssistantAudioWire, createTeamAssistantModelTransport } from './team-assistant-model-transport.mjs';

const turnId = 'a'.repeat(48);
const token = 'b'.repeat(43);
const confirmation = { callId: `durable:${'d'.repeat(64)}`, modelKey: 'fixture::model', canvasRevision: 1,
  maxOutputTokens: 80, configRevision: 1, rateRevision: 1, points: 7, state: 'confirmed_unreserved' };
const binding = { turnId, token, sessionId: 'durable:11111111-2222-3333-4444-555555555555', ...confirmation, confirmation };
const wire = `{"user":"${confirmation.callId}","model":"model","messages":[{"role":"user","content":"test"}],"stream":true,"max_tokens":80,"metadata":{"large":9007199254740993}}`;

function fixture() {
  const state = { requests: [], charges: 0, sends: 0, receipt: null, confirmed: true };
  const fetchImpl = async (url, options) => {
    state.requests.push({ url, options });
    const body = JSON.parse(options.body);
    if (!state.confirmed) return Response.json({ code: 403, reason: 'model_confirmation_required', msg: '请先确认' }, { status: 403 });
    if (url.endsWith('/reserve')) {
      if (!state.receipt) { state.receipt = { wire: options.body, state: 'ready' }; state.charges++; }
      else if (state.receipt.wire !== options.body) return Response.json({ code: 409, reason: 'model_quote_changed', msg: '报价已变化' }, { status: 409 });
      return Response.json({ code: 0, data: { callId: body.request.callId, points: 7, state: state.receipt.state } });
    }
    if (url.endsWith('/dispatch')) {
      if (state.receipt.state === 'ready') { state.receipt.state = 'received'; state.sends++; }
      return new Response('data: [DONE]\n\n', { headers: { 'Content-Type': 'text/event-stream' } });
    }
    throw new Error('unexpected target');
  };
  const transport = createTeamAssistantModelTransport({ baseUrl: 'http://127.0.0.1:1234/api/team', getBinding: () => binding, fetchImpl });
  return { state, transport };
}

test('团队音频转换仅允许受支持模型并保留消息顺序', () => {
  const payload = { messages: [{ role: 'user', content: [{ type: 'text', text: '听一下' }, { type: 'text', text: 'BEEFTV_TEAM_AUDIO_V1:AAEC' }] }] };
  const adapted = adaptTeamAssistantAudio(payload, 'gemini-fixture');
  expect(adapted.messages[0].content).toEqual([{ type: 'text', text: '听一下' }, { type: 'input_audio', input_audio: { data: 'AAEC', format: 'wav' } }]);
  expect(() => adaptTeamAssistantAudio(payload, 'text-fixture')).toThrow('team_audio_unsupported');
  expect(() => adaptTeamAssistantAudio({ messages: [{ role: 'user', content: 'BEEFTV_TEAM_AUDIO_V1:?' }] }, 'gemini-fixture')).toThrow('team_audio_invalid');
  expect(adaptTeamAssistantAudioWire(wire, 'model')).toBe(wire);
  const withUnsafeInteger = '{"messages":[{"role":"user","content":"BEEFTV_TEAM_AUDIO_V1:AAEC"}],"metadata":{"large":9007199254740993}}';
  expect(() => adaptTeamAssistantAudioWire(withUnsafeInteger, 'gemini-fixture')).toThrow('team_audio_payload_changed');
});

test('现有模型 fetch 请求通过团队确认预留并重放原调用', async () => {
  const f = fixture();
  const run = () => f.transport('http://unused-model-origin/v1/chat/completions', { method: 'POST', body: wire });
  expect(await (await run()).text()).toBe('data: [DONE]\n\n');
  expect(await (await run()).text()).toBe('data: [DONE]\n\n');
  expect(f.state.charges).toBe(1);
  expect(f.state.sends).toBe(1);
  expect(f.state.requests).toHaveLength(4);
  expect(f.state.requests.every(item => item.url.startsWith(`http://127.0.0.1:1234/api/team/assistant/turns/${turnId}/model/`) && item.options.redirect === 'error' && item.options.headers.Authorization === `Bearer ${token}`)).toBe(true);
  expect(f.state.requests[0].options.body).toContain('9007199254740993');
  expect(JSON.parse(f.state.requests[0].options.body).request.callId).toBe(confirmation.callId);
});

test('未经确认、变化的请求和不确定发送均不会继续发模型请求', async () => {
  const f = fixture();
  f.state.confirmed = false;
  await expect(f.transport('http://unused', { method: 'POST', body: wire })).rejects.toMatchObject({ reason: 'model_confirmation_required' });
  expect(f.state.sends).toBe(0);
  await expect(f.transport('http://unused', { method: 'POST', body: wire.replace(confirmation.callId, `durable:${'e'.repeat(64)}`) })).rejects.toMatchObject({ reason: 'team_model_request_invalid' });
  f.state.confirmed = true;
  await f.transport('http://unused', { method: 'POST', body: wire });
  await expect(f.transport('http://unused', { method: 'POST', body: wire.replace('test', 'changed') })).rejects.toMatchObject({ reason: 'model_quote_changed' });
  f.state.receipt.state = 'unknown';
  await expect(f.transport('http://unused', { method: 'POST', body: wire })).rejects.toMatchObject({ reason: 'team_model_pending' });
  expect(f.state.charges).toBe(1);
  expect(f.state.sends).toBe(1);
});

test('凭据不进入错误且缺失可信确认时不发请求', async () => {
  let calls = 0;
  const transport = createTeamAssistantModelTransport({ baseUrl: 'http://127.0.0.1:1234/api/team', getBinding: () => binding,
    fetchImpl: async () => { calls++; throw new Error(`network ${token}`); } });
  try {
    await transport('http://unused', { method: 'POST', body: wire });
    throw new Error('expected failure');
  } catch (error) {
    expect(error.message).not.toContain(token);
    expect(error.reason).toBe('team_model_transport_failed');
  }
  const missing = createTeamAssistantModelTransport({ baseUrl: 'http://127.0.0.1:1234/api/team', getBinding: () => ({ ...binding, confirmation: null }),
    fetchImpl: async () => { calls++; throw new Error('unexpected'); } });
  await expect(missing('http://unused', { method: 'POST', body: wire })).rejects.toMatchObject({ reason: 'team_model_binding_missing' });
  expect(calls).toBe(1);
});
