import { createCanvasBatchAdmission } from "@/services/canvas-batch-admission";
import { controlCanvasBatch, observeCanvasBatch, type TaskBatch } from "@/services/api/canvas-task-batches";
import { generationTerminalError, type GenerationTask } from "@/services/api/task-center";
import { getTeamCanvasSession } from "@/services/team-canvas-session";
import type { CanvasGenerationBatch, CanvasGenerationBatchItem, CanvasNodeData } from "@/types/canvas";
import type { CanvasNodeGenerationOptions } from "./use-canvas-generation-executor";

type Item = CanvasGenerationBatchItem;
type Editor = { current: CanvasNodeData[] };

// 重试控制已由服务端受理时，浏览器可能还没来得及把失败项改回排队。
// 只有该节点原单的新回执能纠正这条历史记录。
export function resumedBatchTask(batch: CanvasGenerationBatch, item: Item, node?: CanvasNodeData) {
    const meta = node?.metadata;
    if (!batch.server || node?.id !== item.nodeId || meta?.taskBatchId !== batch.id || !meta.taskId
        || meta.generationSubmissionState !== "accepted") return false;
    if (item.taskId ? item.taskId !== meta.taskId : meta.taskClientOperationId !== batchOperationId(batch, item)) return false;
    return meta.taskOutcome?.phase === "running" || meta.taskOutcome?.phase === "fetching"
        || (meta.taskStatus === "succeeded" && meta.taskOutcome?.phase === "ready");
}

function batchOperationId(batch: CanvasGenerationBatch, item: Item) {
    return `batch:${batch.id}:${item.id}:${item.retryCount}`;
}

export function unsubmittedBatchTarget(batch: CanvasGenerationBatch, item: Item, node?: CanvasNodeData) {
    if (!node || node.id !== item.nodeId || item.taskId || item.submissionUncertain) return false;
    const meta = node.metadata;
    if (meta?.taskId || meta?.content || meta?.storageKey || meta?.isBatchRoot) return false;
    if (!meta?.taskClientOperationId) return !meta?.generationSubmissionState;
    return meta.taskBatchId === batch.id && meta.generationSubmissionState === "rejected"
        && meta.taskClientOperationId === batchOperationId(batch, item);
}

export function receiveBatchState(batch: CanvasGenerationBatch, server: TaskBatch) {
    if (batch.projectId !== server.projectId || batch.sourceNodeId !== server.sourceNodeId || batch.id !== server.id
        || (batch.server && batch.server.revision >= server.revision)) return batch;
    return { ...batch, server: { state: server.state, revision: server.revision } };
}

export function applyBatchState(nodes: CanvasNodeData[], server: TaskBatch) {
    const source = nodes.find(node => node.id === server.sourceNodeId);
    const batch = source?.metadata?.generationBatches?.find(batch => batch.id === server.id);
    if (!batch || receiveBatchState(batch, server) === batch) return nodes;
    return nodes.map(node => node !== source ? node : { ...node, metadata: {
        ...node.metadata, generationBatches: node.metadata?.generationBatches?.map(b => receiveBatchState(b, server)),
    } });
}

