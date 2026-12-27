import { acceptCanvasExternalRevisionCandidate, applyExternalCanvasRevision, canvasDocumentBase, canvasDurableSnapshot, canvasExternalRevisionConflict, clearCanvasDocumentBase, clearCanvasExternalRevisionConflict, flushCanvasStorePersistence, recordCanvasDocumentBase, useCanvasStore, type CanvasProject } from "@/stores/canvas/use-canvas-store";
import { useCanvasHistoryStore } from "@/stores/canvas/use-canvas-history-store";
import { ApiError, http } from "@/services/api/request";
import { commitCanvasDocument } from "@/services/api/operations";
import { notifyCanvasRefresh } from "@/services/local-workspace-sync";
import { canvasBackendSubmitPaused, CanvasBackendSubmitPausedError, clearCanvasBackendSaveProgress, handleRejectedCanvasBackendSave, isCanvasRevisionConflict, isCanvasSubmitControlError, pauseCanvasBackendSubmit, preserveCanvasConflictDraft, resumeCanvasBackendSubmit } from "@/services/canvas-revision-conflict";
import { clearCanvasOperationJournal, clearCanvasPendingProjection, loadCanvasOperationJournal, newCanvasCommitOperationId, peekCanvasOperationJournal, recordConfirmedCanvasCommit, updateCanvasOperationJournal, type CanvasCommitPayload } from "@/services/canvas-operation-journal";
import { buildCanvasDelta } from "@/services/canvas-document-delta";
import { CanvasProjectionError, incompleteCanvasProjection } from "@/services/canvas-projection-error";
import { isLocalWorkspaceMode } from "@/services/workspace-mode";
import { getActiveUserScope } from "@/lib/user-scope";
import { getTeamCanvasSession } from "@/services/team-canvas-session";
import { assertCanvasSaveOwner, captureCanvasSaveOwner, forgetCanvasSaveOperation, ownsCanvasSaveOperation, rememberCanvasSaveOperation, resetCanvasSaveOperations, type CanvasSaveOwner } from "@/services/canvas-backend-save-owner";
import { createCanvasBackendSaveQueue } from "@/services/canvas-backend-save-queue";
import { commitTeamCanvasProject, readTeamCanvasProject } from "@/services/team-canvas-repository";
import { normalizeTeamCanvasProject } from "@/services/team-canvas-document";
import { remoteRebaseConflicts, selectPreferredCanvasProject } from "@/services/workspace-canvas-comparison";
import { createWorkspaceCanvasReader, readLocalCanvasProjectFromBackend, type RemoteReconcileOutcome } from "@/services/workspace-canvas-read";
import { invalidateCanvasDirectory } from "@/services/workspace-canvas-directory";
export { selectPreferredCanvasProject } from "@/services/workspace-canvas-comparison";
export { readLocalCanvasProjectFromBackend } from "@/services/workspace-canvas-read";
import { normalizeCanvasProjectGraph, sameCanvasDocument } from "@/lib/canvas/canvas-content";
import { canvasUnconfirmedReason, canvasUnconfirmedDiagnostic, revertUnchangedCanvasDocumentPatch, type CanvasDocumentPersistPatch, type CanvasUnconfirmedState } from "@/lib/canvas/canvas-unconfirmed-edits";
import { rebaseCanvasDocumentThreeWay, settleInFlightGenerationOverlay } from "@/lib/canvas/canvas-document-rebase";
import { traceCanvasGraph } from "@/lib/canvas/canvas-graph-trace";

export { CanvasBackendSubmitPausedError } from "@/services/canvas-revision-conflict";
export { CanvasProjectionError } from "@/services/canvas-projection-error";

type LocalCanvasContent = Partial<Pick<CanvasProject, "nodes" | "connections" | "chatSessions" | "activeChatId">>;
type CanvasSaveSummary = Pick<CanvasProject, "id" | "title" | "createdAt" | "updatedAt" | "revision">;

const canvasProjectionLocks = new Map<string, Promise<void>>();
const canvasDeleting = new Set<string>();
const backendSaveQueue = createCanvasBackendSaveQueue({
    isDeleting: (id, scope) => canvasDeleting.has(saveKey(scope, id)),
    commit: (id, owner) => commitLiveCanvasDocument(id, owner),
});
let projectionStoreFlush: () => Promise<void> = () => flushCanvasStorePersistence();

export function setCanvasProjectionStoreFlushForTest(flush: (() => Promise<void>) | null) {
    projectionStoreFlush = flush ?? (() => flushCanvasStorePersistence());
}

function withCanvasProjection<T>(scope: string, id: string, fn: () => Promise<T>): Promise<T> {
    const key = saveKey(scope, id);
    const run = (canvasProjectionLocks.get(key) ?? Promise.resolve()).then(fn, fn);
    canvasProjectionLocks.set(key, run.then(() => undefined, () => undefined));
    return run;
}

/**
 * 每画布最后一次被服务端确认的文档快照：成功提交的入参，或从服务端读回并被
 * 采纳的内容。它是判断「本地是否有服务端尚未确认的编辑」的唯一权威基线——
 * 浏览器存储队列只说明有没有写进 IndexedDB，不代表服务端已经收到。
 */
const serverConfirmedCanvasSnapshots = new Map<string, CanvasProject>();

function saveKey(scope: string, id: string) {
    return `${scope}\0${id}`;
}

function recordServerConfirmedCanvas(project: CanvasProject | undefined, scope: string) {
    if (!project) return;
    const current = canvasDocumentBase(project.id, scope);
    if (current && (project.revision ?? 0) < current.revision) return;
    serverConfirmedCanvasSnapshots.set(saveKey(scope, project.id), project);
    recordCanvasDocumentBase(project, scope);
}

async function confirmRemoteDocument(project: CanvasProject, scope: string, assertCurrent?: () => void) {
    assertCurrent?.();
    const journal = await recordConfirmedCanvasCommit(project, scope, { unflushedProjection: true });
    assertCurrent?.();
    recordServerConfirmedCanvas(journal.confirmedSnapshot ?? project, scope);
    return journal;
}

