import { ApiError, http } from "./request";
import type { CreateTaskInput, GenerationTask } from "./task-center";
import { getTeamCanvasSession } from "@/services/team-canvas-session";

export type BatchKey = { id: string; projectId: string };
export type TaskBatch = BatchKey & {
    sourceNodeId: string;
    concurrency: number;
    state: "running" | "paused" | "stopped";
    revision: number;
};
export type BatchSubmission = { itemId: string; nodeId: string; task: CreateTaskInput };
export type BatchReceipt = { batch: TaskBatch; tasks: GenerationTask[] };
export type BatchChanges = BatchReceipt & {
    links: Array<{ itemId: string; nodeId: string; targetId: string; taskId: string; updatedAt: string }>;
    total: number;
    more: boolean;
    cursor?: string;
    cursorReset?: boolean;
};
export type BatchControl = "pause" | "resume" | "stop" | "retry";

function endpoint(key: BatchKey) {
    if (getTeamCanvasSession()) throw new Error("团队生成必须经过积分报价确认");
    if (!key.id.trim() || !key.projectId.trim()) throw new Error("缺少批次或画布编号");
    return `/task-batches/${encodeURIComponent(key.id)}`;
}

export function submitCanvasBatch(key: BatchKey & { sourceNodeId: string; concurrency: number }, items: BatchSubmission[]) {
    return http.post<BatchReceipt>(endpoint(key), { projectId: key.projectId, sourceNodeId: key.sourceNodeId, concurrency: key.concurrency, items }, { timeout: 120_000 });
}

export function controlCanvasBatch(key: BatchKey, revision: number, action: BatchControl, failed?: Record<string,string>) {
    return http.post<TaskBatch>(`${endpoint(key)}/control`, { projectId: key.projectId, revision, action, failed });
}

export function queryCanvasBatch(key: BatchKey, revision: number, known: ReadonlyMap<string, string>, waitMs: number, signal?: AbortSignal, cursor?: string) {
    const checkpoint = cursor ? { cursor } : { known: Object.fromEntries(known) };
    return http.post<BatchChanges>(`${endpoint(key)}/changes`, { projectId: key.projectId, revision, ...checkpoint, waitMs }, { signal, timeout: waitMs + 15_000 });
}

type Listener = {
    id?: string;
    operation?: string;
    next: (task: GenerationTask) => void;
    reject: (error: unknown) => void;
};

// 同一批次只维持一条可中断的长轮询。只在本次画布生命周期内保留时间戳，不缓存产物正文。
export function observeCanvasBatch(key: BatchKey, onBatch: (batch: TaskBatch) => void, query = queryCanvasBatch) {
    const listeners = new Set<Listener>();
    const known = new Map<string, string>();
    let controller: AbortController | undefined;
    let revision = 0;
    let cursor: string | undefined;
    let subscriptions = 0;
    const refresh = new Set<string>();
    let refreshAll = false;
    let scheduled = false;
    function schedule() {
        if (scheduled || controller) return;
        scheduled = true;
        queueMicrotask(() => {
            scheduled = false;
            if (listeners.size && !controller) {
                controller = new AbortController();
                void observe(controller.signal);
            }
        });
    }
    async function observe(signal: AbortSignal) {
        let failures = 0;
        let wait = 0;
        try {
            while (listeners.size && !signal.aborted) {
                const observing = new Set(listeners);
                const generation = subscriptions;
                if (refreshAll) known.clear();
                else for (const id of refresh) known.delete(id);
                refreshAll = false;
                refresh.clear();
                let result: BatchChanges;
                try {
                    result = await query(key, revision, known, wait, signal, cursor);
                    failures = 0;
                } catch (error) {
                    if (signal.aborted) return;
                    if ((error instanceof ApiError && [400, 401, 403, 404].includes(error.status ?? 0)) || ++failures >= 5) throw error;
                    await new Promise((resolve) => setTimeout(resolve, Math.min(failures * 1000, 4000)));
                    continue;
                }
                if (signal.aborted) return;
                if (result.batch.id !== key.id || result.batch.projectId !== key.projectId) throw new Error("批次回执与当前画布不符");
                // 换页、服务重启或新订阅均可回到逐任务版本核对，不重发创建指令。
                if (result.cursorReset) known.clear();
                cursor = subscriptions === generation && !result.more ? result.cursor : undefined;
                revision = result.batch.revision;
                onBatch(result.batch);
                const links = new Map(result.links.map(link => [link.taskId, link]));
                for (const task of result.tasks) {
                    const link = links.get(task.id);
                    if (!link || link.updatedAt !== task.updatedAt || task.projectId !== key.projectId || link.targetId !== task.clientContext?.nodeId) {
                        throw new Error("批次任务与原节点不符，请刷新后核对");
                    }
                    known.set(task.id, task.updatedAt);
                    for (const listener of [...listeners]) {
                        if (listener.id ? listener.id !== task.id : !listener.operation || listener.operation !== task.clientOperationId) continue;
                        if (listener.operation && listener.operation !== task.clientOperationId) {
                            listener.reject(new Error("批次操作号已变化，请核对生成历史"));
                            continue;
                        }
                        listener.id = task.id;
                        listener.next(task);
                    }
                }
                if (!result.more) {
                    // 后续分组可以在本轮请求发出后才入队，旧回执不能判定它们缺失。
                    for (const listener of observing) {
                        if (!listeners.has(listener)) continue;
                        if (!listener.id || !known.has(listener.id)) listener.reject(new Error("未查到批次原任务，请核对回执，暂勿重复提交"));
                    }
                }
                wait = result.more || [...listeners].some(listener => !observing.has(listener)) ? 0 : 12_000;
            }
        } catch (error) {
            for (const listener of [...listeners]) listener.reject(error);
        } finally {
            controller = undefined;
            cursor = undefined;
            known.clear();
            if (listeners.size) schedule();
        }
    }
    return (target: { id?: string; operation?: string }, options: { signal?: AbortSignal; onTaskUpdate?: (task: GenerationTask) => void } = {}) =>
        new Promise<GenerationTask>((resolve, reject) => {
            const finish = () => {
                listeners.delete(listener);
                options.signal?.removeEventListener("abort", onAbort);
                if (!listeners.size) controller?.abort();
            };
            const onAbort = () => listener.reject(new DOMException("已停止本地监听", "AbortError"));
            const listener: Listener = {
                ...target,
                reject(error) { finish(); reject(error); },
                next(task) {
                    try {
                        options.onTaskUpdate?.(task);
                        if (["succeeded","failed","cancelled"].includes(task.status)) {
                            finish();
                            resolve(task);
                        }
                    } catch (error) { listener.reject(error); }
                },
            };
            if (options.signal?.aborted) return onAbort();
            options.signal?.addEventListener("abort", onAbort, { once: true });
            listeners.add(listener);
            subscriptions++;
            cursor = undefined;
            if (target.id) refresh.add(target.id);
            else refreshAll = true;
            schedule();
        });
}
