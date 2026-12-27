import { normalizeCanvasProjectGraph } from "@/lib/canvas/canvas-content";
import { http } from "@/services/api/request";
import { getTeamCanvasSession } from "@/services/team-canvas-session";
import { clearCanvasExternalRevisionConflict, flushCanvasStorePersistence, restoreCachedCanvas, useCanvasStore, type CanvasProject } from "@/stores/canvas/use-canvas-store";
import { getActiveUserScope } from "@/lib/user-scope";
import { CanvasJournalError, loadCanvasOperationJournal, updateCanvasOperationJournal } from "@/services/canvas-operation-journal";
import { CanvasBackendSubmitPausedError, isCanvasRevisionConflict, resumeCanvasBackendSubmit } from "@/services/canvas-revision-conflict";
import { CanvasProjectionError } from "@/services/canvas-projection-error";
import { beginCanvasHydration, finishCanvasHydration } from "./canvas-hydration-health";
import { readCanvasDirectoryPage } from "@/services/workspace-canvas-directory";
import { notifyCanvasRefresh } from "@/services/local-workspace-sync";
import { restoreCanvasHistory } from "@/services/api/workspace-data";

export async function readLocalCanvasProjectFromBackend(id: string): Promise<CanvasProject> {
    const team = getTeamCanvasSession();
    if (team) return (await import("@/services/team-canvas-repository")).readTeamCanvasProject(team, id);
    const response = await http.get<{ project: CanvasProject }>(`/canvas-projects/${encodeURIComponent(id)}`);
    if (!response.project || response.project.id !== id || !Array.isArray(response.project.nodes)) throw new Error("画布内容未完整返回，请重试");
    return normalizeCanvasProjectGraph(response.project);
}

export type RemoteReconcileOutcome =
    | { kind: "stale" | "held" | "deferred" | "skipped" }
    | { kind: "applied"; project: CanvasProject | undefined; unconfirmed: boolean };

type ReadProjection = {
    withCanvasProjection: <T>(scope: string, id: string, fn: () => Promise<T>) => Promise<T>;
    applyBackendCanvasRead: (local: CanvasProject | null | undefined, backend: CanvasProject, hadLive: boolean) => Promise<CanvasProject>;
    replayPendingCanvasProjection: (id: string, scope: string, options?: { throwOnFailure: boolean; assertCurrent?: () => void }) => Promise<unknown>;
    reconcileRemoteCanvasUnlocked: (input: { id: string; remote: CanvasProject; hadLive: boolean;
        onApplied: typeof notifyCanvasRefresh; assertCurrent?: () => void }) => Promise<RemoteReconcileOutcome>;
    projectionStoreFlush: () => Promise<void>;
    applyLiveCanvasProject: (id: string, project: CanvasProject, allowInsert: boolean) => void;
    recordServerConfirmedCanvas: (project: CanvasProject, scope: string) => void;
    isDeleting: (scope: string, id: string) => boolean;
    scheduleLocalCanvasBackendSync: (id: string) => void;
    openLocalCanvasProject: (id: string) => CanvasProject | null;
    saveKey: (scope: string, id: string) => string;
};