function invokeProjectionListener(
    listener: ((project: CanvasProject, previous: CanvasProject | undefined) => void) | undefined,
    project: CanvasProject,
    previous: CanvasProject | undefined,
) {
    if (!listener) return;
    try {
        listener(project, previous);
    } catch (error) {
        console.error("画布刷新通知失败", { id: project.id, error });
    }
}

function canvasBackendSubmitPending(id: string, scope: string) {
    return backendSaveQueue.pending(id, scope);
}

function canvasSubmitBlocked(id: string, scope: string) {
    return canvasBackendSubmitPaused(id, scope) || Boolean(canvasExternalRevisionConflict(scope, id));
}

function throwIfCanvasNotWritable(id: string, scope: string) {
    if (canvasDeleting.has(saveKey(scope, id))) {
        throw new CanvasBackendSubmitPausedError("画布正在删除，未提交");
    }
    if (canvasSubmitBlocked(id, scope)) {
        throw new CanvasBackendSubmitPausedError();
    }
}

/**
 * 本地是否有服务端尚未确认的编辑。
 *
 * 依次检查三个真实状态的证据，任何一项不成立都按「有未确认编辑」处理，
 * 因为这里判错的代价是覆盖用户正在编辑的内容：
 * 1. HTTP 待提交/正在提交，或上一次提交被拒；
 * 2. 与服务端确认快照的文档内容不同；
 * 3. 没有服务端确认基线时，退回本机已落盘快照；两者都没有则保守判为有编辑。
 */
export function hasUnconfirmedCanvasEdits(id: string) {
    return canvasUnconfirmedReason(readCanvasUnconfirmedState(id)) !== undefined;
}

function readCanvasUnconfirmedState(id: string): CanvasUnconfirmedState {
    const scope = getActiveUserScope();
    const current = openLocalCanvasProject(id) ?? undefined;
    const live = current && getTeamCanvasSession() ? normalizeTeamCanvasProject(current) : current;
    const state: CanvasUnconfirmedState = { live, pending: false, blocked: false, inFlight: false, pendingProjection: false };
    if (!live) return state;
    state.pending = canvasBackendSubmitPending(id, scope);
    if (state.pending) return state;
    state.blocked = canvasSubmitBlocked(id, scope);
    if (state.blocked) return state;
    const journal = peekCanvasOperationJournal(id, scope);
    state.inFlight = Boolean(journal?.inFlight);
    if (state.inFlight) return state;
    state.pendingProjection = Boolean(journal?.pendingProjection);
    if (state.pendingProjection) return state;
    state.confirmed = canvasDocumentBase(id, scope)?.snapshot ?? serverConfirmedCanvasSnapshots.get(saveKey(scope, id));
    if (!state.confirmed) state.durable = canvasDurableSnapshot(scope, id);
    if (getTeamCanvasSession()) {
        if (state.confirmed) state.confirmed = normalizeTeamCanvasProject(state.confirmed);
        if (state.durable) state.durable = normalizeTeamCanvasProject(state.durable);
    }
    return state;
}

export function getUnconfirmedCanvasDiagnostic(id: string) {
    return canvasUnconfirmedDiagnostic(readCanvasUnconfirmedState(id));
}

function applyLiveCanvasProject(id: string, project: CanvasProject, allowInsert: boolean) {
    traceCanvasGraph("repository.applyLive", { previous: openLocalCanvasProject(id), project });
    useCanvasStore.setState((state) => {
        const exists = state.projects.some((item) => item.id === id);
        if (!exists && !allowInsert) return state;
        return {
            projects: exists
                ? state.projects.map((item) => item.id === id ? project : item)
                : [...state.projects, project],
        };
    });
}

function alignLiveAfterConfirmedRemote(input: {
    id: string;
    scope: string;
    remote: CanvasProject;
    base: CanvasProject | null;
    hadLive: boolean;
    onApplied?: (project: CanvasProject, previous: CanvasProject | undefined) => void;
}): CanvasProject | undefined {
    if (canvasDeleting.has(saveKey(input.scope, input.id))) return undefined;
    let live = openLocalCanvasProject(input.id);
    if (getTeamCanvasSession()) {
        input = { ...input, remote: normalizeTeamCanvasProject(input.remote), base: input.base && normalizeTeamCanvasProject(input.base) };
        if (live) {
            const normalized = normalizeTeamCanvasProject(live);
            if (normalized !== live) applyLiveCanvasProject(input.id, normalized, false);
            live = normalized;
        }
    }
    if (!live) {
        if (input.hadLive) return undefined;
        applyLiveCanvasProject(input.id, input.remote, true);
        invokeProjectionListener(input.onApplied, input.remote, undefined);
        return input.remote;
    }
    if (sameCanvasDocument(live, input.remote) || (input.base && sameCanvasDocument(live, input.base))) {
        const decision = applyExternalCanvasRevision(input.remote, {
            scope: input.scope,
            hasUnsyncedEdits: false,
            onApplied: (project, previous) => {
                resumeCanvasBackendSubmit(input.id, input.scope);
                invokeProjectionListener(input.onApplied, project, previous);
            },
        });
        return decision.kind === "apply" ? decision.project : live;
    }
    if (!input.base) {
        pauseForExternalCandidate(input.id, input.remote, input.scope);
        return live;
    }
    const settled = settleInFlightGenerationOverlay({ base: input.base, local: live, remote: input.remote });
    const rebased = rebaseCanvasDocumentThreeWay({ base: input.base, local: settled, remote: input.remote });
    applyLiveCanvasProject(input.id, rebased.project, false);
    // Clear before notifying: the editor may hold this revision from inside the
    // listener when its own unsaved edits conflict, and that hold must survive.
    if (!rebased.conflict) {
        clearCanvasExternalRevisionConflict(input.scope, input.id);
        resumeCanvasBackendSubmit(input.id, input.scope);
    }
    invokeProjectionListener(input.onApplied, rebased.project, live);
    if (rebased.conflict) pauseForExternalCandidate(input.id, input.remote, input.scope);
    return rebased.project;
}

async function persistProjectedCanvas(id: string, scope: string, identity: string | undefined, options: { throwOnFailure: boolean; assertCurrent?: () => void }) {
    options.assertCurrent?.();
    if (!identity || !openLocalCanvasProject(id)) return;
    try {
        await projectionStoreFlush();
        options.assertCurrent?.();
        await clearCanvasPendingProjection(id, scope, identity);
        options.assertCurrent?.();
    } catch (error) {
        options.assertCurrent?.();
        if (error instanceof CanvasProjectionError) throw error;
        if (!options.throwOnFailure) return;
        throw incompleteCanvasProjection(id, scope, identity, error);
    }
}

