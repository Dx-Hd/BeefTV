import { APP_STATE_STORE_NAME, localForageInstance } from "@/lib/localforage-storage";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import type { TeamWorkflowStart } from "@/services/api/team-canvas-workflow-runs";

export type TeamWorkflowJournal = { templateId: string; request: TeamWorkflowStart; runId?: string; confirming?: boolean; confirmingStepOperationId?: string };

const store = localForageInstance(APP_STATE_STORE_NAME);
const key = (session: TeamCanvasSession, instanceId: string) => `team-workflow-intent:${JSON.stringify([session.auth.member.teamId, session.auth.member.id, session.canvasId, instanceId])}`;
const integer = (value: unknown) => typeof value === "number" && Number.isSafeInteger(value) && value > 0;

export async function readTeamWorkflowJournal(session: TeamCanvasSession, instanceId: string) {
    requireCurrentTeamCanvasSession(session);
    const value = await store.getItem<TeamWorkflowJournal>(key(session, instanceId));
    requireCurrentTeamCanvasSession(session);
    if (value == null) return undefined;
    if (!value.templateId || !value.request || value.request.canvasId !== session.canvasId || value.request.instanceId !== instanceId || !value.request.clientOperationId || !integer(value.request.canvasRevision) || !integer(value.request.templateRevision) || (value.runId != null && !value.runId) || (value.confirming != null && typeof value.confirming !== "boolean") || (value.confirmingStepOperationId != null && (typeof value.confirmingStepOperationId !== "string" || !value.confirmingStepOperationId))) throw new Error("原工作流操作记录异常，请核对后再运行");
    return value;
}

export async function writeTeamWorkflowJournal(session: TeamCanvasSession, instanceId: string, journal: TeamWorkflowJournal) {
    requireCurrentTeamCanvasSession(session);
    await store.setItem(key(session, instanceId), journal);
    requireCurrentTeamCanvasSession(session);
}

export async function removeTeamWorkflowJournal(session: TeamCanvasSession, instanceId: string, expected: TeamWorkflowJournal) {
    const current = await readTeamWorkflowJournal(session, instanceId);
    if (JSON.stringify(current) !== JSON.stringify(expected)) throw new Error("原工作流操作记录已变化，请重新核对");
    await store.removeItem(key(session, instanceId));
    requireCurrentTeamCanvasSession(session);
}

export async function withTeamWorkflowLock<T>(session: TeamCanvasSession, instanceId: string, action: () => Promise<T>): Promise<T> {
    requireCurrentTeamCanvasSession(session);
    if (!globalThis.navigator?.locks) throw new Error("当前浏览器无法安全协调工作流操作");
    return navigator.locks.request(key(session, instanceId), { ifAvailable: true }, async (lock) => {
        if (!lock) throw new Error("其他页面正在处理此工作流，请稍后核对");
        requireCurrentTeamCanvasSession(session);
        return action();
    });
}
