import crypto from 'node:crypto';

const publicFields = ['turnId', 'sessionId', 'callId', 'modelKey', 'canvasRevision', 'configRevision', 'rateRevision', 'points', 'maxOutputTokens'];
const fail = (reason) => Object.assign(new Error(reason), { reason });
const keyOf = ({ turnId, sessionId, callId }) => JSON.stringify([turnId, sessionId, callId]);
const equalSecret = (a, b) => {
  const left = Buffer.from(a), right = Buffer.from(b);
  return left.length === right.length && crypto.timingSafeEqual(left, right);
};

export function createTeamAssistantConfirmations({ baseUrl, fetchImpl, onQuote = () => {} }) {
  const url = new URL(baseUrl);
  if (!['http:', 'https:'].includes(url.protocol) || !url.hostname || url.username || url.password || url.search || url.hash || typeof fetchImpl !== 'function' || typeof onQuote !== 'function') throw fail('team_confirmation_invalid');
  const base = url.href.replace(/\/+$/, '');
  const pending = new Map();

  async function post(binding, action, body, signal) {
    let response;
    try {
      response = await fetchImpl(`${base}/assistant/turns/${encodeURIComponent(binding.turnId)}/model/${action}`, {
        method: 'POST', headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${binding.token}` },
        body, signal: signal ? AbortSignal.any([signal, AbortSignal.timeout(30000)]) : AbortSignal.timeout(30000), redirect: 'error',
      });
      const envelope = await response.json();
      if (!response.ok || envelope?.code !== 0 || !envelope.data) throw fail('team_confirmation_rejected');
      return envelope.data;
    } catch (error) {
      if (signal?.aborted) throw Object.assign(new Error('aborted'), { name: 'AbortError' });
      if (error?.reason) throw error;
      throw fail('team_confirmation_unavailable');
    }
  }

  function ask(binding, wire, signal) {
    if (!binding || !/^[0-9a-f]{48}$/.test(binding.turnId || '') ||
        !/^durable:[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}$/.test(binding.sessionId || '') ||
        !/^durable:[a-f0-9]{64}$/.test(binding.callId || '') || !/^[A-Za-z0-9_-]{43}$/.test(binding.token || '') ||
        typeof binding.modelKey !== 'string' || !binding.modelKey || !Number.isSafeInteger(binding.canvasRevision) || binding.canvasRevision < 1 ||
        !Number.isSafeInteger(binding.maxOutputTokens) || binding.maxOutputTokens < 1 || typeof wire !== 'string' || Buffer.byteLength(wire) > 8 << 20) throw fail('team_confirmation_invalid');
    try {
      const payload = JSON.parse(wire);
      if (!payload || typeof payload !== 'object' || Array.isArray(payload) || payload.user !== binding.callId) throw new Error();
    } catch { throw fail('team_confirmation_invalid'); }
    signal?.throwIfAborted();
    const key = keyOf(binding);
    const request = JSON.stringify({ callId: binding.callId, sessionId: binding.sessionId, modelKey: binding.modelKey, canvasRevision: binding.canvasRevision, maxOutputTokens: binding.maxOutputTokens });
    const requestBody = `${request.slice(0, -1)},"wire":${wire}}`;
    const digest = crypto.createHash('sha256').update(requestBody).digest('hex');
    const existing = pending.get(key);
    if (existing) {
      if (existing.digest !== digest || !equalSecret(existing.binding.token, binding.token)) throw fail('team_confirmation_changed');
      return existing.promise;
    }
    const deferred = Promise.withResolvers();
    const item = { binding: { ...binding }, requestBody, digest, promise: deferred.promise, resolve: deferred.resolve, reject: deferred.reject, quote: null, deciding: false };
    pending.set(key, item);
    const cleanup = () => { if (pending.get(key) === item) pending.delete(key); signal?.removeEventListener('abort', abort); };
    item.cleanup = cleanup;
    const abort = () => { cleanup(); item.reject(Object.assign(new Error('aborted'), { name: 'AbortError' })); };
    signal?.addEventListener('abort', abort, { once: true });
    void (async () => {
      try {
        const quote = await post(item.binding, 'quote', requestBody, signal);
        if (pending.get(key) !== item) return;
        if (quote.callId !== binding.callId || quote.modelKey !== binding.modelKey || quote.canvasRevision !== binding.canvasRevision || quote.maxOutputTokens !== binding.maxOutputTokens ||
            !Number.isSafeInteger(quote.points) || quote.points < 0 || !Number.isSafeInteger(quote.configRevision) || quote.configRevision < 0 ||
            !Number.isSafeInteger(quote.rateRevision) || quote.rateRevision < 0 || !['quoted', 'confirmed_unreserved'].includes(quote.state)) throw fail('team_confirmation_invalid');
        item.quote = { turnId: binding.turnId, sessionId: binding.sessionId, callId: quote.callId, modelKey: quote.modelKey, canvasRevision: quote.canvasRevision,
          configRevision: quote.configRevision, rateRevision: quote.rateRevision, points: quote.points, maxOutputTokens: quote.maxOutputTokens };
        onQuote({ ...item.quote });
      } catch (error) { cleanup(); item.reject(error); }
    })();
    return item.promise;
  }

  function current(binding) {
    const item = pending.get(keyOf(binding));
    if (!item || !item.quote || item.deciding || !equalSecret(item.binding.token, binding.token || '')) return null;
    return { ...item.quote };
  }

  async function decide(binding, quote, accepted) {
    const key = keyOf(binding), item = pending.get(key);
    if (!item || !item.quote || item.deciding || typeof accepted !== 'boolean' || !equalSecret(item.binding.token, binding.token || '') ||
        publicFields.some(field => quote?.[field] !== item.quote[field])) throw fail('team_confirmation_changed');
    item.deciding = true;
    if (!accepted) {
      item.cleanup();
      item.reject(fail('team_model_declined'));
      return { accepted: false };
    }
    try {
      const confirmation = Object.fromEntries(publicFields.filter(field => field !== 'turnId' && field !== 'sessionId').map(field => [field, item.quote[field]]));
      const body = `{"request":${item.requestBody},"confirmation":${JSON.stringify(confirmation)}}`;
      const result = await post(item.binding, 'confirm-quote', body);
      if (pending.get(key) !== item || result.state !== 'confirmed_unreserved' ||
          Object.keys(confirmation).some(field => result[field] !== confirmation[field])) throw fail('team_confirmation_changed');
      item.cleanup();
      item.resolve(result);
      return { accepted: true };
    } catch (error) {
      item.cleanup();
      item.reject(error);
      throw error;
    }
  }

  return { ask, current, decide };
}
