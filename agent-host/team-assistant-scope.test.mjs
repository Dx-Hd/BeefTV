import { expect, test } from 'bun:test';
import path from 'node:path';
import { teamAssistantStorage } from './team-assistant-scope.mjs';

const root = path.resolve('synthetic-only');
const scope = { teamId: 'private-team-id', memberId: 'private-member-id', canvasId: 'private-canvas-id' };

test('同画布的团队与成员会话目录彼此隔离', () => {
  const original = teamAssistantStorage(root, scope);
  expect(teamAssistantStorage(root, { ...scope })).toEqual(original);
  for (const changed of [{ ...scope, teamId: 'other-team' }, { ...scope, memberId: 'other-member' }, { ...scope, canvasId: 'other-canvas' }]) {
    expect(teamAssistantStorage(root, changed).sessionRoot).not.toBe(original.sessionRoot);
  }
  expect(original.sessionRoot).not.toBe(path.join(root, 'sessions'));
  expect(original.sessionRoot).not.toContain(scope.teamId);
  expect(() => teamAssistantStorage(root, { ...scope, memberId: '\n' })).toThrow();
  expect(() => teamAssistantStorage('relative', scope)).toThrow();
});