async function replayPendingCanvasProjection(id: string, scope: string, options: { throwOnFailure: boolean; assertCurrent?: () => void } = { throwOnFailure: false }) {
    options.assertCurrent?.();
    const journal = peekCanvasOperationJournal(id, scope) ?? await loadCanvasOperationJournal(id, scope);
    options.assertCurrent?.();
    const pending = journal.pendingProjection;
    if (!pending) return openLocalCanvasProject(id) ?? undefined;
    if (canvasDeleting.has(saveKey(scope, id))) return undefined;
    const live = openLocalCanvasProject(id);
    if (!live) return undefined;
    alignLiveAfterConfirmedRemote({
        id,
        scope,
        remote: pending.remote,
        base: pending.base,
        hadLive: true,
    });
    await persistProjectedCanvas(id, scope, pending.identity, options);
    options.assertCurrent?.();
    return openLocalCanvasProject(id) ?? undefined;
}

function pauseForExternalCandidate(id: string, remote: CanvasProject, scope: string) {
    applyExternalCanvasRevision(remote, { hasUnsyncedEdits: true, scope });
    pauseCanvasBackendSubmit(id, scope);
}

/**
 * 编辑器里的未保存编辑与刚投影的外部内容冲突时调用：编辑器保留本地内容，
 * 服务端内容留作候选（顶栏出现「使用最新版本」），并暂停自动提交，
 * 避免下一次自动保存把旧画面写回服务端。
 */
export function holdExternalCanvasRevisionForEditor(project: CanvasProject, scope = getActiveUserScope()) {
    const confirmed = canvasDocumentBase(project.id, scope);
    const candidate = confirmed && confirmed.revision >= (project.revision ?? 0) ? confirmed.snapshot : project;
    pauseForExternalCandidate(project.id, candidate, scope);
}

/**
 * 在投影锁内把一份更新的服务端文档并进本地。调用方必须已持有该画布的投影锁。
 *
 * - 不比已确认版本新：忽略（读取可能早于本机提交回执）。
 * - 已处于冲突暂停：只更新候选，等用户决定。
 * - 日记里有结果未知的在途提交：先不合并，必须用原 operationId 重放拿到真实回执。
 * - 本地和服务端改的是不同字段：按已确认基线三路合并，两边都保留；本地改动仍算未确认，
 *   由下一次提交带着新的 expectedRevision 写回。
 * - 同一字段两边都改过，或没有可用基线：本地内容和日记都不动，服务端文档留作候选并暂停自动提交。
 */
async function reconcileRemoteCanvasUnlocked(input: {
    id: string;
    remote: CanvasProject;
    hadLive: boolean;
    onApplied?: (project: CanvasProject, previous: CanvasProject | undefined) => void;
    assertCurrent?: () => void;
}): Promise<RemoteReconcileOutcome> {
    input.assertCurrent?.();
    const { id, remote } = input;
    const scope = getActiveUserScope();
    if (canvasDeleting.has(saveKey(scope, id))) return { kind: "skipped" };
    const journal = peekCanvasOperationJournal(id, scope);
    if (journal?.confirmedSnapshot && typeof remote.revision === "number" && remote.revision <= journal.confirmedRevision) return { kind: "stale" };
    if (canvasSubmitBlocked(id, scope)) {
        pauseForExternalCandidate(id, remote, scope);
        return { kind: "held" };
    }
    if (journal?.inFlight) return { kind: "deferred" };
    const base = journal?.pendingProjection?.base
        ?? journal?.confirmedSnapshot
        ?? canvasDocumentBase(id, scope)?.snapshot
        ?? null;
    const live = openLocalCanvasProject(id);
    if (live && remoteRebaseConflicts(base, live, remote)) {
        pauseForExternalCandidate(id, remote, scope);
        return { kind: "held" };
    }
    let confirmed;
    try {
        confirmed = await confirmRemoteDocument(remote, scope, input.assertCurrent);
    } catch {
        input.assertCurrent?.();
        return { kind: "skipped" };
    }
    input.assertCurrent?.();
    if ((remote.revision ?? 0) < confirmed.confirmedRevision) return { kind: "stale" };
    if (input.hadLive && !openLocalCanvasProject(id)) return { kind: "skipped" };
    const project = alignLiveAfterConfirmedRemote({
        id,
        scope,
        remote,
        base,
        hadLive: input.hadLive,
        onApplied: input.onApplied,
    });
    await persistProjectedCanvas(id, scope, confirmed.pendingProjection?.identity, { throwOnFailure: false, assertCurrent: input.assertCurrent });
    input.assertCurrent?.();
    // 等待日记写入期间用户可能又改了同一字段：合并时会转成冲突暂停。
    if (canvasSubmitBlocked(id, scope)) return { kind: "held" };
    const current = openLocalCanvasProject(id);
    const confirmedSnapshot = confirmed.confirmedSnapshot ?? remote;
    return { kind: "applied", project, unconfirmed: Boolean(current && !sameCanvasDocument(current, confirmedSnapshot)) };
}