// Reads, explicitly requested restores and external refreshes share the same
// per-canvas lock and write journal as the save path.
export function createWorkspaceCanvasReader({
    withCanvasProjection, applyBackendCanvasRead, replayPendingCanvasProjection,
    reconcileRemoteCanvasUnlocked, projectionStoreFlush, recordServerConfirmedCanvas,
    applyLiveCanvasProject, isDeleting, scheduleLocalCanvasBackendSync, openLocalCanvasProject, saveKey,
}: ReadProjection) {
    /**
     * Best-effort bridge for the browser preview. The Go local runtime is the
     * canonical store when it is available; IndexedDB remains the offline
     * fallback so a stopped backend never prevents the UI from opening.
     */
    async function hydrateLocalCanvasProjectsFromBackend(options: { full?: boolean; recent?: boolean } = {}) {
        const scope = getActiveUserScope();
        const attempt = beginCanvasHydration();
        let failure = "";
        try {
            if (!options.full) return (await readCanvasDirectoryPage(1, { recent: options.recent })).projects.length > 0;
            const summaries: Array<Pick<CanvasProject, "id">> = [];
            let page = 1;
            let hasMore = true;
            while (hasMore) {
                const response = await http.get<{ projects: Array<Pick<CanvasProject, "id">>; hasMore?: boolean }>("/canvas-projects", {
                    params: { page, pageSize: 50, sort: "updated" },
                });
                const batch = Array.isArray(response.projects) ? response.projects : [];
                hasMore = response.hasMore === true;
                if (hasMore && batch.length === 0) throw new Error("项目分页未返回内容，请重试");
                summaries.push(...batch);
                page += 1;
            }
            if (summaries.length === 0) return false;
            const projects = (await Promise.all(summaries.map(async (summary) => {
                const detail = await http.get<{ project: CanvasProject }>(`/canvas-projects/${encodeURIComponent(summary.id)}`);
                if (!detail.project) throw new Error("项目内容未返回");
                return normalizeCanvasProjectGraph(detail.project);
            }))).filter((project): project is CanvasProject => Boolean(project));
            if (projects.length === 0) return false;
            if (getActiveUserScope() !== scope) throw new DOMException("Aborted", "AbortError");
            for (const project of projects) {
                if (!openLocalCanvasProject(project.id)) await restoreCachedCanvas(project.id, scope);
            }
            const current = useCanvasStore.getState().projects;
            const byId = new Map(current.map((project) => [project.id, project]));
            const existedIds = new Set(current.map((project) => project.id));
            for (const [index, project] of projects.entries()) {
                // Warm journals can resolve entirely in microtasks. Give React a
                // render turn between batches so large libraries cannot exhaust
                // its nested-update limit while applying individual projections.
                if (index > 0 && index % 16 === 0) {
                    await new Promise<void>((resolve) => setTimeout(resolve, 0));
                }
                try {
                    await loadCanvasOperationJournal(project.id, scope);
                    await replayPendingCanvasProjection(project.id, scope);
                } catch (error) {
                    if (!(error instanceof CanvasJournalError) && !(error instanceof CanvasProjectionError)) throw error;
                }
                const applied = await applyBackendCanvasRead(byId.get(project.id), project, existedIds.has(project.id));
                if (existedIds.has(project.id) && !openLocalCanvasProject(project.id)) {
                    byId.delete(project.id);
                    continue;
                }
                byId.set(project.id, applied);
            }
            // A user may create a canvas while this older backend snapshot is
            // loading. Keep projects added after `byId` was captured.
            useCanvasStore.setState((state) => ({ projects: [
                ...state.projects.filter((project) => !byId.has(project.id)),
                ...byId.values(),
            ] }));
            await flushCanvasStorePersistence();
            return true;
        } catch (error) {
            console.error("项目列表同步失败", error);
            failure = "项目暂时无法读取，现有数据已保留。请重试或在设置中导出问题记录。";
            return false;
        } finally {
            finishCanvasHydration(attempt, failure);
        }
    }

    const opening = new Map<string, { team: ReturnType<typeof getTeamCanvasSession>; promise: Promise<CanvasProject | null> }>();

    function openLocalCanvasProjectFromBackend(id: string) {
        const key = saveKey(getActiveUserScope(), id);
        const team = getTeamCanvasSession();
        const pending = opening.get(key);
        if (pending && pending.team === team) return pending.promise;
        const promise = openCanvasDocument(id);
        opening.set(key, { team, promise });
        const clear = () => { if (opening.get(key)?.promise === promise) opening.delete(key); };
        void promise.then(clear, clear);
        return promise;
    }

    async function openCanvasDocument(id: string) {
        const scope = getActiveUserScope();
        const owner = getTeamCanvasSession();
        if (!openLocalCanvasProject(id)) await restoreCachedCanvas(id, scope);
        if (scope !== getActiveUserScope() || owner !== getTeamCanvasSession()) return null;
        const existed = Boolean(openLocalCanvasProject(id));
        try {
            try {
                await loadCanvasOperationJournal(id, scope);
                await replayPendingCanvasProjection(id, scope);
            } catch (error) {
                if (!(error instanceof CanvasJournalError) && !(error instanceof CanvasProjectionError)) throw error;
            }
            const backendProject = await readLocalCanvasProjectFromBackend(id);
            if (scope !== getActiveUserScope() || owner !== getTeamCanvasSession()) return null;
            if (!backendProject) return openLocalCanvasProject(id);
            const project = await applyBackendCanvasRead(openLocalCanvasProject(id), backendProject, existed);
            if (existed && !openLocalCanvasProject(id)) return openLocalCanvasProject(id);
            // 读取结果已在投影锁内落到本地，这里只补上缺失的画布，不再整份覆盖：
            // 等待期间编辑器可能已经把新的编辑并进本地文档，整份覆盖会把它们冲掉。
            if (!openLocalCanvasProject(id)) {
                useCanvasStore.setState((state) => state.projects.some((item) => item.id === id) ? state : { projects: [...state.projects, project] });
            }
            await flushCanvasStorePersistence();
            return openLocalCanvasProject(id) ?? project;
        } catch (error) {
            if (owner || owner !== getTeamCanvasSession() || scope !== getActiveUserScope()) throw error;
            return openLocalCanvasProject(id);
        }
    }

    function restoreHistoryRequestError(snapshotId: unknown, revision: unknown) {
        const identity = typeof snapshotId === "string" ? snapshotId.trim() : "";
        if (!identity) throw new Error("历史版本不存在或已过期，请刷新历史列表");
        if (typeof revision !== "number" || !Number.isInteger(revision) || revision < 0) {
            throw new Error("请先刷新画布版本再恢复");
        }
        return { snapshotId: identity, revision };
    }

    function restoreDidNotApply() {
        return new Error("恢复没有完成，画布内容没有被替换。");
    }

    /**
     * 用户显式恢复历史版本。走服务端 RestoreCanvasHistory CAS；失败必须抛出，
     * 不能退回 openLocalCanvasProjectFromBackend（它会吞错并打开当前稿）。
     */
    async function restoreLocalCanvasProjectFromHistory(
        id: string,
        historyRestore: { snapshotId: string; revision: number },
    ): Promise<CanvasProject> {
        const canvasId = id.trim();
        if (!canvasId) throw new Error("画布不存在或无权访问");
        const { snapshotId, revision } = restoreHistoryRequestError(historyRestore.snapshotId, historyRestore.revision);
        return withCanvasProjection(getActiveUserScope(), canvasId, () => restoreLocalCanvasProjectFromHistoryUnlocked(canvasId, snapshotId, revision));
    }

    async function restoreLocalCanvasProjectFromHistoryUnlocked(
        id: string,
        snapshotId: string,
        revision: number,
    ): Promise<CanvasProject> {
        const scope = getActiveUserScope();
        if (isDeleting(scope, id)) {
            throw new CanvasBackendSubmitPausedError("画布正在删除，未提交");
        }
        let receipt;
        try {
            const response = await restoreCanvasHistory(id, snapshotId, revision);
            receipt = response?.project;
        } catch (error) {
            if (isCanvasRevisionConflict(error)) {
                throw new Error("当前画布已有更新，这次没有恢复。请重新打开版本记录后再试。");
            }
            throw error;
        }
        if (!receipt || receipt.id !== id) throw restoreDidNotApply();
        const restoredRevision = receipt.revision;
        if (typeof restoredRevision !== "number" || !Number.isInteger(restoredRevision) || restoredRevision <= revision) {
            throw restoreDidNotApply();
        }
        const backendProject = await readLocalCanvasProjectFromBackend(id);
        if (backendProject.id !== id || (backendProject.revision ?? 0) !== restoredRevision) {
            throw new Error("恢复后没有读到新版本，请重试。");
        }
        await updateCanvasOperationJournal(id, scope, (current) => ({
            ...current,
            confirmedRevision: restoredRevision,
            confirmedSnapshot: structuredClone(backendProject),
            inFlight: null,
            pendingProjection: null,
        }));
        recordServerConfirmedCanvas(backendProject, scope);
        clearCanvasExternalRevisionConflict(scope, id);
        resumeCanvasBackendSubmit(id, scope);
        applyLiveCanvasProject(id, backendProject, true);
        await projectionStoreFlush();
        const live = openLocalCanvasProject(id);
        if (!live || (live.revision ?? 0) !== restoredRevision) throw restoreDidNotApply();
        return live;
    }

    /**
     * 外部写入（内置助手回合、CLI/MCP 操作）后把服务端内容投影到本地编辑器。
     *
     * 与 `openLocalCanvasProjectFromBackend` 的区别：这里不假设本地一定服从服务端。
     * 有服务端尚未确认的编辑时，按已确认基线三路合并：改的是不同字段就两边都保留，
     * 并排一次提交把本地改动带着新 revision 写回；同一字段两边都改过才保留本地内容、
     * 把远端留作候选并暂停自动提交。
     *
     * 合并判断在 GET 返回之后、投影锁之内进行：等待网络期间用户仍可能继续编辑，
     * 用请求发出时的判断会漏掉这些新编辑。
     */
    async function refreshLocalCanvasProjectIfChanged(id: string, assertCurrent?: () => void) {
        assertCurrent?.();
        const scope = getActiveUserScope();
        if (!openLocalCanvasProject(id)) await restoreCachedCanvas(id, scope);
        assertCurrent?.();
        if (scope !== getActiveUserScope()) return;
        const existed = Boolean(openLocalCanvasProject(id));
        try {
            try {
                await loadCanvasOperationJournal(id, scope);
                assertCurrent?.();
                await replayPendingCanvasProjection(id, scope, { throwOnFailure: false, assertCurrent });
                assertCurrent?.();
            } catch (error) {
                assertCurrent?.();
                if (!(error instanceof CanvasJournalError)) throw error;
                return undefined;
            }
            assertCurrent?.();
            const remote = await readLocalCanvasProjectFromBackend(id);
            assertCurrent?.();
            if (existed && !openLocalCanvasProject(id)) return undefined;
            const result = await withCanvasProjection(scope, id, async () => {
                assertCurrent?.();
                if (existed && !openLocalCanvasProject(id)) return undefined;
                // 读取可能早于本机提交回执：在同一投影锁内对照已确认版本，相同或更旧的快照直接忽略。
                const outcome = await reconcileRemoteCanvasUnlocked({
                    id,
                    remote,
                    hadLive: Boolean(openLocalCanvasProject(id)) || existed,
                    onApplied: notifyCanvasRefresh,
                    assertCurrent,
                });
                assertCurrent?.();
                // 合并后仍有本地改动，或在途提交等待重放：排一次提交，不必等用户下一次编辑。
                if (outcome.kind === "deferred" || (outcome.kind === "applied" && outcome.unconfirmed)) scheduleLocalCanvasBackendSync(id);
                return outcome.kind === "applied" ? outcome.project : undefined;
            });
            assertCurrent?.();
            return result;
        } catch {
            assertCurrent?.();
            return undefined;
        }
    }

    return { hydrateLocalCanvasProjectsFromBackend, openLocalCanvasProjectFromBackend, restoreLocalCanvasProjectFromHistory, refreshLocalCanvasProjectIfChanged };
}
