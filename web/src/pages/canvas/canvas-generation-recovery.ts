import { generationTaskInput, generationTaskNodeId } from "@/lib/canvas/canvas-generation-task-identity";
import { applyBatchPrimaryImage } from "@/lib/canvas/canvas-project-domain";
import { observeCanvasBatch, type TaskBatch } from "@/services/api/canvas-task-batches";
import { findGenerationTaskByOperation, subscribeGenerationTasks, type GenerationTask } from "@/services/api/task-center";
import { attachNodeEffectKey } from "@/services/generation-task-materializer";
import { CanvasNodeType, type CanvasNodeData } from "@/types/canvas";

export function subscribeCanvasGenerationRecoveryTasks(ids: readonly string[], listener: (task: GenerationTask) => void, subscribe: (ids: readonly string[], listener: (task: GenerationTask) => void) => () => void = subscribeGenerationTasks) {
    return subscribe(Array.from(new Set(ids)), listener);
}

export type CanvasGenerationRecoveryContext = {
    projectId: string;
    controller: AbortController;
    signal: AbortSignal;
    isCurrentProject: () => boolean;
};

export function createCanvasGenerationRecoveryCoordinator() {
    let active:
        | {
              token: symbol;
              controller: AbortController;
          }
        | undefined;
    let transitionTail = Promise.resolve();

    return {
        switchProject(projectId: string, operation: (context: CanvasGenerationRecoveryContext) => Promise<void>) {
            active?.controller.abort();
            const token = Symbol(projectId);
            const controller = new AbortController();
            const previousTail = transitionTail;
            const settled = previousTail.then(async () => {
                if (controller.signal.aborted) throw new DOMException("The operation was aborted", "AbortError");
                await operation({
                    projectId,
                    controller,
                    signal: controller.signal,
                    isCurrentProject: () => active?.token === token && !controller.signal.aborted,
                });
            });
            active = { token, controller };
            transitionTail = settled.then(
                () => undefined,
                () => undefined,
            );
            return settled;
        },
        async abortAndDrain() {
            active?.controller.abort();
            active = undefined;
            await transitionTail;
        },
    };
}

type Update = (task: GenerationTask) => void;

function observeSingle(taskId: string, signal: AbortSignal, onUpdate: Update) {
    return new Promise<GenerationTask>((resolve, reject) => {
        let unsubscribe: (() => void) | undefined;
        let settled = false;
        const cleanup = () => {
            signal.removeEventListener("abort", onAbort);
            unsubscribe?.();
        };
        const onAbort = () => {
            if (settled) return;
            settled = true;
            cleanup();
            reject(new DOMException("Aborted", "AbortError"));
        };
        const onTask = (task: GenerationTask) => {
            if (settled) return;
            onUpdate(task);
            if (task.status !== "succeeded" && task.status !== "failed" && task.status !== "cancelled") return;
            settled = true;
            cleanup();
            resolve(task);
        };
        if (signal.aborted) return onAbort();
        signal.addEventListener("abort", onAbort, { once: true });
        unsubscribe = subscribeCanvasGenerationRecoveryTasks([taskId], onTask);
        if (settled) unsubscribe();
    });
}

// 一个画布生命周期内复用在途观察。快照可能分两次到达，后到的节点也要收到最新回执。
export function createRecoveryObserver(projectId: string, onBatch: (batch: TaskBatch) => void) {
    const streams = new Map<string, ReturnType<typeof observeCanvasBatch>>();
    const pending = new Map<string, { listen: (listener: Update) => void; result: Promise<GenerationTask> }>();
    const lookups = new Map<string, ReturnType<typeof findGenerationTaskByOperation>>();
    function find(operation: string, signal: AbortSignal) {
        const lookup = lookups.get(operation);
        if (lookup) return lookup;
        const result = findGenerationTaskByOperation(operation, projectId, signal).finally(() => lookups.delete(operation));
        lookups.set(operation, result);
        return result;
    }
    function watch(node: CanvasNodeData, taskId: string, signal: AbortSignal, listener: Update) {
        const batch = node.metadata?.taskBatchId;
        const operation = batch && node.metadata?.taskClientOperationId;
        const key = JSON.stringify([batch, operation || taskId]);
        const entry = pending.get(key);
        if (entry) {
            entry.listen(listener);
            return entry.result;
        }
        const listeners = new Set([listener]);
        let latest: GenerationTask | undefined;
        const update = (task: GenerationTask) => {
            latest = task;
            for (const next of listeners) next(task);
        };
        if (batch && !streams.has(batch)) streams.set(batch, observeCanvasBatch({ id: batch, projectId }, onBatch));
        const wait = batch
            ? streams.get(batch)!({ id: node.metadata?.taskId, operation }, { signal, onTaskUpdate: update })
            : observeSingle(taskId, signal, update);
        const result = wait.finally(() => pending.delete(key));
        pending.set(key, { result, listen(next) {
            listeners.add(next);
            if (latest) next(latest);
        } });
        return result;
    }
    return { watch, find };
}

export function groupedImage(node: CanvasNodeData) {
    return node.type === CanvasNodeType.Image && Boolean(node.metadata?.isBatchRoot && node.metadata.batchChildIds?.length);
}