async function applyBackendCanvasRead(
    local: CanvasProject | null | undefined,
    backend: CanvasProject,
    hadLiveAtStart = Boolean(local),
) {
    const scope = getActiveUserScope();
    return withCanvasProjection(scope, backend.id, async () => {
        await replayPendingCanvasProjection(backend.id, scope);
        const liveNow = openLocalCanvasProject(backend.id);
        const currentLocal = liveNow ?? local;
        const hadLive = Boolean(liveNow) || hadLiveAtStart;
        const chosen = selectPreferredCanvasProject(currentLocal, backend, scope);
        traceCanvasGraph("repository.read.select", { local: currentLocal, backend, base: canvasDocumentBase(backend.id, scope)?.snapshot, chosen });
        const journal = peekCanvasOperationJournal(backend.id, scope);
        if (!currentLocal || (!journal?.inFlight && (chosen === backend || sameCanvasDocument(chosen, backend)))) {
            const base = journal?.pendingProjection?.base
                ?? journal?.confirmedSnapshot
                ?? canvasDocumentBase(backend.id, scope)?.snapshot
                ?? null;
            let confirmed;
            try {
                confirmed = await confirmRemoteDocument(backend, scope);
            } catch {
                return openLocalCanvasProject(backend.id) ?? currentLocal ?? backend;
            }
            if ((backend.revision ?? 0) < confirmed.confirmedRevision) {
                return openLocalCanvasProject(backend.id) ?? currentLocal ?? backend;
            }
            const aligned = alignLiveAfterConfirmedRemote({
                id: backend.id,
                scope,
                remote: backend,
                base,
                hadLive,
            });
            await persistProjectedCanvas(backend.id, scope, confirmed.pendingProjection?.identity, { throwOnFailure: false });
            if (hadLive && !openLocalCanvasProject(backend.id)) {
                return openLocalCanvasProject(backend.id) ?? currentLocal ?? backend;
            }
            return aligned ?? openLocalCanvasProject(backend.id) ?? currentLocal ?? backend;
        }
        const recorded = canvasDocumentBase(currentLocal.id, scope);
        const serverMoved = !recorded
            || (backend.revision ?? 0) !== recorded.revision
            || !sameCanvasDocument(backend, recorded.snapshot);
        if (serverMoved) {
            // 本地有未确认编辑而服务端也变了：能三路合并就两边都保留，真冲突才留候选并暂停。
            const outcome = await reconcileRemoteCanvasUnlocked({ id: backend.id, remote: backend, hadLive });
            if (outcome.kind === "applied") return outcome.project ?? openLocalCanvasProject(backend.id) ?? currentLocal;
        }
        const unsettled = openLocalCanvasProject(backend.id) ?? currentLocal;
        const settled = settleInFlightGenerationOverlay({
            base: canvasDocumentBase(backend.id, scope)?.snapshot ?? backend,
            local: unsettled,
            remote: backend,
        });
        if (settled !== unsettled) applyLiveCanvasProject(backend.id, settled, false);
        return settled;
    });
}

/**
 * Local workspace persistence boundary.
 *
 * Desktop ongoing saves commit through the operations registry. IndexedDB is
 * the offline cache, so a stopped backend never prevents opening a project.
 */
export function beginLocalCanvasProject(title: string, projectId?: string, initialContent?: LocalCanvasContent, workspaceProjectId?: string) {
    const id = useCanvasStore.getState().createProject(title, projectId, workspaceProjectId);
    if (initialContent) useCanvasStore.getState().updateProject(id, initialContent);
    // The in-memory project is already usable. Do not make navigation depend
    // on an IndexedDB/localForage flush completing successfully; the store
    // keeps its pending write queue and will retry it on the next flush.
    // Desktop restarts hydrate from the co-packaged Go repository. Creating a
    // project only in IndexedDB leaves the runtime returning 404 and allows its
    // detached-resource cleanup to delete media that the canvas still uses.
    const saved = syncLocalCanvasProject(id);
    // IndexedDB is an offline cache, not the desktop source of truth. A stuck
    // WebKit storage transaction must never block navigation after the Go
    // repository has durably accepted the project.
    void flushCanvasStorePersistence().catch((error) => {
        console.error("画布本地缓存写入失败，已保存到桌面数据库", { id, error });
    });
    return { id, saved };
}

export async function createLocalCanvasProject(title: string, projectId?: string, initialContent?: LocalCanvasContent, workspaceProjectId?: string) {
    const { id, saved } = beginLocalCanvasProject(title, projectId, initialContent, workspaceProjectId);
    await saved;
    return { id };
}

function syncLocalCanvasProject(id: string): Promise<void> {
    return backendSaveQueue.sync(id);
}

async function applyAcceptedCanvasSave(id: string, submitted: CanvasProject, saved: CanvasSaveSummary, owner: CanvasSaveOwner, ackOperationId?: string) {
    const assertCurrent = () => assertCanvasSaveOwner(owner, id);
    assertCurrent();
    const scope = owner.team ? owner.scope : getActiveUserScope();
    const confirmed = saved.revision != null ? { ...submitted, revision: saved.revision, updatedAt: saved.updatedAt ?? submitted.updatedAt } : submitted;
    const previous = canvasDocumentBase(id, scope)?.snapshot;
    const pendingExternal = canvasExternalRevisionConflict(scope, id);
    const journal = await recordConfirmedCanvasCommit(confirmed, scope, ackOperationId ? { ackOperationId } : {});
    assertCurrent();
    recordServerConfirmedCanvas(journal.confirmedSnapshot ?? confirmed, scope);
    if (!owner.team && (!previous || previous.title !== confirmed.title || previous.canvasTitle !== confirmed.canvasTitle ||
        previous.folderId !== confirmed.folderId || previous.workspaceProjectId !== confirmed.workspaceProjectId || previous.projectId !== confirmed.projectId)) {
        invalidateCanvasDirectory();
    }
    useCanvasStore.setState((state) => ({
        projects: state.projects.map((current) => current.id === id
            ? {
                ...current,
                revision: saved.revision == null ? current.revision : Math.max(current.revision ?? 0, saved.revision),
                ...(current.updatedAt === submitted.updatedAt ? { updatedAt: saved.updatedAt } : {}),
            }
            : current),
    }));
    if (!pendingExternal && !canvasExternalRevisionConflict(scope, id)) {
        resumeCanvasBackendSubmit(id, scope);
    }
    const pending = journal.pendingProjection;
    if (pending) {
        const savedRevision = saved.revision ?? confirmed.revision ?? 0;
        if (pending.revision > savedRevision) return;
        await persistProjectedCanvas(id, scope, pending.identity, { throwOnFailure: true, assertCurrent });
        assertCurrent();
        return;
    }
    assertCurrent();
    void flushCanvasStorePersistence().catch((error) => {
        console.error("画布本地缓存写入失败，已保存到桌面数据库", { id, error });
    });
}

async function putCanvasProjectToBackend(id: string, project: CanvasProject, endpoint: string, projectForSave: CanvasProject) {
    try {
        const response = await http.put<{ project: CanvasSaveSummary }>(
            endpoint,
            { project: projectForSave },
            {},
        );
        if (!response.project || response.project.id !== id) throw new Error("画布保存回执无效，修改仍保留在本地，请重试");
        return response.project;
    } catch (error) {
        await handleRejectedCanvasBackendSave(id, project, error, getActiveUserScope());
        throw error;
    }
}

