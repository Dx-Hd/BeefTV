import { createClientId } from "@/lib/client-id";
import { ApiError } from "@/services/api/request";
import { observeCanvasBatch, submitCanvasBatch, type BatchSubmission, type TaskBatch } from "@/services/api/canvas-task-batches";
import type { GenerationTaskDependencies } from "@/services/api/generation-task";
import { findGenerationTaskByOperation, generationTerminalError, type GenerationTask } from "@/services/api/task-center";
import { persistCanvasGenerationTarget } from "./canvas-generation-target";

type Target = Parameters<typeof persistCanvasGenerationTarget>[0];
type Pending = {
    submission: BatchSubmission;
    target: Target;
    resolve: (task: GenerationTask) => void;
    reject: (error: unknown) => void;
};
export type BatchDispatch = {
    batchId: string;
    prepareTarget: typeof persistCanvasGenerationTarget;
    dependencies: GenerationTaskDependencies;
    failed: (operationId?: string) => void;
};

type Key = Pick<TaskBatch, "id" | "projectId" | "sourceNodeId" | "concurrency">;
type Runtime = {
    submit?: typeof submitCanvasBatch;
    save?: typeof persistCanvasGenerationTarget;
    watch?: typeof observeCanvasBatch;
};

// 每个节点仍按普通生成路径解释提示词、蒙版、素材与协议。收齐操作号后才保存和受理。
export function createCanvasBatchAdmission(key: Key, isCurrent: () => boolean, onBatch: (batch: TaskBatch) => void, runtime: Runtime = {}) {
    const watch = (runtime.watch ?? observeCanvasBatch)(key, onBatch);
    const pending: Pending[] = [];
    let released = false;
    let flushing = false;
    let accepted = 0;
    const invalid = (message: string, cause?: unknown) => new ApiError(message, { status: 409, cause });
    const current = (target: Target) => isCurrent() && !target.signal?.aborted && (!target.isCurrent || target.isCurrent());

    async function send(group: Pending[]) {
        while (group.length) {
            const active = group.filter(({ target }) => current(target));
            for (const entry of group) if (!active.includes(entry)) entry.reject(invalid("生成目标已变化，未提交"));
            if (!active.length) return;
            try {
                const receipt = await (runtime.submit ?? submitCanvasBatch)(key, active.map(entry => entry.submission));
                if (receipt.batch.id !== key.id || receipt.batch.projectId !== key.projectId || receipt.batch.sourceNodeId !== key.sourceNodeId) {
                    throw new Error("批次回执不匹配，请核对原任务");
                }
                if (isCurrent()) onBatch(receipt.batch);
                const byOperation = new Map(receipt.tasks.map(task => [task.clientOperationId, task]));
                for (const { target, resolve, reject } of active) {
                    const task = byOperation.get(target.clientOperationId);
                    if (!task || task.projectId !== key.projectId || task.clientContext?.nodeId !== target.nodeId) {
                        reject(new Error("生成回执缺失或输出不匹配"));
                    } else {
                        accepted++;
                        resolve(task);
                    }
                }
                return;
            } catch (error) {
                // 明确的入队前拒绝可单独处理。网络错误交给原操作号回执恢复，不拆分重投。
                const index = error instanceof ApiError && error.status && error.status < 500 ? error.details?.batchItemIndex : undefined;
                if (typeof index === "number" && Number.isInteger(index) && active[index]) {
                    active.splice(index, 1)[0].reject(error);
                    group = active;
                    continue;
                }
                if (active.length > 1 && error instanceof ApiError && error.status === 413) {
                    const rest = active.splice(Math.ceil(active.length / 2));
                    await send(active);
                    await send(rest);
                    return;
                }
                for (const entry of active) entry.reject(error);
                return;
            }
        }
    }

    async function flush() {
        if (flushing || !released) return;
        flushing = true;
        try {
            while (pending.length) {
                const group = pending.splice(0, 256);
                try {
                    await (runtime.save ?? persistCanvasGenerationTarget)({ projectId: key.projectId, nodeId: key.sourceNodeId, isCurrent });
                } catch (error) {
                    for (const entry of group) entry.reject(invalid(error instanceof Error ? error.message : "批次画布保存失败", error));
                    continue;
                }
                await send(group);
            }
        } finally {
            flushing = false;
        }
    }

    function item(itemId: string, nodeId: string) {
        const targets = new Map<string, Target>();
        const remaining = new Set<string>();
        let done!: () => void;
        const ready = new Promise<void>(resolve => { done = resolve; });
        const arrive = (operationId?: string) => {
            if (operationId) remaining.delete(operationId);
            if (!remaining.size) done();
        };
        const dispatch: BatchDispatch = {
            batchId: key.id,
            failed: arrive,
            async prepareTarget(target) {
                if (target.projectId !== key.projectId || !target.clientOperationId || !remaining.has(target.clientOperationId) || !current(target)) {
                    throw invalid("生成操作或画布已变化，未提交");
                }
                targets.set(target.clientOperationId, target);
            },
            dependencies: {
                createId: () => createClientId(),
                findTask: findGenerationTaskByOperation,
                createTask: task => new Promise<GenerationTask>((resolve, reject) => {
                    const operation = (task.input?.metadata as { clientOperationId?: string } | undefined)?.clientOperationId;
                    const target = operation && targets.get(operation);
                    if (!target) return reject(invalid("生成操作号与已确认目标不符"));
                    pending.push({ submission: { itemId, nodeId, task }, target, resolve, reject });
                    arrive(operation);
                    if (released) void flush();
                }),
                async waitTask(id, options) {
                    const task = await watch({ id, operation: options?.initialTask?.clientOperationId }, options);
                    if (task.status !== "succeeded") throw generationTerminalError(task);
                    return task;
                },
            },
        };
        return {
            ready, dispatch,
            async plan(manifest: { sourceNodeId: string; submissions: Array<{ operationId: string }> }) {
                if (manifest.sourceNodeId !== nodeId || !manifest.submissions.length) throw invalid("未找到生成目标");
                for (const { operationId } of manifest.submissions) {
                    if (!operationId || remaining.has(operationId)) throw invalid("生成操作号为空或重复");
                    remaining.add(operationId);
                }
            },
        };
    }
    return {
        item,
        async release() {
            released = true;
            await flush();
            return accepted;
        },
    };
}
