import { canonicalize } from "json-canonicalize";

import { NODE_DEFAULT_SIZE } from "@/constant/canvas";
import { createClientId } from "@/lib/client-id";
import { isEmbeddedRuntime } from "@/lib/embedded-runtime";
import { localForageStorageForScope } from "@/lib/localforage-storage";
import { sameCanvasDocument } from "@/lib/canvas/canvas-content";
import { acquireTeamDrawingExportGuard, type TeamDrawingExportGuard } from "@/lib/canvas/canvas-drawing-guard";
import { FOLDER_COLLAPSED_HEIGHT, FOLDER_COLLAPSED_WIDTH, FRAME_COLLAPSED_HEIGHT, FRAME_COLLAPSED_WIDTH, isCanvasFolderNode, isFrameNode } from "@/lib/canvas/canvas-frame";
import { canvasNodeUpdatedAt, normalizeCanvasNodeTimestamps } from "@/lib/canvas/canvas-node-timestamps";
import { normalizeCanvasMediaNodeSemanticsList } from "@/lib/canvas/canvas-node-semantics";
import { getActiveUserScope, onStorageNamespaceChange } from "@/lib/user-scope";
import { ApiError, http } from "@/services/api/request";
import { teamCanvas, teamCanvases, type TeamCanvas } from "@/services/api/team-member";
import { loadCanvasOperationJournal } from "@/services/canvas-operation-journal";
import { hasUnconfirmedCanvasEdits } from "@/services/local-workspace-repository";
import { normalizeTeamCanvasProject } from "@/services/team-canvas-document";
import { acknowledgeDrawingCopyIntent, duplicateCanvasWithDrawings, hasCanvasDrawings, readDrawingCopyIntent, verifyDrawingCopyIntent } from "@/services/team-canvas-drawing-copy";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import { canvasDocumentBase, flushCanvasStorePersistence, useCanvasStore, type CanvasProject } from "@/stores/canvas/use-canvas-store";
import { CanvasNodeType, type CanvasAssistantSession, type CanvasNodeData } from "@/types/canvas";

export type TeamCanvasMenuItem = { id: string; title: string };
export type TeamCanvasEditorAccess = {
    save: () => Promise<boolean>;
    readLive: () => Pick<CanvasProject, "nodes" | "connections" | "chatSessions" | "activeChatId">;
};

type CopyIntent = { version: 1; scope: string; sourceId: string; document: Record<string, unknown> };
type OperationGuard = { signal: AbortSignal; check: () => void; close: () => void };

const copyRequests = new WeakMap<TeamCanvasSession, Map<string, Promise<string>>>();
const copyTails = new Map<string, Promise<unknown>>();

function guardSession(session: TeamCanvasSession, signal?: AbortSignal): OperationGuard {
    requireCurrentTeamCanvasSession(session);
    signal?.throwIfAborted();
    const scope = getActiveUserScope();
    const expected = isEmbeddedRuntime() ? `embedded-workspace-v1:${session.scope}` : session.scope;
    if (scope !== expected) throw new Error("团队画布作用域不匹配，请重新打开画布");
    let switched = false;
    const controller = new AbortController();
    const close = onStorageNamespaceChange(() => { switched = true; controller.abort(); });
    const combined = signal ? AbortSignal.any([signal, controller.signal]) : controller.signal;
    const check = () => {
        if (switched || getActiveUserScope() !== scope) throw new Error("团队画布作用域已切换，请重新打开画布");
        requireCurrentTeamCanvasSession(session);
        combined.throwIfAborted();
    };
    return { signal: combined, check, close };
}