function isInitialCanvasCreate(project: CanvasProject, scope: string) {
    const journal = peekCanvasOperationJournal(project.id, scope);
    if (journal?.confirmedSnapshot || journal?.inFlight) return false;
    return (project.revision ?? 0) === 0;
}

async function commitLiveCanvasDocument(id: string, owner: CanvasSaveOwner) {
    assertCanvasSaveOwner(owner, id);
    const scope = owner.team ? owner.scope : getActiveUserScope();
    return withCanvasProjection(scope, id, () => commitLiveCanvasDocumentUnlocked(id, owner));
}

async function commitLiveCanvasDocumentUnlocked(id: string, owner: CanvasSaveOwner) {
    const assertCurrent = () => assertCanvasSaveOwner(owner, id);
    assertCurrent();
    const scope = owner.team ? owner.scope : getActiveUserScope();
    await replayPendingCanvasProjection(id, scope, { throwOnFailure: true, assertCurrent });
    assertCurrent();
    const journal = await loadCanvasOperationJournal(id, scope, { forSubmission: true });
    assertCurrent();
    // 一次提交过程最多因 revision 过时读取并合并一次服务端最新内容；再被拒就暂停。
    let rebaseAllowed = true;
    let sent = false;
    if (journal.inFlight) {
        const outcome = owner.team && !ownsCanvasSaveOperation(owner, id, journal.inFlight.operationId)
            ? await recoverPriorTeamCanvasCommit(id, journal.inFlight.operationId, journal.inFlight.payload, owner)
            : await sendCanvasDocumentCommit(id, journal.inFlight.operationId, journal.inFlight.payload, owner, rebaseAllowed);
        assertCurrent();
        if (outcome === "rebased") rebaseAllowed = false;
        sent = true;
    }
    if (canvasDeleting.has(saveKey(scope, id)) || canvasSubmitBlocked(id, scope)) {
        const live = openLocalCanvasProject(id);
        const current = peekCanvasOperationJournal(id, scope);
        if (sent && live && current?.confirmedSnapshot && sameCanvasDocument(current.confirmedSnapshot, live) && !current.inFlight) return;
        throw new CanvasBackendSubmitPausedError(canvasDeleting.has(saveKey(scope, id)) ? "画布正在删除，未提交" : "画布有未处理的外部改动，本次未提交");
    }
    const outcome = await queueAndSendLiveCanvasDocument(id, peekCanvasOperationJournal(id, scope)?.confirmedSnapshot ?? null, owner, rebaseAllowed);
    assertCurrent();
    if (outcome !== "rebased") return;
    // 合并干净：带着新的 expectedRevision 重试一次，这次不再允许合并。
    await queueAndSendLiveCanvasDocument(id, peekCanvasOperationJournal(id, scope)?.confirmedSnapshot ?? null, owner, false);
    assertCurrent();
}

async function queueAndSendLiveCanvasDocument(id: string, confirmed: CanvasProject | null, owner: CanvasSaveOwner, rebaseAllowed: boolean): Promise<CanvasCommitOutcome | undefined> {
    const assertCurrent = () => assertCanvasSaveOwner(owner, id);
    assertCurrent();
    const scope = owner.team ? owner.scope : getActiveUserScope();
    const project = openLocalCanvasProject(id);
    if (!project) return undefined;
    const team = owner.team;
    const local = team ? normalizeTeamCanvasProject(project, true) : project;
    const base = team && confirmed ? normalizeTeamCanvasProject(confirmed) : confirmed;
    const settled = base
        ? settleInFlightGenerationOverlay({ base, local, remote: base })
        : local;
    if (settled !== project) applyLiveCanvasProject(id, settled, false);
    if (isInitialCanvasCreate(settled, scope)) {
        if (team) throw new Error("团队画布版本无效，请重新打开画布");
        const saved = await putCanvasProjectToBackend(id, settled, `/canvas-projects/${encodeURIComponent(id)}`, settled);
        assertCurrent();
        if (!saved) return undefined;
        await applyAcceptedCanvasSave(id, settled, saved, owner);
        assertCurrent();
        return "accepted";
    }
    let createdOperationId = "";
    const queued = await updateCanvasOperationJournal(id, scope, (current) => {
        assertCurrent();
        if (current.inFlight) return;
        if (current.confirmedSnapshot && sameCanvasDocument(current.confirmedSnapshot, settled) && !current.inFlight) return;
        const expectedRevision = current.confirmedRevision || settled.revision || 0;
        const operationId = newCanvasCommitOperationId();
        createdOperationId = operationId;
        return {
            ...current,
            inFlight: {
                operationId,
                expectedRevision,
                payload: {
                    canvasId: id,
                    expectedRevision,
                    document: structuredClone(settled),
                    delta: buildCanvasDelta(base, settled, expectedRevision, Boolean(team)),
                },
            },
        };
    });
    assertCurrent();
    if (!queued.inFlight) return undefined;
    if (createdOperationId === queued.inFlight.operationId) rememberCanvasSaveOperation(owner, id, createdOperationId);
    throwIfCanvasNotWritable(id, scope);
    if (owner.team && !ownsCanvasSaveOperation(owner, id, queued.inFlight.operationId)) {
        return recoverPriorTeamCanvasCommit(id, queued.inFlight.operationId, queued.inFlight.payload, owner);
    }
    return sendCanvasDocumentCommit(id, queued.inFlight.operationId, queued.inFlight.payload, owner, rebaseAllowed);
}

type CanvasCommitOutcome = "accepted" | "rebased";

/**
 * 被 revision 过时拒绝后读一次服务端最新文档并尝试三路合并。
 * 只有读到比被拒的 expectedRevision 更新的版本、且合并干净时返回 true，
 * 调用方据此带新的 expectedRevision 重试一次；读到的版本没有前进时重试必然再被拒，直接暂停。
 */
