import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import path from 'node:path';

let raw = '';
for await (const chunk of process.stdin) raw += chunk;
const input = JSON.parse(raw);
const auth = { teamId: input.teamId, memberId: input.memberId, canvasId: 'team-canvas', token: input.token };
const token = 'synthetic-host-token';
let child, origin, stderr = '';
async function startHost() {
  child = spawn(process.execPath, ['server.mjs'], { cwd: path.resolve('.'), stdio: ['pipe', 'pipe', 'pipe'], env: {
    SystemRoot: process.env.SystemRoot || 'C:\\Windows', PATH: path.dirname(process.execPath),
    BEEFTV_AGENT_DATA_DIR: input.directory, BEEFTV_AGENT_PORT: '0', BEEFTV_AGENT_HOST_TOKEN: token,
    BEEFTV_OPS_URL: input.baseUrl.replace(/\/team$/, ''), BEEFTV_AGENT_TEAM_ONLY: '1', BEEFTV_AGENT_LIFETIME_STDIN: '1',
  } });
  child.stderr.on('data', chunk => { stderr += chunk; });
  origin = await new Promise((resolve, reject) => {
    let output = '';
    const timer = setTimeout(() => reject(new Error('synthetic host startup timed out')), 20000);
    child.stdout.on('data', chunk => {
      output += chunk;
      const match = output.match(/agent-host 已启动 (http:\/\/127\.0\.0\.1:\d+)/);
      if (match) { clearTimeout(timer); resolve(match[1]); }
    });
    child.once('exit', code => { clearTimeout(timer); reject(new Error(`synthetic host exited: ${code}`)); });
    child.once('error', reject);
  });
}
try {
  await startHost();
  const headers = { 'Content-Type': 'application/json', 'X-Beeftv-Agent-Token': token };
  const control = async body => {
    const response = await fetch(`${origin}/team-assistant/control`, { method: 'POST', headers, body: JSON.stringify({ auth, teamBaseUrl: input.baseUrl, teamBridgeToken: 'a'.repeat(32), ...body }) });
    assert.equal(response.status, 200, await response.clone().text());
    return response.json();
  };
  assert.equal((await fetch(`${origin}/team-assistant/control`, { method: 'POST' })).status, 403);
  assert.equal((await fetch(`${origin}/sessions`, { headers })).status, 404);
  assert.equal((await control({ action: 'status' })).available, true);
  const changedBackend = await fetch(`${origin}/team-assistant/control`, { method: 'POST', headers, body: JSON.stringify({ auth, teamBaseUrl: 'http://127.0.0.1:1/api/team', teamBridgeToken: 'a'.repeat(32), action: 'status' }) });
  assert.equal(changedBackend.status, 503);
  const { sessionId } = await control({ action: 'create' });
  const response = await fetch(`${origin}/team-assistant/chat`, { method: 'POST', headers, body: JSON.stringify({ auth, teamBaseUrl: input.baseUrl, teamBridgeToken: 'a'.repeat(32), input: {
    turnId: input.turnId, sessionId, requestId: 'server-test', modelKey: 'fixture::model', message: 'synthetic message', selectedNodeIds: [],
  } }) });
  assert.equal(response.status, 200);
  const reader = response.body.getReader(), decoder = new TextDecoder();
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
        const busy = await fetch(`${origin}/host/prepare-idle-restart`, { method: 'POST', headers });
        assert.equal(busy.status, 409);
        const stopping = await fetch(`${origin}/host/prepare-team-idle-stop`, { method: 'POST', headers });
        assert.equal(stopping.status, 409);
        assert.equal((await control({ action: 'confirm', quote: event.quote, accepted: true })).accepted, true);
      }
      if (event.type === 'turn_end') end = event;
    }
  }
  assert.equal(end?.reply, 'synthetic answer');
  assert.ok(end.toolCalls.some(call => call.tool === 'canvas.get' && !call.isError));
  assert.equal(approvals, 2);
  const history = await control({ action: 'history', sessionId });
  assert.ok(history.turns.some(turn => turn.turnId === input.turnId));

  const interrupted = await fetch(`${origin}/team-assistant/chat`, { method: 'POST', headers, body: JSON.stringify({ auth, teamBaseUrl: input.baseUrl, teamBridgeToken: 'a'.repeat(32), input: {
    turnId: input.recoveryTurnId, sessionId, requestId: 'recovery-test', modelKey: 'fixture::model', message: 'recover this synthetic turn', selectedNodeIds: [],
  } }) });
  assert.equal(interrupted.status, 200);
  const interruptedReader = interrupted.body.getReader();
  let interruptedBuffer = '', pendingQuote = false;
  while (!pendingQuote) {
    const { value, done } = await interruptedReader.read();
    assert.equal(done, false);
    interruptedBuffer += decoder.decode(value, { stream: true });
    const lines = interruptedBuffer.split('\n'); interruptedBuffer = lines.pop();
    pendingQuote = lines.filter(Boolean).some(line => {
      const event = JSON.parse(line);
      return event.type === 'team_model_quote' && event.quote;
    });
  }
  assert.equal((await fetch(`${origin}/host/prepare-team-idle-stop`, { method: 'POST', headers })).status, 409);
  const terminated = once(child, 'exit');
  child.kill();
  await terminated;
  await interruptedReader.cancel().catch(() => {});
  await startHost();
  assert.equal((await control({ action: 'status' })).available, true);
  assert.equal((await fetch(`${input.baseUrl}/__fixture__/pause-recovery`, { method: 'POST' })).status, 204);
  const recovering = control({ action: 'history', sessionId });
  assert.equal((await fetch(`${input.baseUrl}/__fixture__/await-recovery`)).status, 204);
  assert.equal((await fetch(`${origin}/host/prepare-team-idle-stop`, { method: 'POST', headers })).status, 409);
  assert.equal((await fetch(`${input.baseUrl}/__fixture__/release-recovery`, { method: 'POST' })).status, 204);
  await recovering;
  const deadline = Date.now() + 10000;
  let stop;
  do {
    stop = await fetch(`${origin}/host/prepare-team-idle-stop`, { method: 'POST', headers });
    if (stop.status === 409) await new Promise(resolve => setTimeout(resolve, 50));
  } while (stop.status === 409 && Date.now() < deadline);
  assert.equal(stop.status, 200);
  assert.equal((await fetch(`${origin}/team-assistant/control`, { method: 'POST', headers, body: JSON.stringify({ auth, action: 'status' }) })).status, 503);
} finally {
  child.stdin.end();
  const exited = child.exitCode !== null || child.signalCode !== null ? Promise.resolve() : once(child, 'exit');
  let timer;
  try { await Promise.race([exited, new Promise((_, reject) => { timer = setTimeout(() => reject(new Error(`synthetic host shutdown timed out: ${stderr}`)), 10000); })]); }
  finally { clearTimeout(timer); }
}
