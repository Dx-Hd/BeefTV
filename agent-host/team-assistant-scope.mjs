import crypto from 'node:crypto';
import path from 'node:path';

export function teamAssistantStorage(dataDir, { teamId, memberId, canvasId }) {
  const valid = value => typeof value === 'string' && value.length > 0 && value.length <= 256 && value === value.trim() && !/[\x00-\x1f\x7f]/.test(value);
  if (typeof dataDir !== 'string' || !path.isAbsolute(dataDir) || !valid(teamId) || !valid(memberId) || !valid(canvasId)) throw new Error('team_assistant_scope_invalid');
  const key = crypto.createHash('sha256').update(JSON.stringify([teamId, memberId, canvasId])).digest('hex');
  const root = path.join(dataDir, 'team-assistant-v1', key);
  return { sessionRoot: path.join(root, 'sessions'), workspaceRoot: path.join(root, 'workspace'), agentDir: path.join(root, 'agent') };
}