async function rebaseAfterRejectedCanvasCommit(id: string, rejectedRevision: number, owner: CanvasSaveOwner) {
    const assertCurrent = () => assertCanvasSaveOwner(owner, id);
    assertCurrent();
    let remote: CanvasProject;
    try {
        remote = owner.team ? await readTeamCanvasProject(owner.team, id) : await readLocalCanvasProjectFromBackend(id);
    } catch {
        assertCurrent();
        return false;
    }
    assertCurrent();
    if (remote.id !== id || typeof remote.revision !== "number" || remote.revision <= rejectedRevision) return false;
    const outcome = await reconcileRemoteCanvasUnlocked({
        id,
        remote,
        hadLive: true,
        onApplied: notifyCanvasRefresh,
        assertCurrent,
    });
    assertCurrent();
    return outcome.kind === "applied";
}

async function recoverPriorTeamCanvasCommit(
    id: string,
    operationId: string,
    payload: CanvasCommitPayload,
    owner: CanvasSaveOwner,
): Promise<CanvasCommitOutcome> {
    const assertCurrent = () => assertCanvasSaveOwner(owner, id);
    assertCurrent();
    const remote = await readTeamCanvasProject(owner.team!, id);
    assertCurrent();
    if ((remote.revision ?? 0) > payload.expectedRevision && sameCanvasDocument(remote, normalizeTeamCanvasProject(payload.document, true))) {
        await applyAcceptedCanvasSave(id, remote, remote, owner, operationId);
        assertCurrent();
        forgetCanvasSaveOperation(owner, id, operationId);
        return "accepted";
    }
    await preserveCanvasConflictDraft(id, payload.document, owner.scope);
    assertCurrent();
    const message = "之前会话的画布提交结果尚未确认，已暂停自动保存；请核对最新版本和本机草稿。";
    pauseCanvasBackendSubmit(id, owner.scope, message);
    throw new CanvasBackendSubmitPausedError(message);
}

async function sendCanvasDocumentCommit(
    id: string,
    operationId: string,
    payload: CanvasCommitPayload,
    owner: CanvasSaveOwner,
    rebaseAllowed = false,
): Promise<CanvasCommitOutcome> {
    const assertCurrent = () => assertCanvasSaveOwner(owner, id);
    assertCurrent();
    const scope = owner.team ? owner.scope : getActiveUserScope();
    traceCanvasGraph("repository.submit", { document: payload.document, confirmed: canvasDocumentBase(id, scope)?.snapshot });
    try {
        const submitted = owner.team ? normalizeTeamCanvasProject(payload.document, true) : payload.document;
        let saved: CanvasSaveSummary;
        if (owner.team) {
            const document = await commitTeamCanvasProject(owner.team, submitted, payload.expectedRevision, { operationId, delta: payload.delta });
            assertCurrent();
            saved = { id, title: document.title ?? submitted.title, createdAt: submitted.createdAt, updatedAt: (document as Partial<CanvasProject>).updatedAt ?? submitted.updatedAt, revision: document.revision };
        } else {
            const result = await commitCanvasDocument({
                operationId,
                canvasId: payload.canvasId,
                expectedRevision: payload.expectedRevision,
                document: submitted as unknown as Record<string, unknown>,
                delta: payload.delta,
            });
            assertCurrent();
            saved = { id, title: result.result?.title ?? submitted.title, createdAt: submitted.createdAt, updatedAt: result.result?.updatedAt ?? submitted.updatedAt, revision: result.revision || result.result?.revision };
        }
        await applyAcceptedCanvasSave(id, submitted, saved, owner, operationId);
        assertCurrent();
        forgetCanvasSaveOperation(owner, id, operationId);
        return "accepted";
    } catch (error) {
        assertCurrent();
        if (isCanvasRevisionConflict(error)) {
            await updateCanvasOperationJournal(id, scope, (current) => {
                assertCurrent();
                if (current.inFlight?.operationId !== operationId) return;
                return { ...current, inFlight: null };
            });
            assertCurrent();
            forgetCanvasSaveOperation(owner, id, operationId);
            if (rebaseAllowed && await rebaseAfterRejectedCanvasCommit(id, payload.expectedRevision, owner)) return "rebased";
            assertCurrent();
            await handleRejectedCanvasBackendSave(id, payload.document, error, scope);
            assertCurrent();
            throw error;
        }
        if (!shouldKeepCanvasCommitIdentity(error)) {
            await updateCanvasOperationJournal(id, scope, (current) => {
                assertCurrent();
                if (current.inFlight?.operationId !== operationId) return;
                return { ...current, inFlight: null };
            });
            assertCurrent();
            forgetCanvasSaveOperation(owner, id, operationId);
        }
        throw error;
    }
}

function shouldKeepCanvasCommitIdentity(error: unknown) {
    if (error instanceof DOMException && error.name === "AbortError") return true;
    if (!(error instanceof ApiError)) return true;
    if (error.retryable) return true;
    return error.status === undefined && error.code === undefined;
}

export function syncLocalCanvasProjectToBackend(id: string): Promise<void> {
    return syncLocalCanvasProject(id);
}

/**
 * Persist a canvas document patch before the caller reports success.
 * Local desktop hydrates from SQLite, so ongoing saves commit through the
 * operations registry without waiting on IndexedDB. Hosted keeps update plus an awaited flush.
 * Network-unknown keeps the live patch and the same operationId. Stale revision
 * keeps the local draft. Other failures revert patch fields that nobody else changed.
 */
export async function persistCanvasDocument(id: string, patch: CanvasDocumentPersistPatch) {
    const scope = getActiveUserScope();
    const localMode = isLocalWorkspaceMode();
    const previous = useCanvasStore.getState().openProject(id);
    useCanvasStore.getState().updateProject(id, patch);
    const attempted = useCanvasStore.getState().openProject(id);
    try {
        if (localMode) {
            await syncLocalCanvasProject(id);
            return;
        }
        await flushCanvasStorePersistence();
    } catch (error) {
        if (isCanvasSubmitControlError(error)) throw error;
        if (localMode && (shouldKeepCanvasCommitIdentity(error) || isCanvasRevisionConflict(error))) throw error;
        if (previous) {
            await updateCanvasOperationJournal(id, scope, (current) => {
                if (!current.inFlight) return;
                return { ...current, inFlight: null };
            });
            useCanvasStore.setState((state) => ({
                projects: state.projects.map((item) => {
                    if (item.id !== id) return item;
                    const reverted = revertUnchangedCanvasDocumentPatch(item, previous, patch);
                    if (attempted && item.updatedAt === attempted.updatedAt) reverted.updatedAt = previous.updatedAt;
                    return reverted;
                }),
            }));
        }
        throw error;
    }
}