function teamProject(value: unknown, id: string): CanvasProject {
    if (!value || typeof value !== "object") throw new Error("团队画布回执无效");
    const project = value as Partial<CanvasProject>;
    if (project.id !== id || typeof project.title !== "string" || !Number.isSafeInteger(project.revision) || (project.revision ?? 0) < 1 || !Array.isArray(project.nodes) || !Array.isArray(project.connections)) {
        throw new Error("团队画布回执无效");
    }
    const nodeIds = new Set<string>();
    for (const node of project.nodes) {
        if (!node || typeof node.id !== "string" || !node.id || nodeIds.has(node.id) || typeof node.type !== "string" || (node.metadata != null && (typeof node.metadata !== "object" || Array.isArray(node.metadata)))) throw new Error("团队画布内容无效，无法安全复制");
        nodeIds.add(node.id);
    }
    const edgeIds = new Set<string>();
    for (const edge of project.connections) {
        if (!edge || typeof edge.id !== "string" || !edge.id || edgeIds.has(edge.id) || !nodeIds.has(edge.fromNodeId) || !nodeIds.has(edge.toNodeId)) throw new Error("团队画布内容无效，无法安全复制");
        edgeIds.add(edge.id);
    }
    return normalizeTeamCanvasProject(project as CanvasProject, true);
}

function viewerFrameViewMatches(original: CanvasNodeData, live: CanvasNodeData) {
    if (!isFrameNode(original)) return false;
    let candidate = original;
    for (let step = 0; step < 3; step += 1) {
        if (canonicalize({ ...candidate, updatedAt: undefined }) === canonicalize({ ...live, updatedAt: undefined })) return true;
        if (candidate.metadata?.folder?.assetFolderId || (isCanvasFolderNode(candidate) && candidate.metadata?.frame?.collapsed)) break;
        const frame = candidate.metadata?.frame;
        if (frame?.collapsed) {
            const width = frame.expandedWidth || NODE_DEFAULT_SIZE[CanvasNodeType.Frame].width;
            const height = frame.expandedHeight || NODE_DEFAULT_SIZE[CanvasNodeType.Frame].height;
            candidate = { ...candidate, width, height, metadata: { ...candidate.metadata, frame: { collapsed: false, expandedWidth: width, expandedHeight: height } } };
        } else {
            candidate = {
                ...candidate,
                width: isCanvasFolderNode(candidate) ? FOLDER_COLLAPSED_WIDTH : FRAME_COLLAPSED_WIDTH,
                height: isCanvasFolderNode(candidate) ? FOLDER_COLLAPSED_HEIGHT : FRAME_COLLAPSED_HEIGHT,
                metadata: { ...candidate.metadata, frame: { collapsed: true, expandedWidth: candidate.width, expandedHeight: candidate.height } },
            };
        }
    }
    return false;
}

export function teamCanvasLiveMatchesSaved(saved: CanvasProject, live: CanvasProject, viewer: boolean) {
    if (saved.nodes.length !== live.nodes.length) return false;
    const opened = normalizeCanvasMediaNodeSemanticsList(normalizeCanvasNodeTimestamps(saved.nodes, { createdAt: saved.createdAt, updatedAt: saved.updatedAt }));
    const nodes = live.nodes.map((node, index) => {
        const original = saved.nodes[index];
        if (original.id !== node.id) return node;
        let normalized = opened[index];
        // Old nodes inherit the document's time when opened. Saving just its title
        // advances the document clock, while the already-open node keeps its fallback.
        if (node.updatedAt && node.updatedAt !== normalized.updatedAt && !canvasNodeUpdatedAt(original)) {
            const time = Date.parse(node.updatedAt);
            if (time >= Date.parse(saved.createdAt) && time <= Date.parse(saved.updatedAt)) {
                normalized = { ...normalized, updatedAt: node.updatedAt };
            }
        }
        if (canonicalize(normalized) === canonicalize(node) || (viewer && viewerFrameViewMatches(normalized, node))) return original;
        return node;
    });
    return sameCanvasDocument(saved, { ...live, nodes });
}

