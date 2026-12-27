import { isTaskOutcomePhase, isTaskOutcomeRegenerate } from "@/lib/task-outcome";
import { http } from "@/services/api/request";
import type { GenerationTask } from "@/services/api/task-center";
import type { TeamGenerationStatus, TeamSession } from "@/services/api/team-member";
import { requireCurrentTeamCanvasSession, teamCanvasLifetimeSignal, type TeamCanvasSession } from "@/services/team-canvas-session";
import { CanvasNodeType, type CanvasNodeData } from "@/types/canvas";

const PAGE_SIZE = 500;
const BACKOFF = 30_000;
type Receipt = TeamGenerationStatus & { active: boolean; pollAfterMs: number };
type Result = { canvasId: string; canvasRevision: number; items: Receipt[] };
type Entry = { id: string; candidates: Map<string, CanvasNodeData>; proof: string; next: number; version: number; task?: GenerationTask; receipt?: Receipt };
type Scope = Pick<TeamCanvasSession, "auth" | "canvasId">;
type Flight = { promise: Promise<void>; controller: AbortController; users: number };
type StatusCache = {
    graph?: readonly CanvasNodeData[];
    entries: Map<string, Entry>;
    pending: Set<Entry>;
    active: Map<string, GenerationTask>;
    text: Map<string, GenerationTask>;
    flight?: Flight;
    revision: number;
    sequence: number;
};

// 只在当前成员会话中保留由服务端确认的状态，不向本地画布写入任何轮询判定。
const bySession = new WeakMap<TeamCanvasSession, StatusCache>();
const observers = new WeakMap<TeamCanvasSession, Set<() => void>>();

export function teamActiveKey(session: TeamCanvasSession) {
    return ["canvas-active-tasks", session.canvasId, session.scope, session.auth.member.role] as const;
}

function emptyCache(): StatusCache {
    return { entries: new Map(), pending: new Set(), active: new Map(), text: new Map(), revision: 0, sequence: 0 };
}

function index(state: StatusCache, nodes: readonly CanvasNodeData[], mediaOnly = false) {
    if (state.graph === nodes) return;
    const next = new Map<string, Entry>();
    const grouped = new Map<string, Map<string, CanvasNodeData>>();
    const seen = new Set<string>();
    const ambiguous = new Set<string>();
    for (const node of nodes) {
        if (!node.id || seen.has(node.id)) ambiguous.add(node.id);
        seen.add(node.id);
        if (mediaOnly && !["image", "video", "audio"].includes(node.type)) continue;
        const meta = node.metadata;
        if (!meta) continue;
        const id = meta.taskId;
        if (typeof id !== "string" || !id || id.length > 160 || id.trim() !== id || /[\u0000-\u001f\u007f]/u.test(id)) continue;
        const candidates = grouped.get(id) || new Map<string, CanvasNodeData>();
        candidates.set(node.id, node);
        grouped.set(id, candidates);
    }
    for (const [id, candidates] of grouped) {
        // Older copies can still carry the original task. Only the node named
        // in the server charge is eligible, independent of DOM/graph order.
        for (const key of candidates.keys()) if (ambiguous.has(key)) candidates.delete(key);
        if (!candidates.size) continue;
        const proof = JSON.stringify([...candidates.values()].map(({ id, type, metadata }) =>
            [id, type, metadata?.taskStatus, metadata?.storageKey, type === CanvasNodeType.Text && Boolean(metadata?.content)])
            .sort(([a], [b]) => String(a).localeCompare(String(b))));
        const entry = state.entries.get(id);
        if (entry && entry.proof === proof) {
            entry.candidates = candidates;
            next.set(id, entry);
        } else {
            const fresh = { id, candidates, proof, next: 0, version: 0 };
            next.set(id, fresh);
            state.pending.add(fresh);
        }
    }
    for (const [id, entry] of state.entries) {
        if (next.get(id) === entry) continue;
        state.sequence++;
        state.pending.delete(entry);
        state.active.delete(id);
        state.text.delete(id);
    }
    state.graph = nodes;
    state.entries = next;
}

export function teamStatusForNode(session: Scope, node: CanvasNodeData | undefined, row?: TeamGenerationStatus) {
    const member = session.auth.member;
    const charge = row?.charge;
    const text = node?.type === CanvasNodeType.Text;
    if (!node?.id || !member.active || !member.id || !member.teamId || !session.canvasId || !session.auth.session ||
        !["admin", "owner", "editor", "viewer"].includes(member.role) ||
        !row || !charge?.id || !charge.memberId || charge.teamId !== member.teamId ||
        charge.canvasId !== session.canvasId || !charge.taskId || charge.taskId !== node.metadata?.taskId || charge.nodeId !== node.id ||
        !["reserved", "settled", "refunded"].includes(charge.status) || !Number.isSafeInteger(charge.points) || charge.points < 0 ||
        (charge.kind !== node.type && !(charge.kind === "upscale" && ["image", "video"].includes(node.type))) ||
        (text && member.role === "viewer") ||
        (charge.memberId !== member.id && (text || !["admin", "owner"].includes(member.role))) ||
        !["queued", "running", "succeeded", "failed", "cancelled"].includes(row.taskStatus) ||
        !isTaskOutcomePhase(row.outcome?.phase) || !isTaskOutcomeRegenerate(row.outcome?.regenerate) ||
        typeof row.outcome?.reason !== "string" || !row.outcome.reason || row.outcome.reason.trim() !== row.outcome.reason) return;
    return row;
}