export async function dispatchPersonalBatch(input: {
    batch: CanvasGenerationBatch;
    nodesRef: Editor;
    controllers: Map<string, AbortController>;
    current: () => boolean;
    generate: (id: string, mode: "image" | "video", prompt: string, options: CanvasNodeGenerationOptions) => Promise<void>;
    onBatch: (server: TaskBatch) => void;
    onFailure: (item: Item, message: string) => void;
    reconcile: () => void;
    batchItemKey: (id: string, itemId: string) => string;
}) {
    const { batch, controllers, nodesRef } = input;
    if (!batch.concurrency || !batch.server || getTeamCanvasSession()) throw new Error("批次尚未确认");
    const admission = createCanvasBatchAdmission({ ...batch, concurrency: batch.concurrency }, input.current, input.onBatch);
    const batchSnapshot: NonNullable<CanvasNodeGenerationOptions["batchSnapshot"]> = {};
    const mode = batch.mode === "storyboard_video" ? "video" : "image";
    try {
        for (const item of batch.items) {
            if (!input.current()) break;
            if (item.status !== "waiting") continue;
            const node = nodesRef.current.find(node => node.id === item.nodeId);
            const meta = node?.metadata;
            if (!node || meta?.taskId || meta?.content || meta?.storageKey || ["submitting", "unknown"].includes(meta?.generationSubmissionState || "")) {
                input.onFailure(item, "生成目标已变化，请先核对原任务和素材");
                continue;
            }
            const prompt = (meta?.composerContent || meta?.prompt || "").trim();
            if (!prompt) {
                input.onFailure(item, "生成提示词为空");
                continue;
            }
            const key = input.batchItemKey(batch.id, item.id);
            const controller = new AbortController();
            controllers.set(key, controller);
            const target = admission.item(item.id, item.nodeId);
            // 逐镜完成本地确认和占位后即可准备下一镜，不等待供应商结果。
            const run = input.generate(node.id, mode, prompt, {
                controller, batch: target.dispatch, batchSnapshot, onSubmissionPlan: target.plan,
                clientOperationId: batchOperationId(batch, item),
                waitForTaskCapacity: true, skipDuplicateConfirmation: true,
            }).catch(error => {
                if (input.current()) input.onFailure(item, error instanceof Error ? error.message : "未能准备任务");
            }).finally(() => {
                controllers.delete(key);
                if (!input.current()) return;
                const state = nodesRef.current.find(n => n.id === item.nodeId)?.metadata;
                if (!state?.taskId && !state?.taskClientOperationId && !state?.content) {
                    input.onFailure(item, state?.generationPreflightError || "未通过生成确认，未提交");
                }
                input.reconcile();
            });
            await Promise.race([target.ready, run]);
        }
    } finally {
        batchSnapshot.current = undefined;
    }
    return admission.release();
}

export async function retryPersonalBatch(input: {
    batch: CanvasGenerationBatch;
    items: Item[];
    nodesRef: Editor;
    current: () => boolean;
    signal: AbortSignal;
    onBatch: (server: TaskBatch) => void;
    onStart: () => void;
    bind: (nodeId: string, task: GenerationTask) => void;
    consume: (nodeId: string, task: GenerationTask, owns: () => boolean) => Promise<void>;
    onFailure: (item: Item, message: string) => void;
}) {
    const { batch, items, signal } = input;
    if (!batch.server?.revision || !input.current()) throw new Error("请先核对批次回执");
    const failed: Record<string,string> = {};
    const matches = (item: Item) => {
        const meta = input.nodesRef.current.find(node => node.id === item.nodeId)?.metadata;
        return meta?.taskBatchId === batch.id && !meta.content && !meta.storageKey && meta.taskId === item.taskId ? meta : undefined;
    };
    for (const item of items) {
        const meta = matches(item);
        if (!item.taskId || !meta?.taskUpdatedAt || meta.taskOutcome?.phase !== "failed" || meta.taskOutcome.regenerate !== "allowed" || meta.isBatchRoot) {
            throw new Error("镜头状态已变化或需要单独核对候选，请查看原任务");
        }
        failed[item.taskId] = meta.taskUpdatedAt;
    }
    const receipt = await controlCanvasBatch(batch, batch.server.revision, "retry", failed);
    if (!input.current() || signal.aborted) return;
    input.onBatch(receipt);
    input.onStart();
    const watch = observeCanvasBatch(batch, input.onBatch);
    await Promise.all(items.map(async item => {
        const owns = () => !signal.aborted && input.current() && Boolean(matches(item));
        try {
            const completed = await watch({ id: item.taskId }, { signal, onTaskUpdate: task => {
                if (owns()) input.bind(item.nodeId, task);
            } });
            if (!owns()) return;
            if (completed.status !== "succeeded") throw generationTerminalError(completed);
            await input.consume(item.nodeId, completed, owns);
        } catch (error) {
            if (owns()) input.onFailure(item, error instanceof Error ? error.message : "未能同步重试结果");
        }
    }));
}