function confirmedCurrent(session: TeamCanvasSession, access: TeamCanvasEditorAccess): CanvasProject {
    const scope = getActiveUserScope();
    const local = useCanvasStore.getState().openProject(session.canvasId);
    const base = canvasDocumentBase(session.canvasId, scope);
    if (!local || !base || hasUnconfirmedCanvasEdits(session.canvasId)) throw new Error("画布仍有未保存内容或冲突，请先处理后重试");
    const normalized = normalizeTeamCanvasProject(local, true);
    const live = normalizeTeamCanvasProject({ ...local, ...access.readLive() }, true);
    const liveMatches = sameCanvasDocument(normalized, live) || teamCanvasLiveMatchesSaved(normalized, live, session.auth.member.role === "viewer");
    if (!sameCanvasDocument(normalized, normalizeTeamCanvasProject(base.snapshot, true)) || !liveMatches) {
        throw new Error("画布内容在保存期间发生变化，请再次保存后重试");
    }
    return normalized;
}

async function saveCurrent(session: TeamCanvasSession, access: TeamCanvasEditorAccess, guard: OperationGuard) {
    guard.check();
    if (session.auth.member.role === "viewer") {
        await loadCanvasOperationJournal(session.canvasId, getActiveUserScope());
        guard.check();
        await flushCanvasStorePersistence();
    } else if (!await access.save()) throw new Error("画布保存未完成，请处理保存错误或冲突后重试");
    guard.check();
    return confirmedCurrent(session, access);
}

export async function confirmTeamCanvasSaved(session: TeamCanvasSession, access: TeamCanvasEditorAccess, signal?: AbortSignal): Promise<void> {
    const guard = guardSession(session, signal);
    try {
        await saveCurrent(session, access, guard);
    } finally {
        guard.close();
    }
}

export async function listTeamCanvasProjects(session: TeamCanvasSession, signal?: AbortSignal): Promise<TeamCanvasMenuItem[]> {
    const guard = guardSession(session, signal);
    try {
        const result = await teamCanvases(session.auth.session, guard.signal);
        guard.check();
        if (!Array.isArray(result)) throw new Error("团队画布列表无效");
        const ids = new Set<string>();
        return result.map((canvas) => {
            if (!canvas || typeof canvas.id !== "string" || !canvas.id.trim() || ids.has(canvas.id) || (canvas.title !== undefined && typeof canvas.title !== "string")) throw new Error("团队画布列表无效");
            ids.add(canvas.id);
            return { id: canvas.id, title: canvas.title?.trim() || "未命名画布" };
        });
    } catch (error) {
        guard.check();
        throw error;
    } finally {
        guard.close();
    }
}

export async function renameTeamCanvasProject(session: TeamCanvasSession, targetId: string, title: string, access: TeamCanvasEditorAccess, signal?: AbortSignal): Promise<void> {
    const guard = guardSession(session, signal);
    try {
        const name = title.trim();
        if (session.auth.member.role === "viewer") throw new ApiError("查看成员不能重命名画布", { status: 403 });
        if (!targetId || targetId.trim() !== targetId || targetId === session.canvasId || !name) throw new Error("画布名称或目标无效");
        await saveCurrent(session, access, guard);
        const journal = await loadCanvasOperationJournal(targetId, getActiveUserScope());
        guard.check();
        if (journal.inFlight || journal.pendingProjection || hasUnconfirmedCanvasEdits(targetId)) throw new Error("目标画布有未处理的本地草稿或冲突，请先打开并保存");
        const target = await teamCanvas(session.auth.session, targetId, guard.signal);
        guard.check();
        if (!target || target.id !== targetId || !Number.isSafeInteger(target.revision) || (target.revision ?? 0) < 1) throw new Error("目标画布版本无效，请刷新后重试");
        if (target.title === name) return;
        confirmedCurrent(session, access);
        let saved: { document: { id: string; title?: string; revision?: number } };
        try {
            saved = await http.put<{ document: { id: string; title?: string; revision?: number } }>(`/team/canvases/${encodeURIComponent(targetId)}`, { revision: target.revision, document: { title: name } }, {
                headers: { Authorization: `Bearer ${session.auth.session}` }, signal: guard.signal,
            });
        } catch (error) {
            guard.check();
            if (error instanceof ApiError && error.status && error.status < 500 && error.status !== 408) throw error;
            throw new Error("重命名结果未确认，请刷新画布列表核对");
        }
        guard.check();
        if (saved?.document?.id !== targetId || saved.document.title !== name || !Number.isSafeInteger(saved.document.revision) || (saved.document.revision ?? 0) <= (target.revision ?? 0)) {
            throw new Error("重命名回执无效，请刷新画布列表核对");
        }
    } finally {
        guard.close();
    }
}

