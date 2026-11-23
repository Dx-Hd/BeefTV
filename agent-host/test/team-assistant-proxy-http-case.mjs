import assert from 'node:assert/strict';

let raw = '';
for await (const chunk of process.stdin) raw += chunk;
const input = JSON.parse(raw);
const headers = token => ({ 'Content-Type': 'application/json', Authorization: `Bearer ${token}` });
const json = async (path, { token = input.token, method = 'GET', body } = {}) => {
  const response = await fetch(input.baseUrl + path, { method, headers: headers(token), ...(body ? { body: JSON.stringify(body) } : {}) });
  const payload = await response.json();
  assert.equal(response.status, 200, JSON.stringify(payload));
  assert.equal(payload.code, 0);
  return payload.data;
};
assert.equal((await json('/assistant/status?canvasId=team-canvas')).available, true);
const teamSessions = await json('/assistant/sessions?canvasId=team-canvas');
assert.ok(!teamSessions.sessions.some(item => item.sessionId === input.personalSession));
const { sessionId } = await json('/assistant/sessions', { method: 'POST', body: { canvasId: 'team-canvas' } });
assert.notEqual(sessionId, input.personalSession);
const { turnId } = await json('/assistant/turns', { method: 'POST', body: { canvasId: 'team-canvas', permission: 'edit' } });
const chat = await fetch(input.baseUrl + '/assistant/chat', { method: 'POST', headers: headers(input.token), body: JSON.stringify({
  canvasId: 'team-canvas', sessionId, turnId, requestId: 'proxy-test', modelKey: 'fixture::model', message: 'synthetic message', selectedNodeIds: [], permissionMode: 'canvas',
}) });
if (chat.status !== 200) throw new Error(`chat failed: ${chat.status} ${await chat.text()}`);
const reader = chat.body.getReader(), decoder = new TextDecoder();
let buffer = '', approvals = 0, end;
for (;;) {
  const { value, done } = await reader.read();
  if (done) break;
  buffer += decoder.decode(value, { stream: true });
  const lines = buffer.split('\n'); buffer = lines.pop();
  for (const line of lines) {
    if (!line) continue;
    const event = JSON.parse(line);
    if (event.type === 'team_model_quote' && event.quote) {
      approvals++;
      assert.equal(event.quote.points, 7);
      assert.equal((await json('/assistant/chat/confirm', { method: 'POST', body: { canvasId: 'team-canvas', ...event.quote, accepted: true } })).accepted, true);
    }
    if (event.type === 'turn_end') end = event;
  }
}
assert.equal(end?.reply, 'synthetic answer');
assert.ok(end.toolCalls.some(call => call.tool === 'canvas.get' && !call.isError));
assert.equal(approvals, 2);
const history = await json(`/assistant/history?canvasId=team-canvas&sessionId=${encodeURIComponent(sessionId)}`);
assert.ok(history.turns.some(turn => turn.turnId === turnId));
const other = await fetch(input.baseUrl + `/assistant/history?canvasId=team-canvas&sessionId=${encodeURIComponent(sessionId)}`, { headers: headers(input.other) });
assert.notEqual(other.status, 200);
const viewerTurn = await json('/assistant/turns', { token: input.viewer, method: 'POST', body: { canvasId: 'team-canvas', permission: 'read' } });
const viewerChat = await fetch(input.baseUrl + '/assistant/chat', { method: 'POST', headers: headers(input.viewer), body: JSON.stringify({
  canvasId: 'team-canvas', sessionId, turnId: viewerTurn.turnId, requestId: 'viewer-test', modelKey: 'fixture::model', message: 'synthetic message', selectedNodeIds: [], permissionMode: 'read-only',
}) });
assert.equal(viewerChat.status, 403);