function taskFrom(session: Scope, entry: Entry, row?: Receipt): GenerationTask | undefined {
    const charge = row?.charge;
    const node = charge && entry.candidates.get(charge.nodeId);
    if (!row || !charge || !node || !teamStatusForNode(session, node, row) ||
        !Number.isSafeInteger(row.pollAfterMs) || row.pollAfterMs < 0 || row.active !== (row.pollAfterMs > 0)) return undefined;
    const text = node.type === CanvasNodeType.Text;
    return {
        id: entry.id, projectId: session.canvasId, type: text ? "canvas_team_text" : "canvas_team_media",
        status: row.taskStatus as GenerationTask["status"], progress: row.progress, outcome: row.outcome,
        error: row.error, errorCode: row.errorCode, teamChargeStatus: charge.status,
        clientContext: { nodeId: charge.nodeId }, attempts: 1, prompt: "",
        createdAt: "1970-01-01T00:00:00.000Z", updatedAt: "1970-01-01T00:00:00.000Z",
    };
}

// A purchase must recheck all previous outputs even if a panel cached their
// terminal status. Use a separate snapshot without replacing the watcher graph.
export async function readTeamBatchOutputStatuses(session: TeamCanvasSession, outputs: readonly CanvasNodeData[], signal: AbortSignal) {
    requireCurrentTeamCanvasSession(session);
    const lifetime = AbortSignal.any([signal, teamCanvasLifetimeSignal(session)]);
    lifetime.throwIfAborted();
    const state = emptyCache();
    index(state, outputs, true);
    await refresh(session, state, [...state.pending], lifetime, true);
    lifetime.throwIfAborted();
    requireCurrentTeamCanvasSession(session);
    const statuses = new Map<string, TeamGenerationStatus>();
    for (const entry of state.entries.values()) if (entry.receipt?.active === false) statuses.set(entry.id, entry.receipt);
    return statuses;
}

async function refresh(session: Scope, state: StatusCache, due: Entry[], signal: AbortSignal, sameRevision = false) {
    for (let offset = 0; offset < due.length; offset += PAGE_SIZE) {
        const page = due.slice(offset, offset + PAGE_SIZE).map(entry => ({ entry, version: entry.version }));
        const result = await http.post<Result>("/team/generation/batch/status", {
            canvasId: session.canvasId, taskIds: page.map(({ entry }) => entry.id),
        }, { headers: { Authorization: `Bearer ${session.auth.session}` }, signal });
        signal.throwIfAborted();
        if (result?.canvasId !== session.canvasId || !Number.isSafeInteger(result.canvasRevision) || result.canvasRevision < 1 || !Array.isArray(result.items)) {
            throw new Error("团队任务状态回执无效");
        }
        if (sameRevision && state.revision && state.revision !== result.canvasRevision) throw new Error("表格或参考图已变化，请重新生成");
        state.revision = Math.max(state.revision, result.canvasRevision);
        state.sequence++;
        const rows = new Map<string, Receipt | undefined>();
        for (const row of result.items) {
            const id = row?.charge?.taskId;
            if (id) rows.set(id, rows.has(id) ? undefined : row);
        }
        for (const { entry, version } of page) {
            if (state.entries.get(entry.id) !== entry || entry.version !== version) continue;
            const row = rows.get(entry.id);
            const task = taskFrom(session, entry, row);
            entry.task = task;
            entry.receipt = task ? row : undefined;
            if (task && row?.active) state.active.set(entry.id, task);
            else state.active.delete(entry.id);
            if (task?.type === "canvas_team_text") state.text.set(entry.id, task);
            else state.text.delete(entry.id);
            // Missing historical records convey no authority. Keep them unavailable
            // until the node changes or the task is explicitly refreshed.
            const omittedHistory = !rows.has(entry.id) && [...entry.candidates.values()].every(node =>
                ["succeeded", "failed", "cancelled"].includes(node.metadata?.taskStatus || ""));
            if ((task && row?.pollAfterMs === 0) || omittedHistory) state.pending.delete(entry);
            else entry.next = Date.now() + (task && row ? row.pollAfterMs : BACKOFF);
        }
    }
}

function nextDelay(state: StatusCache) {
    const now = Date.now();
    let delay = BACKOFF;
    for (const entry of state.pending) delay = Math.min(delay, entry.next - now);
    return Math.max(250, delay);
}

function invalidate(state: StatusCache, id: string) {
    const entry = state.entries.get(id);
    if (!entry) return;
    entry.version++;
    entry.next = 0;
    state.pending.add(entry);
}