export async function switchTeamCanvasProject(session: TeamCanvasSession, targetId: string, access: TeamCanvasEditorAccess, open: (id: string, document: TeamCanvas) => void, signal?: AbortSignal): Promise<void> {
    const guard = guardSession(session, signal);
    try {
        if (!targetId || targetId.trim() !== targetId) throw new Error("目标画布无效");
        if (targetId === session.canvasId) return;
        await saveCurrent(session, access, guard);
        const document = await teamCanvas(session.auth.session, targetId, guard.signal);
        teamProject(document, targetId);
        guard.check();
        confirmedCurrent(session, access);
        guard.check();
        open(targetId, document);
    } catch (error) {
        guard.check();
        throw error;
    } finally {
        guard.close();
    }
}

function assertNoUnknownRuntime(value: unknown, path: string[] = []): void {
    if (!value || typeof value !== "object") return;
    if (Array.isArray(value)) {
        value.forEach((item) => assertNoUnknownRuntime(item, path));
        return;
    }
    for (const [key, child] of Object.entries(value)) {
        const staticWorkflowOperation = key === "operationId" && path.join(".") === "nodes.metadata.reusableWorkflow.definition.nodes";
        if (child !== undefined && child !== null && !staticWorkflowOperation && /^(?:tasks?|.*taskid|taskstatus|clientoperationid|taskclientoperation.*|operationid|conversationid|sessionid|charge|charges|chargeid|chargestatus|billing|billingstatus|payment|paymentstatus|reservation|reservedpoints|refund|refundstatus)$/i.test(key)) {
            throw new Error("画布包含无法安全复制的任务或扣费状态，请先处理后重试");
        }
        assertNoUnknownRuntime(child, [...path, key]);
    }
}

function copyNode(node: CanvasNodeData): CanvasNodeData {
    const metadata = node.metadata ? { ...node.metadata } : undefined;
    if (!metadata) return node;
    if (metadata.drawingId || metadata.videoDraftTaskId || metadata.videoEditOperation === "draft_to_final" || metadata.fileUpload || metadata.mediaConversion?.status === "processing") {
        throw new Error("画布包含无法安全复制的绘图、上传或生成引用，请先处理后重试");
    }
    const hadTask = Boolean(metadata.taskId || metadata.taskClientOperationId || metadata.generationSubmissionState || metadata.agentGenerationContinuation);
    for (const key of Object.keys(metadata)) {
        if (/^task/i.test(key) || ["generationSubmissionState", "generationFailure", "generationEffectKeys", "generationBatches", "upscaleBatch", "retryOf", "retryOutcome", "retryInputHash", "attemptGroupId", "agentGenerationContinuation", "sessionId", "processingLabel", "failedPromptFingerprint", "failedInputFingerprint", "lastGenerationRequestFingerprint", "generationPreflightError"].includes(key)) {
            delete (metadata as Record<string, unknown>)[key];
        }
    }
    if (metadata.reusableWorkflow) {
        const workflow = { ...metadata.reusableWorkflow };
        delete workflow.run;
        delete workflow.intent;
        delete workflow.error;
        delete workflow.runApplied;
        metadata.reusableWorkflow = workflow;
    }
    if (metadata.workflowSlot) {
        const slot = { ...metadata.workflowSlot };
        delete slot.status;
        delete slot.error;
        metadata.workflowSlot = slot;
    }
    if (metadata.status === "loading" || (hadTask && metadata.status === "error")) {
        metadata.status = metadata.content || metadata.storageKey ? "success" : "idle";
        delete metadata.errorDetails;
        delete metadata.generationErrorCode;
        delete metadata.generationErrorSummary;
        delete metadata.generationProviderCode;
    }
    return { ...node, metadata };
}