// 同一画布可能还有另一个暂停的批次。组内所有候选结束后就可以投影主图。
export function imageGroupProgress(nodes: CanvasNodeData[], ready: (id: string) => void) {
    const group = (node: CanvasNodeData) => groupedImage(node) ? node.id : node.metadata?.batchRootId;
    const pending = new Map<string, number>();
    for (const node of nodes) {
        const id = group(node);
        if (id) pending.set(id, (pending.get(id) ?? 0) + 1);
    }
    return (node: CanvasNodeData) => {
        const id = group(node);
        if (!id) return;
        const count = pending.get(id)! - 1;
        if (!count) ready(id);
        pending.set(id, count);
    };
}

export function matchesRecoveryReceipt(node: CanvasNodeData, task: GenerationTask, projectId: string) {
    const meta = node.metadata;
    if (!task.id || (task.projectId && task.projectId !== projectId) || (meta?.taskId && meta.taskId !== task.id)
        || (meta?.taskClientOperationId && task.clientOperationId && task.clientOperationId !== meta.taskClientOperationId)) return false;
    const first = generationTaskNodeId(task);
    if (task.type !== "canvas_image") return !first || first === node.id;
    if (node.type !== CanvasNodeType.Image) return false;
    const targets = (generationTaskInput(task)?.metadata as { outputNodeIds?: unknown } | undefined)?.outputNodeIds;
    if (targets === undefined) return !first || first === node.id
        || Boolean(meta?.taskId === task.id && (meta.batchChildIds?.includes(first) || (meta.batchRootId && meta.taskOutputIndex !== undefined)));
    const index = meta?.taskOutputIndex ?? 0;
    if (!Array.isArray(targets) || !targets.length || (first && first !== targets[0])
        || !Number.isSafeInteger(index) || index < 0) return false;
    return groupedImage(node)
        ? Boolean(meta?.batchChildIds?.includes(targets[0]))
        : targets[index] === node.id;
}

export function recoveryTargetUnchanged(before: CanvasNodeData, current: CanvasNodeData) {
    const old = before.metadata, now = current.metadata;
    if (before.type !== current.type || old?.taskBatchId !== now?.taskBatchId
        || old?.batchRootId !== now?.batchRootId || old?.taskOutputIndex !== now?.taskOutputIndex
        || (old?.taskClientOperationId && old.taskClientOperationId !== now?.taskClientOperationId)) return false;
    if (before.type !== CanvasNodeType.Image || (old?.content === now?.content && old?.storageKey === now?.storageKey)) return true;
    // 只有该目标新登记的交付回执可以改变内容，并继续触发原有下载或助手续办。
    if (!now?.taskId || now.status !== "success") return false;
    const effect = attachNodeEffectKey(now.taskId, current.id, now.taskOutputIndex ?? 0);
    return Boolean(now.generationEffectKeys?.includes(effect) && !old?.generationEffectKeys?.includes(effect));
}

// 组节点是所选候选的展示代理。只有候选本身可以消费任务输出。
export function restoreImageGroups(nodes: CanvasNodeData[], touched: Set<string> | undefined, live: (id: string) => boolean) {
    const byId = new Map(nodes.map(node => [node.id, node]));
    return nodes.map(node => {
        const meta = node.metadata;
        if (!groupedImage(node) || !meta?.batchChildIds || live(node.id)
            || (touched && !touched.has(node.id) && !meta.batchChildIds.some(id => touched.has(id)))) return node;
        const children = meta.batchChildIds.map(id => byId.get(id)).filter((child): child is CanvasNodeData =>
            Boolean(child && (!child.metadata?.batchRootId || child.metadata.batchRootId === node.id)));
        const errors = children.filter(child => child.metadata?.status === "error");
        const selected = children.find(child => child.id === meta.primaryImageId);
        // 用户手选的主图可能晚于其他候选恢复；不能按到达顺序改变选择。
        if (meta.primaryImageId && !selected?.metadata?.content) return node;
        if (!meta.primaryImageId && meta.status === "success" && (meta.content || meta.storageKey)) return node;
        const first = children[0]?.metadata;
        const receipt = meta.taskClientOperationId && meta.taskClientOperationId === first?.taskClientOperationId
            && first.taskId && (!meta.taskId || meta.taskId === first.taskId) ? {
                taskId: first.taskId, taskType: first.taskType, taskStatus: first.taskStatus,
                taskOutcome: first.taskOutcome, generationSubmissionState: first.generationSubmissionState,
                taskUpdatedAt: first.taskUpdatedAt, taskStage: first.taskStage, taskProgress: first.taskProgress,
            } : {};
        const primary = selected ?? children.find(child => child.metadata?.content && child.metadata.status === "success");
        if (primary) {
            const projected = applyBatchPrimaryImage(node, primary);
            return { ...node, metadata: { ...projected.metadata, ...receipt, batchFailedCount: errors.length } };
        }
        const loading = children.some(child => child.metadata?.status === "loading");
        return { ...node, metadata: {
            ...meta, ...receipt, batchFailedCount: errors.length, status: loading ? "loading" as const : "error" as const,
            errorDetails: loading ? undefined : errors[0]?.metadata?.errorDetails || "全部图片生成失败",
        } };
    });
}
