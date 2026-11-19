import crypto from 'node:crypto';
import { defineExtension, GenerationTask, hook } from '@earendil-works/pi-durable';

export function teamAssistantModelCallId({ turnId, sessionId, taskId }) {
  if (!/^[0-9a-f]{48}$/.test(turnId || '') ||
      !/^durable:[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}$/.test(sessionId || '') ||
      !Number.isSafeInteger(taskId) || taskId < 1) throw new Error('team_model_identity_invalid');
  return `durable:${crypto.createHash('sha256').update(JSON.stringify([turnId, sessionId, taskId])).digest('hex')}`;
}

export function createTeamAssistantModelIdentity({ getBinding, register }) {
  if (typeof getBinding !== 'function' || typeof register !== 'function') throw new Error('team_model_identity_invalid');
  return defineExtension({
    name: 'dxtv.team.model-identity',
    hooks: [hook(GenerationTask, {
      beforeProviderRequest: async ({ model, payload }, api) => {
        const binding = await getBinding();
        const callId = teamAssistantModelCallId({ ...binding, taskId: api.taskId });
        if (model?.api !== 'openai-completions' || !payload || typeof payload !== 'object' || Array.isArray(payload) ||
            (Object.hasOwn(payload, 'user') && payload.user !== callId)) throw new Error('team_model_identity_invalid');
        await register({ ...binding, callId });
        return { payload: { ...payload, user: callId } };
      },
    })],
  });
}
