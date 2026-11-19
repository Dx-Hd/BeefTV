import { createClientId } from "@/lib/client-id";
import { isEmbeddedRuntime } from "@/lib/embedded-runtime";
import { APP_STATE_STORE_NAME, localForageInstance } from "@/lib/localforage-storage";
import { getActiveUserScope, onStorageNamespaceChange } from "@/lib/user-scope";
import { ApiError, http } from "@/services/api/request";
import { hasUnconfirmedCanvasEdits } from "@/services/local-workspace-repository";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import { useCanvasStore } from "@/stores/canvas/use-canvas-store";
import type { TimelineTranscriptionResult } from "@/services/api/timeline-tasks";

type TeamTranscriptionRequest = {
    operationId: string;
    canvasId: string;
    canvasRevision: number;
    nodeId: string;
    resourceId: string;
    language?: string;
    model?: string;
    quoteId?: string;
};

type TranscriptionOwner = { session: TeamCanvasSession; scope: string; epoch: number };

export type TeamCloudTranscriptionQuote = {
    request: TeamTranscriptionRequest;
    points: number;
    pointsPerMinute: number;
    durationMs: number;
    expiresAt: string;
    owner: TranscriptionOwner;
    canvasContent: string;
};

type TeamTranscriptionView = TeamTranscriptionRequest & {
    taskId: string;
    status: "queued" | "running" | "succeeded" | "failed" | "cancelled";
    stage: string;
    progress: number;
    stale: boolean;
    uncertain?: boolean;
    error?: string;
    result?: TimelineTranscriptionResult;
};

type Journal = { request: TeamTranscriptionRequest; state: "pending" | "delivered" | "failed"; previous?: TeamTranscriptionRequest };
export type TeamTranscriptionRecovery = "none" | "pending" | "delivered";
const store = localForageInstance(APP_STATE_STORE_NAME);
const running = new Set<string>();
const writes = new Map<string, Promise<void>>();
let namespaceEpoch = 0;
onStorageNamespaceChange(() => { namespaceEpoch += 1; });

function captureOwner(session: TeamCanvasSession, signal?: AbortSignal): TranscriptionOwner {
    const owner = { session, scope: getActiveUserScope(), epoch: namespaceEpoch };
    assertOwner(owner, signal);
    return owner;
}

function assertOwner(owner: TranscriptionOwner, signal?: AbortSignal) {
    signal?.throwIfAborted();
    requireCurrentTeamCanvasSession(owner.session);
    const expectedScope = isEmbeddedRuntime() ? `embedded-workspace-v1:${owner.session.scope}` : owner.session.scope;
    if (owner.scope !== expectedScope || getActiveUserScope() !== owner.scope || namespaceEpoch !== owner.epoch) throw new DOMException("团队画布作用域已切换", "AbortError");
    if (!owner.session.auth.member.active || !["admin", "editor"].includes(owner.session.auth.member.role)) throw new Error("当前成员没有字幕转写权限");
}

function legacyKeyFor(session: TeamCanvasSession, nodeId: string) {
    return `team-transcription:${encodeURIComponent(session.auth.member.teamId)}:${encodeURIComponent(session.auth.member.id)}:${encodeURIComponent(session.canvasId)}:${encodeURIComponent(nodeId)}`;
}

function keyFor(owner: TranscriptionOwner, nodeId: string) {
    return `${legacyKeyFor(owner.session, nodeId)}:scope:${encodeURIComponent(owner.scope)}`;
}

function validRequest(value: unknown, session: TeamCanvasSession, nodeId: string): value is TeamTranscriptionRequest {
    if (!value || typeof value !== "object") return false;
    const request = value as TeamTranscriptionRequest;
    return request.canvasId === session.canvasId && request.nodeId === nodeId && typeof request.operationId === "string" && Boolean(request.operationId) && request.operationId.length <= 128 && typeof request.resourceId === "string" && Boolean(request.resourceId) && Number.isSafeInteger(request.canvasRevision) && request.canvasRevision > 0 && (request.language === undefined || typeof request.language === "string") && ((request.model === undefined && request.quoteId === undefined) || (typeof request.model === "string" && !!request.model && typeof request.quoteId === "string" && !!request.quoteId));
}

