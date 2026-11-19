import assert from 'node:assert/strict';
import { createTeamAssistantRuntime } from '../team-assistant-runtime.mjs';

let raw = '';
for await (const chunk of process.stdin) raw += chunk;
const input = JSON.parse(raw);
const originalFetch = globalThis.fetch;
const auth = { teamId: input.teamId, memberId: input.memberId, canvasId: 'team-canvas', token: input.token };
const host = createTeamAssistantRuntime({ dataDir: input.directory, baseUrl: input.baseUrl, fetchImpl: originalFetch });
globalThis.fetch = (target, options) => host.isModelURL(target) ? host.handleModel(target, options) : Promise.reject(new Error('unexpected outbound'));
try {
  assert.equal((await host.status(auth)).available, true);
  const { sessionId } = await host.createSession(auth);
  const events = [];
  await host.chat(auth, { turnId: input.turnId, sessionId, requestId: 'runtime-test', modelKey: 'fixture::model', message: 'synthetic message', selectedNodeIds: [] }, event => {
    events.push(event);
    if (event.type === 'team_model_quote' && event.quote) {
      assert.equal(event.quote.points, 7);
      void host.decide(auth, event.quote, true);
    }
  });
  const end = events.findLast(event => event.type === 'turn_end');
  assert.equal(end?.reply, 'synthetic answer');
  assert.ok(end.toolCalls.some(call => call.tool === 'canvas.get' && !call.isError));
  assert.equal(events.filter(event => event.type === 'team_model_quote' && event.quote).length, 2);
  assert.ok((await host.history(auth, sessionId)).turns.some(turn => turn.turnId === input.turnId));
} finally {
  await host.dispose();
  globalThis.fetch = originalFetch;
}