// 有未提交的旧版草稿时，独立编辑器在正式画布会话开启前运行，缓存只归该编辑器。
export function createDraftTaskReader(auth: TeamSession, canvasId: string) {
    const state = emptyCache();
    return {
        changed(id: string) { invalidate(state, id); },
        async update(nodes: readonly CanvasNodeData[], signal: AbortSignal) {
            index(state, nodes, true);
            const due = [...state.pending].filter(entry => entry.next <= Date.now());
            if (due.length) await refresh({ auth, canvasId }, state, due, signal);
            signal.throwIfAborted();
            const items = new Map<string, TeamGenerationStatus>();
            const unavailable: string[] = [];
            for (const entry of state.entries.values()) {
                if (entry.receipt) items.set(entry.id, entry.receipt);
                else unavailable.push(entry.id);
            }
            return { items: Object.fromEntries(items), unavailable, revision: state.revision,
                delay: state.pending.size ? nextDelay(state) : 0 };
        },
    };
}

async function join(flight: Flight, signal?: AbortSignal) {
    flight.users++;
    let stop: (() => void) | undefined;
    try {
        if (!signal) return await flight.promise;
        await Promise.race([flight.promise, new Promise<void>((_, reject) => {
            stop = () => reject(new DOMException("Aborted", "AbortError"));
            signal.addEventListener("abort", stop, { once: true });
        })]);
    } finally {
        if (stop) signal?.removeEventListener("abort", stop);
        if (!--flight.users && signal?.aborted) flight.controller.abort();
    }
}

export async function readTeamTaskStatuses(session: TeamCanvasSession, nodes: readonly CanvasNodeData[], signal?: AbortSignal) {
    requireCurrentTeamCanvasSession(session);
    signal?.throwIfAborted();
    const state = bySession.get(session) ?? emptyCache();
    bySession.set(session, state);
    index(state, nodes);
    if (state.flight && !state.flight.controller.signal.aborted) {
        await join(state.flight, signal);
        signal?.throwIfAborted();
        requireCurrentTeamCanvasSession(session);
    }
    const started = Date.now();
    const due = [...state.pending].filter(entry => entry.next <= started);
    if (due.length) {
        if (!state.flight || state.flight.controller.signal.aborted) {
            const controller = new AbortController();
            const lifetime = AbortSignal.any([teamCanvasLifetimeSignal(session), controller.signal]);
            const promise = refresh(session, state, due, lifetime).finally(() => {
                if (state.flight?.controller === controller) state.flight = undefined;
            });
            state.flight = { promise, controller, users: 0 };
        }
        await join(state.flight, signal);
        signal?.throwIfAborted();
        requireCurrentTeamCanvasSession(session);
    }
    return {
        active: [...state.active.values()],
        history: () => [...state.entries.values()].flatMap(entry => entry.task ? [entry.task] : []),
        textUpdates() {
            const updates = [...state.text.values()];
            state.text.clear();
            return updates;
        },
        canvasRevision: state.revision,
        sequence: state.sequence,
        delay: nextDelay(state),
    };
}

export function notifyTeamTaskChanges(session: TeamCanvasSession, taskIds: string[]) {
    const state = bySession.get(session);
    if (state) for (const taskId of taskIds) invalidate(state, taskId);
    observers.get(session)?.forEach(wake => wake());
}

export function watchTeamTaskStatuses(
    session: TeamCanvasSession, nodes: () => readonly CanvasNodeData[], ownerSignal: AbortSignal,
    onStatus: (status: Awaited<ReturnType<typeof readTeamTaskStatuses>>) => Promise<void>,
) {
    const signal = AbortSignal.any([ownerSignal, teamCanvasLifetimeSignal(session)]);
    if (signal.aborted) return;
    const listeners = observers.get(session) || new Set<() => void>();
    observers.set(session, listeners);
    let timer: ReturnType<typeof setTimeout> | undefined;
    let running = false;
    let changed = false;
    let observed = -1;
    const schedule = (delay: number) => {
        if (timer) clearTimeout(timer);
        if (!signal.aborted) timer = setTimeout(() => void poll(), delay);
    };
    const wake = () => {
        changed = true;
        if (!running) schedule(50);
    };
    const poll = async () => {
        if (signal.aborted) return;
        changed = false;
        running = true;
        let delay = BACKOFF;
        try {
            const status = await readTeamTaskStatuses(session, nodes(), signal);
            delay = status.delay;
            signal.throwIfAborted();
            // 定时器可能略早于服务端的下一次查询时间，不重复发布同一批结果。
            if (status.sequence !== observed) {
                await onStatus(status);
                observed = status.sequence;
            }
        } catch {
            // 请求失败时保留最后一次已确认的画布和任务，不把网络错误当成空列表。
        } finally {
            running = false;
            schedule(changed ? 50 : delay);
        }
    };
    listeners.add(wake);
    signal.addEventListener("abort", () => {
        listeners.delete(wake);
        if (timer) clearTimeout(timer);
    }, { once: true });
    void poll();
}