async function readJournal(owner: TranscriptionOwner, nodeId: string, signal?: AbortSignal) {
    const key = keyFor(owner, nodeId);
    await writes.get(key)?.catch(() => undefined);
    assertOwner(owner, signal);
    let journal = await store.getItem<Journal>(key);
    assertOwner(owner, signal);
    if (!journal) {
        const legacy = await store.getItem<Journal>(legacyKeyFor(owner.session, nodeId));
        assertOwner(owner, signal);
        if (legacy && !legacy.request?.model) journal = legacy;
    }
    if (journal && (!validRequest(journal.request, owner.session, nodeId) || !["pending", "delivered", "failed"].includes(journal.state) || (journal.previous !== undefined && !validRequest(journal.previous, owner.session, nodeId)))) throw new Error("转写恢复记录无效，请先核对原任务");
    return journal;
}

async function writeJournal(owner: TranscriptionOwner, nodeId: string, journal: Journal, signal?: AbortSignal) {
    const key = keyFor(owner, nodeId);
    const previous = writes.get(key);
    const pending = (async () => {
        await previous?.catch(() => undefined);
        assertOwner(owner, signal);
        await store.setItem(key, journal);
        assertOwner(owner, signal);
    })();
    writes.set(key, pending);
    try { await pending; }
    finally { if (writes.get(key) === pending) writes.delete(key); }
}

function canvasState(session: TeamCanvasSession, nodeId: string, resourceId: string) {
    const project = useCanvasStore.getState().projects.find((item) => item.id === session.canvasId);
    const node = project?.nodes.find((item) => item.id === nodeId);
    if (!project || !Number.isSafeInteger(project.revision) || !project.revision || !node || (node.type !== "video" && node.type !== "audio") || node.metadata?.storageKey !== `resource:${resourceId}` || hasUnconfirmedCanvasEdits(session.canvasId)) {
        throw new Error("画布或素材尚未保存，请先保存并确认后重试");
    }
    return { revision: project.revision, content: JSON.stringify([project.nodes, project.connections]) };
}

function validateView(view: TeamTranscriptionView, request: TeamTranscriptionRequest) {
    if (!view || !view.taskId || view.operationId !== request.operationId || view.canvasId !== request.canvasId || view.canvasRevision !== request.canvasRevision || view.nodeId !== request.nodeId || view.resourceId !== request.resourceId || !["queued", "running", "succeeded", "failed", "cancelled"].includes(view.status) || typeof view.stale !== "boolean") {
        throw new Error("转写任务回执不一致，请继续核对原任务");
    }
    return view;
}

async function submit(owner: TranscriptionOwner, request: TeamTranscriptionRequest, signal: AbortSignal) {
    assertOwner(owner, signal);
    const cloud = !!request.model;
    const path = cloud ? "cloud-transcriptions" : "transcriptions";
    const body = cloud ? { operationId: request.operationId, canvasId: request.canvasId, quoteId: request.quoteId } : request;
    const view = await http.post<TeamTranscriptionView>(`/team/canvases/${encodeURIComponent(request.canvasId)}/${path}`, body, { headers: { Authorization: `Bearer ${owner.session.auth.session}` }, signal, timeout: 180_000 });
    assertOwner(owner, signal);
    return validateView(view, request);
}

async function read(owner: TranscriptionOwner, request: TeamTranscriptionRequest, signal: AbortSignal) {
    assertOwner(owner, signal);
    const path = request.model ? "cloud-transcriptions" : "transcriptions";
    const view = await http.get<TeamTranscriptionView>(`/team/canvases/${encodeURIComponent(request.canvasId)}/${path}/${encodeURIComponent(request.operationId)}`, { headers: { Authorization: `Bearer ${owner.session.auth.session}` }, signal });
    assertOwner(owner, signal);
    return validateView(view, request);
}