/** Timeline edits live on the canvas document. */
export async function persistCanvasTimeline(id: string, timeline: NonNullable<CanvasProject["timeline"]>) {
    await persistCanvasDocument(id, { timeline });
}

/**
 * 采纳服务端已确认的生成结果。无基线时不静默并集。有已确认快照时按字段三路合并到
 * 当前 live：本地删除与未冲突编辑保留，未改动的服务端字段（含生成媒体）采纳。
 * 这里只更新 store/journal；编辑器节点由 bind 调用方在 isCurrent 时 setNodes(adopted.nodes)，不 notifyCanvasRefresh。
 */
export function adoptServerConfirmedGenerationPatch(rawProject: CanvasProject): Promise<CanvasProject | undefined> {
    const scope = getActiveUserScope();
    return withCanvasProjection(scope, rawProject.id, () => adoptGenerationPatchUnlocked(rawProject, scope));
}

function confirmedBindingBase(id: string, scope: string) {
    if (getTeamCanvasSession() || canvasSubmitBlocked(id, scope)) return;
    const journal = peekCanvasOperationJournal(id, scope);
    if (!journal || journal.inFlight || journal.pendingProjection || !journal.confirmedSnapshot
        || journal.confirmedSnapshot.id !== id || journal.confirmedSnapshot.revision !== journal.confirmedRevision) return;
    return journal.confirmedSnapshot;
}

/** The bind POST changes the same revision as a canvas save. Keep the server
 * mutation, journal projection and visible node update in one queue slot.
 * Media hydration, healing, retries and their pre-save run outside this lock. */
export function withCanvasGenerationBinding(id: string, run: (adopt: typeof adoptServerConfirmedGenerationPatch, baseline: () => CanvasProject | undefined) => Promise<void>) {
    const owner = captureCanvasSaveOwner();
    const check = () => {
        assertCanvasSaveOwner(owner, id);
        if (owner.scope !== getActiveUserScope()) throw new DOMException("Aborted", "AbortError");
    };
    return withCanvasProjection(owner.scope, id, async () => {
        check();
        if (canvasDeleting.has(saveKey(owner.scope, id))) throw new DOMException("Aborted", "AbortError");
        await run((project) => {
            check();
            if (project.id !== id) throw new Error("生成回执与画布不匹配");
            return adoptGenerationPatchUnlocked(project, owner.scope);
        }, () => confirmedBindingBase(id, owner.scope));
    });
}

async function adoptGenerationPatchUnlocked(rawProject: CanvasProject, journalScope: string): Promise<CanvasProject | undefined> {
    const project = normalizeCanvasProjectGraph(rawProject);
    const incomingRevision = typeof project.revision === "number" && Number.isInteger(project.revision) && project.revision >= 0
        ? project.revision
        : -1;
    const journal = await loadCanvasOperationJournal(project.id, journalScope);
    if (canvasDeleting.has(saveKey(journalScope, project.id))) return undefined;
    if (incomingRevision < 0 || incomingRevision < journal.confirmedRevision) {
        return openLocalCanvasProject(project.id) ?? undefined;
    }
    if (incomingRevision === journal.confirmedRevision && journal.confirmedSnapshot && sameCanvasDocument(journal.confirmedSnapshot, project)) {
        if (journal.pendingProjection) {
            return replayPendingCanvasProjection(project.id, journalScope, { throwOnFailure: true });
        }
        const live = openLocalCanvasProject(project.id);
        if (!live) return undefined;
        // 同一份绑定回执也可能晚于编辑器的 loading/error 状态：
        // 版本没变仍须结算同任务结果，不解除已有冲突或覆盖用户编辑。
        const settled = settleInFlightGenerationOverlay({ base: journal.confirmedSnapshot, local: live, remote: project });
        if (settled !== live) {
            applyLiveCanvasProject(project.id, settled, false);
            void flushCanvasStorePersistence().catch((error) => {
                console.error("画布本地缓存写入失败，生成结果已保存到桌面数据库", { id: project.id, error });
            });
        }
        return settled;
    }
    const liveAtStart = openLocalCanvasProject(project.id);
    const existed = Boolean(liveAtStart);
    const base = journal.pendingProjection?.base ?? journal.confirmedSnapshot ?? canvasDocumentBase(project.id, journalScope)?.snapshot ?? null;
    const dirty = Boolean(liveAtStart && (!base || !sameCanvasDocument(base, liveAtStart)));
    if (dirty && !base) {
        pauseForExternalCandidate(project.id, project, journalScope);
        return liveAtStart ?? undefined;
    }
    let confirmed;
    try {
        confirmed = await confirmRemoteDocument(project, journalScope);
    } catch (error) {
        throw incompleteCanvasProjection(project.id, journalScope, journal.pendingProjection?.identity, error);
    }
    if (canvasDeleting.has(saveKey(journalScope, project.id))) return undefined;
    if (incomingRevision < confirmed.confirmedRevision) {
        return openLocalCanvasProject(project.id) ?? undefined;
    }
    const aligned = alignLiveAfterConfirmedRemote({
        id: project.id,
        scope: journalScope,
        remote: project,
        base,
        hadLive: existed,
    });
    if (!openLocalCanvasProject(project.id)) return undefined;
    await persistProjectedCanvas(project.id, journalScope, confirmed.pendingProjection?.identity, { throwOnFailure: true });
    return aligned ?? openLocalCanvasProject(project.id) ?? undefined;
}

export function scheduleLocalCanvasBackendSync(id: string) {
    backendSaveQueue.schedule(id);
}

export function resetLocalCanvasBackendSaveState() {
    invalidateCanvasDirectory();
    backendSaveQueue.reset();
    resetCanvasSaveOperations();
    canvasProjectionLocks.clear();
    canvasDeleting.clear();
    serverConfirmedCanvasSnapshots.clear();
    projectionStoreFlush = () => flushCanvasStorePersistence();
}

export function openLocalCanvasProject(id: string) {
    return useCanvasStore.getState().openProject(id);
}

