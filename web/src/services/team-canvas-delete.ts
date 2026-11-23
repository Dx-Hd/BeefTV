import { isEmbeddedRuntime } from "@/lib/embedded-runtime";
import { APP_STATE_STORE_NAME, localForageInstance } from "@/lib/localforage-storage";
import { getActiveUserScope, onStorageNamespaceChange } from "@/lib/user-scope";
import { ApiError, http } from "@/services/api/request";
import { teamCanvas } from "@/services/api/team-member";
import { loadCanvasOperationJournal } from "@/services/canvas-operation-journal";
import { readCanvasSyncDrafts } from "@/services/canvas-sync-drafts";
import { hasUnconfirmedCanvasEdits } from "@/services/local-workspace-repository";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";

export type TeamCanvasDeleteTarget = { id: string; title: string; revision: number };

function requireDeleteSession(session: TeamCanvasSession, signal: AbortSignal) {
    signal.throwIfAborted();
    requireCurrentTeamCanvasSession(session);
    const expected = isEmbeddedRuntime() ? `embedded-workspace-v1:${session.scope}` : session.scope;
    if (getActiveUserScope() !== expected) throw new Error("团队画布已切换，请重新打开画布");
    if (session.auth.member.role !== "admin") throw new Error("只有团队管理员可以删除画布");
}

function guardDeleteSession(session: TeamCanvasSession, signal: AbortSignal) {
    requireDeleteSession(session, signal);
    let changed = false;
    const controller = new AbortController();
    const close = onStorageNamespaceChange(() => { changed = true; controller.abort(); });
    const combined = AbortSignal.any([signal, controller.signal]);
    const check = () => {
        if (changed) throw new Error("团队画布已切换，请重新打开画布");
        requireDeleteSession(session, combined);
    };
    return { signal: combined, check, close };
}

export async function prepareTeamCanvasDelete(session: TeamCanvasSession, id: string, signal: AbortSignal): Promise<TeamCanvasDeleteTarget> {
    const guard = guardDeleteSession(session, signal);
    try {
        if (!id || id.trim() !== id || id === session.canvasId) throw new Error("目标画布无效");
        const canvas = await teamCanvas(session.auth.session, id, guard.signal);
        guard.check();
        if (canvas.id !== id || typeof canvas.revision !== "number" || !Number.isSafeInteger(canvas.revision) || canvas.revision < 1) {
            throw new Error("目标画布版本无效，请刷新后重试");
        }
        return { id, title: canvas.title?.trim() || "未命名画布", revision: canvas.revision };
    } finally {
        guard.close();
    }
}

export async function deleteOtherTeamCanvas(session: TeamCanvasSession, target: TeamCanvasDeleteTarget, signal: AbortSignal): Promise<void> {
    const guard = guardDeleteSession(session, signal);
    try {
        if (!target.id || target.id === session.canvasId || !Number.isSafeInteger(target.revision) || target.revision < 1) throw new Error("目标画布无效");
        if (!navigator.locks) throw new Error("当前浏览器不支持安全画布锁，无法删除");
        const suffix = `${session.auth.member.teamId}:${session.auth.member.id}:${target.id}`;
        await navigator.locks.request(`team-canvas-draft:${suffix}`, { ifAvailable: true }, async (canvasLock) => {
            if (!canvasLock) throw new Error("该画布已在另一个标签页编辑，请先关闭并保存");
            await navigator.locks.request(`team-drawing:${JSON.stringify([session.auth.member.teamId, target.id])}`, { ifAvailable: true }, async (drawingLock) => {
                if (!drawingLock) throw new Error("该画布的绘图正在编辑或保存，请完成后重试");
                guard.check();
                const store = localForageInstance(APP_STATE_STORE_NAME);
                const [draft, intent, journal, drafts] = await Promise.all([
                    store.getItem(`team-canvas-draft:${suffix}`),
                    store.getItem(`team-generation-intent:${suffix}`),
                    loadCanvasOperationJournal(target.id, getActiveUserScope()),
                    readCanvasSyncDrafts(target.id, getActiveUserScope()),
                ]);
                guard.check();
                if (draft !== null || intent !== null || journal.inFlight || journal.pendingProjection || drafts.length || hasUnconfirmedCanvasEdits(target.id)) {
                    throw new Error("目标画布有未处理的本地草稿或操作，请先打开并处理");
                }
                try {
                    const result = await http.delete<{ deleted: boolean }>(`/team/canvases/${encodeURIComponent(target.id)}`, {
                        headers: { Authorization: `Bearer ${session.auth.session}` }, params: { revision: target.revision }, signal: guard.signal,
                    });
                    guard.check();
                    if (!result?.deleted) throw new Error("画布删除回执无效");
                } catch (error) {
                    guard.check();
                    if (error instanceof ApiError && error.status && error.status < 500 && ![408, 425, 429].includes(error.status)) throw error;
                    try {
                        await teamCanvas(session.auth.session, target.id, guard.signal);
                        guard.check();
                    } catch (cause) {
                        guard.check();
                        if (cause instanceof ApiError && cause.status === 404) return;
                        if (cause instanceof ApiError && cause.status === 401) throw cause;
                    }
                    throw new Error("画布删除结果尚未确认，请刷新画布列表核对", { cause: error });
                }
            });
        });
    } finally {
        guard.close();
    }
}