function delay(signal: AbortSignal, ms: number) {
    return new Promise<void>((resolve, reject) => {
        if (signal.aborted) return reject(new DOMException("Aborted", "AbortError"));
        const timer = window.setTimeout(() => { signal.removeEventListener("abort", abort); resolve(); }, ms);
        const abort = () => { window.clearTimeout(timer); reject(new DOMException("Aborted", "AbortError")); };
        signal.addEventListener("abort", abort, { once: true });
    });
}

export async function teamCloudTranscriptionModels(session: TeamCanvasSession, signal: AbortSignal) {
    const owner = captureOwner(session, signal);
    const models = await http.get<Array<{ id: string; displayName: string; pointsPerMinute: number }>>("/team/transcription-models", { headers: { Authorization: `Bearer ${session.auth.session}` }, signal });
    assertOwner(owner, signal);
    if (!Array.isArray(models) || models.some(item => !item.id || !Number.isSafeInteger(item.pointsPerMinute) || item.pointsPerMinute < 1)) throw new Error("团队转写模型列表无效");
    return models;
}

export async function quoteTeamCloudTranscription(session: TeamCanvasSession, nodeId: string, resourceId: string, model: string, signal: AbortSignal): Promise<TeamCloudTranscriptionQuote> {
    const owner = captureOwner(session, signal);
    const initial = canvasState(session, nodeId, resourceId);
    const request: TeamTranscriptionRequest = { operationId: createClientId(), canvasId: session.canvasId, canvasRevision: initial.revision, nodeId, resourceId, model };
    const quote = await http.post<{ quoteId: string; operationId: string; modelId: string; points: number; pointsPerMinute: number; durationMs: number; expiresAt: string }>(`/team/canvases/${encodeURIComponent(session.canvasId)}/transcription-quotes`, request, { headers: { Authorization: `Bearer ${session.auth.session}` }, signal, timeout: 180_000 });
    assertOwner(owner, signal);
    const current = canvasState(session, nodeId, resourceId);
    if (current.revision !== initial.revision || current.content !== initial.content) throw new Error("画布或素材已变化，请重新报价");
    if (!quote.quoteId || quote.operationId !== request.operationId || quote.modelId !== model || !Number.isSafeInteger(quote.points) || quote.points < 1 || !Number.isSafeInteger(quote.pointsPerMinute) || quote.pointsPerMinute < 1 || !Number.isSafeInteger(quote.durationMs) || quote.durationMs < 1 || !quote.expiresAt) throw new Error("云端转写报价无效，请重新报价");
    request.quoteId = quote.quoteId;
    return { request, points: quote.points, pointsPerMinute: quote.pointsPerMinute, durationMs: quote.durationMs, expiresAt: quote.expiresAt, owner, canvasContent: initial.content };
}

export async function teamTranscriptionRecovery(session: TeamCanvasSession, nodeId: string): Promise<TeamTranscriptionRecovery> {
    const owner = captureOwner(session);
    const journal = await readJournal(owner, nodeId);
    return !journal || journal.state === "failed" ? "none" : journal.state;
}