export const {
    hydrateLocalCanvasProjectsFromBackend,
    openLocalCanvasProjectFromBackend,
    restoreLocalCanvasProjectFromHistory,
    refreshLocalCanvasProjectIfChanged,
} = createWorkspaceCanvasReader({
    withCanvasProjection, applyBackendCanvasRead, replayPendingCanvasProjection, reconcileRemoteCanvasUnlocked,
    projectionStoreFlush: () => projectionStoreFlush(), recordServerConfirmedCanvas, applyLiveCanvasProject,
    isDeleting: (scope, id) => canvasDeleting.has(saveKey(scope, id)),
    scheduleLocalCanvasBackendSync, openLocalCanvasProject, saveKey,
});

/**
 * 用户显式选择以最新内容为准：用冲突时保留的远端候选替换本地文档。
 *
 * 候选本身就是服务端已确认的内容，因此这里只把它落到本地并更新基线，
 * 不再回写一次服务端（回写只会平白推进 revision，甚至在服务端又变化时被拒）。
 * 替换前先把本地内容存成草稿；草稿没存成就不替换。
 * 提交被拒但还没有候选时，先读一次服务端最新内容作为候选。
 */
export async function acceptExternalCanvasRevision(id: string) {
    return withCanvasProjection(getActiveUserScope(), id, () => acceptExternalCanvasRevisionUnlocked(id));
}

async function acceptExternalCanvasRevisionUnlocked(id: string) {
    const scope = getActiveUserScope();
    if (!canvasExternalRevisionConflict(scope, id) && canvasBackendSubmitPaused(id, scope) && openLocalCanvasProject(id)) {
        const remote = await readLocalCanvasProjectFromBackend(id);
        if (remote.id === id && openLocalCanvasProject(id)) applyExternalCanvasRevision(remote, { hasUnsyncedEdits: true, scope });
    }
    const conflict = canvasExternalRevisionConflict(scope, id);
    if (!conflict) return undefined;
    const candidate = conflict.candidate;
    const live = openLocalCanvasProject(id);
    if (live && !sameCanvasDocument(live, candidate)) {
        await preserveCanvasConflictDraft(id, live, scope, { required: true });
    }
    const journal = await recordConfirmedCanvasCommit(candidate, scope, { unflushedProjection: true });
    await updateCanvasOperationJournal(id, scope, (current) => {
        if (!current.inFlight) return;
        return { ...current, inFlight: null };
    });
    recordServerConfirmedCanvas(journal.confirmedSnapshot ?? candidate, scope);
    const decision = acceptCanvasExternalRevisionCandidate(id, {
        scope,
        onApplied: (project) => {
            notifyCanvasRefresh(project, undefined);
        },
    });
    if (!decision || decision.kind !== "apply") return undefined;
    resumeCanvasBackendSubmit(id, scope);
    await persistProjectedCanvas(id, scope, journal.pendingProjection?.identity, { throwOnFailure: false });
    return decision.project;
}

/** 该画布是否存在被本地编辑挡住的外部改动。 */
export function pendingExternalCanvasRevision(id: string) {
    return canvasExternalRevisionConflict(getActiveUserScope(), id);
}

export async function flushLocalWorkspace() {
    await flushCanvasStorePersistence();
}

export async function flushLocalCanvasBackendSaves(): Promise<void> {
    await backendSaveQueue.flush();
}

async function waitForCanvasBackendIdle(id: string, scope: string) {
    await backendSaveQueue.waitForIdle(id, scope);
}

export async function deleteLocalCanvasProjects(ids: readonly string[]) {
    const scope = getActiveUserScope();
    const selected = [...new Set(ids)];
    // A directory card alone cannot restore a project from the recycle bin.
    for (const id of selected) {
        if (!openLocalCanvasProject(id) && !await openLocalCanvasProjectFromBackend(id)) throw new Error("无法完整读取待删除画布，已停止删除");
        if (scope !== getActiveUserScope()) throw new DOMException("Aborted", "AbortError");
    }
    for (const id of selected) canvasDeleting.add(saveKey(scope, id));
    try {
        await Promise.all(selected.map((id) => waitForCanvasBackendIdle(id, scope)));
        if (scope !== getActiveUserScope()) throw new DOMException("Aborted", "AbortError");
        const snapshots: CanvasProject[] = [];
        for (const id of selected) {
            const journal = await loadCanvasOperationJournal(id, scope, { forSubmission: true });
            const snapshot = useCanvasStore.getState().openProject(id);
            if (!snapshot || canvasSubmitBlocked(id, scope) || journal.inFlight || journal.pendingProjection
                || journal.confirmedRevision > (snapshot.revision ?? 0)) throw new Error("画布有待核对的改动，请刷新后再删除");
            snapshots.push(snapshot);
        }
        const deleted: string[] = [];
        const failures: unknown[] = [];
        for (const snapshot of snapshots) {
            const id = snapshot.id;
            try {
                await http.delete(`/canvas-projects/${encodeURIComponent(id)}`, {
                    params: { expectedRevision: snapshot.revision ?? 0 },
                });
                await clearCanvasOperationJournal(id, scope);
                clearCanvasDocumentBase(id, scope);
                serverConfirmedCanvasSnapshots.delete(saveKey(scope, id));
                clearCanvasBackendSaveProgress(id, scope);
                deleted.push(id);
            } catch (error) {
                console.error("画布后端删除失败", { id, error });
                failures.push(error);
                if (!useCanvasStore.getState().openProject(id)) {
                    useCanvasStore.getState().restoreProject(snapshot);
                }
            }
        }
        if (deleted.length) {
            invalidateCanvasDirectory();
            useCanvasStore.getState().deleteProjects(deleted);
            const removed = snapshots.filter((item) => deleted.includes(item.id));
            if (removed.length) useCanvasHistoryStore.getState().recordDeletedProjects(removed);
            await flushCanvasStorePersistence().catch((error) => {
                console.error("画布本地缓存写入失败，已从桌面数据库删除", { ids: deleted, error });
            });
        }
        if (failures.length) throw failures[0];
        return snapshots.filter((item) => deleted.includes(item.id));
    } finally {
        for (const id of selected) canvasDeleting.delete(saveKey(scope, id));
    }
}