function copySessions(sessions: CanvasAssistantSession[], active: string | null | undefined) {
    const ids = new Map<string, string>();
    const copied = sessions.map((session) => {
        if (!session || typeof session.id !== "string" || !session.id || ids.has(session.id) || !Array.isArray(session.messages)) throw new Error("画布会话内容无效，无法安全复制");
        const id = `team-chat-${createClientId()}`;
        ids.set(session.id, id);
        const next = { ...session, id, messages: session.messages.map((message) => ({ ...message, id: `team-message-${createClientId()}` })) };
        delete next.pendingBackendSession;
        delete next.generationEffectKeys;
        return next;
    });
    if (active && !ids.has(active)) throw new Error("画布会话引用无效，无法安全复制");
    return { sessions: copied, active: active ? ids.get(active)! : null };
}

function buildCopyDocument(source: CanvasProject, id: string): Record<string, unknown> {
    const document = JSON.parse(JSON.stringify(source)) as CanvasProject & Record<string, unknown>;
    document.nodes = document.nodes.map(copyNode);
    const chats = copySessions(document.chatSessions || [], document.activeChatId);
    document.chatSessions = chats.sessions;
    document.activeChatId = chats.active;
    document.id = id;
    document.title = `${source.title.trim() || "未命名画布"} 副本`;
    if (source.canvasTitle) document.canvasTitle = `${source.canvasTitle.trim()} 副本`;
    document.revision = 0;
    document.teamCanvasCopy = { sourceId: source.id, sourceRevision: source.revision, id };
    delete document.projectId;
    delete document.folderId;
    delete document.workspaceProjectId;
    delete document.remoteContentHash;
    delete (document as Partial<CanvasProject>).createdAt;
    delete (document as Partial<CanvasProject>).updatedAt;
    delete (document as Partial<CanvasProject>).viewport;
    assertNoUnknownRuntime(document);
    return document;
}

function intentKey(sourceId: string) {
    return `team-canvas-copy-intent:${sourceId}`;
}

async function readCopyIntent(scope: string, sourceId: string): Promise<CopyIntent | undefined> {
    const raw = await localForageStorageForScope(scope).getItem(intentKey(sourceId));
    if (!raw) return undefined;
    let value: CopyIntent;
    try { value = JSON.parse(raw) as CopyIntent; }
    catch { throw new Error("画布复制记录损坏，请先核对团队画布列表"); }
    const document = value?.document;
    const marker = document?.teamCanvasCopy as { sourceId?: unknown; sourceRevision?: unknown; id?: unknown } | undefined;
    if (!value || typeof value !== "object" || value.version !== 1 || value.scope !== scope || value.sourceId !== sourceId || !document || typeof document.id !== "string" || !document.id.startsWith("team-copy-") || document.id === sourceId || document.revision !== 0 || marker?.id !== document.id || marker.sourceId !== sourceId || !Number.isSafeInteger(marker.sourceRevision) || Number(marker.sourceRevision) < 1 || !Array.isArray(document.nodes) || !Array.isArray(document.connections)) {
        throw new Error("画布复制记录无效，请先核对团队画布列表");
    }
    assertNoUnknownRuntime(document);
    return value;
}

async function verifyCopy(session: TeamCanvasSession, intent: CopyIntent, guard: OperationGuard) {
    const id = intent.document.id as string;
    const received = await teamCanvas(session.auth.session, id, guard.signal);
    guard.check();
    const actual = teamProject(received, id) as CanvasProject & Record<string, unknown>;
    for (const [key, expected] of Object.entries(intent.document)) {
        if (key === "revision") continue;
        if (canonicalize(actual[key]) !== canonicalize(expected)) throw new Error("画布副本与原定快照不一致，请核对后处理");
    }
    return id;
}