export async function runTeamCanvasTranscription(input: {
    session: TeamCanvasSession;
    nodeId: string;
    resourceId: string;
    signal: AbortSignal;
    startNew?: boolean;
    confirmedCloud?: TeamCloudTranscriptionQuote;
    onProgress: (message: string) => void;
    onResult: (result: TimelineTranscriptionResult) => void;
}) {
    const { session, nodeId, resourceId, signal } = input;
    const owner = captureOwner(session, signal);
    if (input.confirmedCloud) {
        assertOwner(input.confirmedCloud.owner, signal);
        if (input.confirmedCloud.owner.session !== session || input.confirmedCloud.owner.epoch !== owner.epoch || input.confirmedCloud.owner.scope !== owner.scope) throw new DOMException("团队画布作用域已切换", "AbortError");
    }
    const initial = canvasState(session, nodeId, resourceId);
    if (input.confirmedCloud && input.confirmedCloud.canvasContent !== initial.content) throw new Error("画布或素材已变化，请重新报价");
    const key = `${keyFor(owner, nodeId)}:epoch:${owner.epoch}`;
    if (running.has(key)) throw new Error("该节点的转写正在核对中");
    running.add(key);
    try {
        let journal = await readJournal(owner, nodeId, signal);
        let newlyConfirmed = false;
        if (input.confirmedCloud && journal && journal.state !== "failed" && !input.startNew) throw new Error("该节点已有转写记录，请先核对原任务");
        if (input.startNew && journal?.state === "pending") throw new Error("原转写尚未核对完成，请先恢复原任务");
        if (input.startNew && journal?.state === "delivered") {
            const previous = await read(owner, journal.request, signal);
            if (previous.status === "queued" || previous.status === "running") throw new Error("原转写仍在进行，请先核对原任务");
        }
        if (!journal || journal.state === "failed" || input.startNew) {
            const previous = journal?.state === "delivered" ? journal.request : journal?.previous;
            const request = input.confirmedCloud?.request || { operationId: createClientId(), canvasId: session.canvasId, canvasRevision: initial.revision, nodeId, resourceId };
            if (!validRequest(request, session, nodeId) || request.resourceId !== resourceId || request.canvasRevision !== initial.revision) throw new Error("画布或素材已变化，请重新报价");
            journal = { request, state: "pending", ...(previous ? { previous } : {}) };
            await writeJournal(owner, nodeId, journal, signal);
            newlyConfirmed = !!input.confirmedCloud;
        }
        let view: TeamTranscriptionView;
        try {
            view = journal.request.model && !newlyConfirmed ? await read(owner, journal.request, signal) : await submit(owner, journal.request, signal);
        } catch (error) {
            assertOwner(owner, signal);
            if (!journal.request.model && error instanceof ApiError && error.reason === "team_transcription_pending" && validRequest(error.details, session, nodeId)) {
                journal = { request: error.details, state: "pending", ...(journal.previous ? { previous: journal.previous } : {}) };
                await writeJournal(owner, nodeId, journal, signal);
                view = await read(owner, journal.request, signal);
            } else {
                if (journal.request.model && !newlyConfirmed) {
                    if (error instanceof ApiError && error.status === 404) throw new Error("原云端转写尚未确认，请联系工作区所有者核对；未再次提交");
                    throw error;
                }
                if (error instanceof ApiError && (error.status === 400 || error.reason === "team_generation_changed" || error.reason === "team_transcription_pending")) {
                    await writeJournal(owner, nodeId, journal.previous ? { request: journal.previous, state: "delivered" } : { ...journal, state: "failed" }, signal);
                }
                throw error;
            }
        }
        const deadline = Date.now() + 25 * 60_000;
        while (view.status === "queued" || view.status === "running") {
            assertOwner(owner, signal);
            input.onProgress(view.stale ? "画布或素材已变化，正在核对原任务…" : view.stage || "正在转写…");
            if (Date.now() >= deadline) throw new Error("转写仍在进行，请稍后继续核对原任务");
            await delay(signal, 2000);
            view = await read(owner, journal.request, signal);
        }
        if (view.stale || view.status !== "succeeded") {
            if (view.uncertain) throw new Error(view.error || "云端转写结果尚未确认，请联系工作区所有者核对");
            await writeJournal(owner, nodeId, journal.previous ? { request: journal.previous, state: "delivered" } : { ...journal, state: "failed" }, signal);
            throw new Error(view.error || "转写未完成，请检查服务后重试");
        }
        if (!view.result || !Array.isArray(view.result.segments)) throw new Error("转写结果不完整，请继续核对原任务");
        assertOwner(owner, signal);
        const current = canvasState(session, nodeId, resourceId);
        if (journal.request.resourceId !== resourceId || current.revision !== journal.request.canvasRevision || current.revision !== initial.revision || current.content !== initial.content) {
            throw new Error("画布或素材已变化，原转写结果未写入，请核对画布");
        }
        assertOwner(owner, signal);
        input.onResult(view.result);
        await writeJournal(owner, nodeId, { request: journal.request, state: "delivered" }, signal);
    } finally {
        running.delete(key);
    }
}
