import { expect, test } from 'bun:test';
import { createTeamAssistantConfirmations } from './team-assistant-confirmation.mjs';

const binding = { turnId: 'a'.repeat(48), sessionId: 'durable:11111111-2222-3333-4444-555555555555', callId: `durable:${'b'.repeat(64)}`,
  token: 'c'.repeat(43), modelKey: 'fixture::model', canvasRevision: 1, maxOutputTokens: 80 };
const wire = JSON.stringify({ user: binding.callId, model: 'model', messages: [{ role: 'user', content: 'synthetic' }], stream: true, max_tokens: 80 });

function fixture({ failConfirm = false } = {}) {
  const paths = [], emitted = Promise.withResolvers();
  const broker = createTeamAssistantConfirmations({ baseUrl: 'http://127.0.0.1:1234/api/team', onQuote: emitted.resolve,
    fetchImpl: async (url, options) => {
      const action = new URL(url).pathname.split('/').at(-1);
      paths.push(action);
      expect(options.headers.Authorization).toBe(`Bearer ${binding.token}`);
      const input = JSON.parse(options.body);
      const request = action === 'quote' ? input : input.request;
      const quote = { callId: request.callId, modelKey: request.modelKey, canvasRevision: request.canvasRevision,
        configRevision: 2, rateRevision: 3, points: 7, maxOutputTokens: request.maxOutputTokens, state: action === 'quote' ? 'quoted' : 'confirmed_unreserved' };
      if (action === 'confirm-quote' && failConfirm) throw new Error('synthetic disconnect');
      return Response.json({ code: 0, data: quote });
    } });
  return { broker, paths, emitted: emitted.promise };
}

test('每次调用明确确认，重复观察不重复报价且外部不能更改绑定', async () => {
  const f = fixture();
  const result = f.broker.ask(binding, wire);
  expect(f.broker.ask(binding, wire)).toBe(result);
  const quote = await f.emitted;
  expect(JSON.stringify(quote)).not.toContain(binding.token);
  expect(f.broker.current({ ...binding, token: 'd'.repeat(43) })).toBeNull();
  expect(f.broker.current(binding)).toEqual(quote);
  await expect(f.broker.decide({ ...binding, token: 'd'.repeat(43) }, quote, true)).rejects.toMatchObject({ reason: 'team_confirmation_changed' });
  await expect(f.broker.decide(binding, { ...quote, points: 1 }, true)).rejects.toMatchObject({ reason: 'team_confirmation_changed' });
  expect(f.paths).toEqual(['quote']);
  expect(await f.broker.decide(binding, quote, true)).toEqual({ accepted: true });
  expect((await result).state).toBe('confirmed_unreserved');
  expect(f.paths).toEqual(['quote', 'confirm-quote']);
  expect(f.broker.current(binding)).toBeNull();
});

test('拒绝、断线和取消不触发预留或发送', async () => {
  const denied = fixture();
  const denial = denied.broker.ask(binding, wire);
  const denialCheck = denial.then(() => null, error => error);
  const quote = await denied.emitted;
  expect(await denied.broker.decide(binding, quote, false)).toEqual({ accepted: false });
  expect(await denialCheck).toMatchObject({ reason: 'team_model_declined' });
  expect(denied.paths).toEqual(['quote']);

  const disconnected = fixture({ failConfirm: true });
  const unknown = disconnected.broker.ask(binding, wire);
  const unknownCheck = unknown.then(() => null, error => error);
  const second = await disconnected.emitted;
  await expect(disconnected.broker.decide(binding, second, true)).rejects.toMatchObject({ reason: 'team_confirmation_unavailable' });
  expect(await unknownCheck).toMatchObject({ reason: 'team_confirmation_unavailable' });
  expect(disconnected.broker.current(binding)).toBeNull();
  expect(disconnected.paths).toEqual(['quote', 'confirm-quote']);

  const stopped = fixture();
  const controller = new AbortController();
  const aborted = stopped.broker.ask(binding, wire, controller.signal);
  const abortCheck = aborted.then(() => null, error => error);
  await stopped.emitted;
  controller.abort();
  expect(await abortCheck).toMatchObject({ name: 'AbortError' });
  expect(stopped.paths).toEqual(['quote']);
});