async function withCopyLock<T>(scope: string, sourceId: string, signal: AbortSignal, operation: () => Promise<T>): Promise<T> {
    const key = JSON.stringify([scope, sourceId]);
    const previous = copyTails.get(key) ?? Promise.resolve();
    const running = previous.catch(() => undefined).then(() => {
        signal.throwIfAborted();
        if (typeof window === "undefined") return operation();
        if (!navigator.locks) throw new Error("当前浏览器不支持安全复制锁，无法复制画布");
        return navigator.locks.request(`team-canvas-copy:${key}`, { signal }, operation);
    });
    copyTails.set(key, running);
    try { return await running; }
    finally { if (copyTails.get(key) === running) copyTails.delete(key); }
}

async function performCopy(session: TeamCanvasSession, sourceId: string, access: TeamCanvasEditorAccess, signal?: AbortSignal): Promise<string> {
    const guard = guardSession(session, signal);
    const scope = getActiveUserScope();
    let drawingGuard: TeamDrawingExportGuard | undefined;
    try {
        if (session.auth.member.role === "viewer") throw new ApiError("查看成员不能复制画布", { status: 403 });
        if (!sourceId || sourceId.trim() !== sourceId) throw new Error("源画布无效");
        return await withCopyLock(scope, sourceId, guard.signal, async () => {
            guard.check();
            const pendingDrawing = await readDrawingCopyIntent(scope, sourceId);
            guard.check();
            if (pendingDrawing) {
                if (await readCopyIntent(scope, sourceId)) throw new Error("画布存在多个未确认的复制记录，请先核对");
                try { return await verifyDrawingCopyIntent(session, pendingDrawing, guard.signal, guard.check); }
                catch (error) {
                    guard.check();
                    if (error instanceof ApiError && error.status === 401) throw error;
                    if (error instanceof Error && error.message === "绘图复制回执不匹配，请核对原操作") throw error;
                    throw new Error("画布复制结果未确认，请重试核对原操作");
                }
            }
            const current = useCanvasStore.getState().openProject(session.canvasId);
            if (sourceId === session.canvasId && ((current && hasCanvasDrawings(current)) || hasCanvasDrawings(access.readLive()))) {
                drawingGuard = await acquireTeamDrawingExportGuard(session.canvasId, "copy");
                guard.check();
                drawingGuard.assertHeld();
            }
            await saveCurrent(session, access, guard);
            const storage = localForageStorageForScope(scope);
            const pending = await readCopyIntent(scope, sourceId);
            guard.check();
            if (pending) {
                let id: string;
                try { id = await verifyCopy(session, pending, guard); }
                catch (error) {
                    guard.check();
                    if (error instanceof ApiError && error.status === 401) throw error;
                    if (error instanceof Error && error.message === "画布副本与原定快照不一致，请核对后处理") throw error;
                    throw new Error("画布复制结果未确认，请重试核对原副本");
                }
                guard.check();
                return id;
            }
            const journal = await loadCanvasOperationJournal(sourceId, scope);
            guard.check();
            if (journal.inFlight || journal.pendingProjection || hasUnconfirmedCanvasEdits(sourceId)) throw new Error("源画布有未处理的本地草稿或冲突，请先打开并保存");
            const source = teamProject(await teamCanvas(session.auth.session, sourceId, guard.signal), sourceId);
            guard.check();
            const local = useCanvasStore.getState().openProject(sourceId);
            if (local && !sameCanvasDocument(normalizeTeamCanvasProject(local, true), source)) throw new Error("源画布与已保存版本不一致，请先打开并保存");
            confirmedCurrent(session, access);
            if (hasCanvasDrawings(source)) {
                if (sourceId !== session.canvasId) throw new Error("请先打开含绘图的画布，再单独复制");
                drawingGuard ||= await acquireTeamDrawingExportGuard(session.canvasId, "copy");
                guard.check();
                drawingGuard.assertHeld();
                return duplicateCanvasWithDrawings(session, source, scope, drawingGuard, guard.signal, guard.check, () => { guard.check(); drawingGuard!.assertHeld(); confirmedCurrent(session, access); });
            }
            const id = `team-copy-${createClientId()}`;
            const intent: CopyIntent = { version: 1, scope, sourceId, document: buildCopyDocument(source, id) };
            await storage.setItem(intentKey(sourceId), JSON.stringify(intent));
            try {
                guard.check();
                confirmedCurrent(session, access);
            } catch (error) {
                await storage.removeItem(intentKey(sourceId));
                throw error;
            }
            try {
                const receipt = await http.post<{ id: string; revision: number }>("/team/canvases", { document: intent.document }, {
                    headers: { Authorization: `Bearer ${session.auth.session}` }, signal: guard.signal, timeout: 180_000,
                });
                guard.check();
                if (receipt?.id !== id || !Number.isSafeInteger(receipt.revision) || receipt.revision < 1) throw new Error("画布复制回执无效，请重试核对原副本");
            } catch (error) {
                guard.check();
                if (error instanceof ApiError && error.status && error.status < 500 && ![408, 409, 425, 429].includes(error.status)) {
                    await storage.removeItem(intentKey(sourceId));
                    throw error;
                }
                if (error instanceof Error && error.message === "画布复制回执无效，请重试核对原副本") throw error;
            }
            try {
                await verifyCopy(session, intent, guard);
            } catch (error) {
                guard.check();
                if (error instanceof ApiError && error.status === 401) throw error;
                if (error instanceof Error && error.message === "画布副本与原定快照不一致，请核对后处理") throw error;
                throw new Error("画布复制结果未确认，请重试核对原副本");
            }
            guard.check();
            return id;
        });
    } catch (error) {
        guard.check();
        throw error;
    } finally {
        drawingGuard?.release();
        guard.close();
    }
}

