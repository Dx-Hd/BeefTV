import { expect, test } from 'bun:test';
import { teamAssistantModelCallId } from './team-assistant-model-identity.mjs';

const binding = { turnId: 'a'.repeat(48), sessionId: 'durable:11111111-2222-3333-4444-555555555555', taskId: 21 };

test('Durable 模型调用身份跨重读稳定且隔离不同任务和会话', () => {
  const original = teamAssistantModelCallId(binding);
  expect(teamAssistantModelCallId({ ...binding })).toBe(original);
  expect(teamAssistantModelCallId({ ...binding, taskId: 22 })).not.toBe(original);
  expect(teamAssistantModelCallId({ ...binding, turnId: 'b'.repeat(48) })).not.toBe(original);
  expect(teamAssistantModelCallId({ ...binding, sessionId: 'durable:aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee' })).not.toBe(original);
  expect(original).toMatch(/^durable:[a-f0-9]{64}$/);
  expect(() => teamAssistantModelCallId({ ...binding, taskId: 0 })).toThrow();
});