export async function acknowledgeTeamCanvasCopy(session: TeamCanvasSession, sourceId: string, id: string, signal?: AbortSignal): Promise<void> {
    const guard = guardSession(session, signal);
    const scope = getActiveUserScope();
    try {
        if (session.auth.member.role === "viewer") throw new ApiError("查看成员不能复制画布", { status: 403 });
        await withCopyLock(scope, sourceId, guard.signal, async () => {
            guard.check();
            const drawingIntent = await readDrawingCopyIntent(scope, sourceId);
            guard.check();
            if (drawingIntent) {
                if (await readCopyIntent(scope, sourceId)) throw new Error("画布存在多个未确认的复制记录，请先核对");
                await acknowledgeDrawingCopyIntent(session, drawingIntent, id, guard.signal, guard.check);
                return;
            }
            const intent = await readCopyIntent(scope, sourceId);
            guard.check();
            if (!intent || intent.document.id !== id) throw new Error("画布复制记录与确认结果不一致");
            await verifyCopy(session, intent, guard);
            guard.check();
            await localForageStorageForScope(scope).removeItem(intentKey(sourceId));
        });
        guard.check();
    } catch (error) {
        guard.check();
        throw error;
    } finally {
        guard.close();
    }
}

export function duplicateTeamCanvasProject(session: TeamCanvasSession, sourceId: string, access: TeamCanvasEditorAccess, signal?: AbortSignal): Promise<string> {
    let requests = copyRequests.get(session);
    if (!requests) { requests = new Map(); copyRequests.set(session, requests); }
    const existing = requests.get(sourceId);
    if (existing) return existing.then((id) => {
        requireCurrentTeamCanvasSession(session);
        signal?.throwIfAborted();
        return id;
    });
    const pending = performCopy(session, sourceId, access, signal).finally(() => {
        if (requests?.get(sourceId) === pending) requests.delete(sourceId);
    });
    requests.set(sourceId, pending);
    return pending;
}
