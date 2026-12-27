import { queryGenerationTask, retryGenerationTask, waitForGenerationTask, type GenerationTask } from "@/services/api/task-center";
import { isRegenerateBlocked, isRegenerateConfirm, normalizeTaskOutcome, taskOutcomeCopy, type TaskOutcome } from "@/lib/task-outcome";

type StoredCanvasMode = "text" | "image" | "video" | "audio";
type StoredCanvasIdentity = { projectId: string; nodeIds: string[] };
type RetryDependencies = { queryGenerationTask: typeof queryGenerationTask; retryGenerationTask: typeof retryGenerationTask; waitForGenerationTask: typeof waitForGenerationTask };

/** Retry the persisted request without rebuilding it from the current canvas. */
export async function retryStoredCanvasGeneration(
    taskId: string,
    mode: StoredCanvasMode,
    signal: AbortSignal,
    onTaskUpdate: (task: GenerationTask) => void,
    identity: StoredCanvasIdentity,
    dependencies: RetryDependencies = { queryGenerationTask, retryGenerationTask, waitForGenerationTask },
) {
    return retryStoredTask(taskId, mode, signal, onTaskUpdate, dependencies, identity);
}

/** Retry the persisted request, never rebuild a failed video's inputs from the current canvas. */
export async function retryStoredCanvasVideo(taskId: string, signal: AbortSignal, onTaskUpdate: (task: GenerationTask) => void,
    dependencies: RetryDependencies = { queryGenerationTask, retryGenerationTask, waitForGenerationTask }, identity?: StoredCanvasIdentity) {
    return retryStoredTask(taskId, "video", signal, onTaskUpdate, dependencies, identity);
}

async function retryStoredTask(taskId: string, mode: StoredCanvasMode, signal: AbortSignal, onTaskUpdate: (task: GenerationTask) => void,
    dependencies: RetryDependencies, identity?: StoredCanvasIdentity) {
    const check = () => signal.throwIfAborted();
    let task = await dependencies.queryGenerationTask(taskId, { signal });
    check();
    if (task.id !== taskId || task.type !== `canvas_${mode}`) throw new Error("原任务类型与当前节点不一致，无法按原输入重试");
    if (identity) assertStoredCanvasTaskIdentity(task, mode, identity);
    if (!normalizeTaskOutcome(task.outcome)) throw new Error("原任务状态尚未确认，请查询原任务后再继续");
    if (task.status === "failed" || task.status === "cancelled") {
        const outcome = requireRetryableNewTaskOutcome(task);
        if (isRegenerateConfirm(outcome)) throw new Error(taskOutcomeCopy(outcome).message);
        task = await dependencies.retryGenerationTask(taskId, { signal, expectedUpdatedAt: task.updatedAt });
        check();
        if (task.id !== taskId || task.type !== `canvas_${mode}` || (identity && task.projectId !== identity.projectId)) {
            throw new Error("原任务状态不一致，请查询任务后再继续");
        }
    }
    onTaskUpdate(task);
    return dependencies.waitForGenerationTask(task.id, { signal, initialTask: task, onTaskUpdate });
}

export function requireRetryableNewTaskOutcome(task: GenerationTask) {
    const outcome = normalizeTaskOutcome(task.outcome);
    if (!outcome) throw new Error("原任务状态尚未确认，请查询原任务后再继续");
    if (outcome.phase !== "failed" || isRegenerateBlocked(outcome) || (task.status !== "failed" && task.status !== "cancelled")) {
        throw new Error(taskOutcomeCopy(outcome).message);
    }
    return outcome;
}

/** A confirmation applies only to the same saved task and the outcome it displayed. */
export async function authorizeNewCanvasRetry(
    original: GenerationTask,
    mode: StoredCanvasMode,
    identity: StoredCanvasIdentity,
    signal: AbortSignal,
    confirm: (outcome: TaskOutcome) => Promise<boolean>,
    query: typeof queryGenerationTask = queryGenerationTask,
) {
    if (!/^[a-f0-9]{64}$/u.test(original.retryInputHash || "")) throw new Error("原任务缺少可核对的输入快照，无法安全重试");
    const read = async () => {
        const task = await query(original.id, { signal });
        signal.throwIfAborted();
        if (task.id !== original.id || task.type !== `canvas_${mode}` || task.inputJson !== original.inputJson || task.retryInputHash !== original.retryInputHash) throw new Error("原任务的生成快照已变化，请重新核对");
        assertStoredCanvasTaskIdentity(task, mode, identity);
        return requireRetryableNewTaskOutcome(task);
    };
    const outcome = await read();
    if (!isRegenerateConfirm(outcome)) return outcome;
    if (!(await confirm(outcome))) return null;
    signal.throwIfAborted();
    const current = await read();
    if (!isRegenerateConfirm(current) || current.reason !== outcome.reason) throw new Error("原任务状态已变化，请重新核对后再生成");
    return current;
}

export function assertStoredCanvasTaskIdentity(task: GenerationTask, mode: StoredCanvasMode, identity: StoredCanvasIdentity) {
    if (task.projectId !== identity.projectId || !identity.nodeIds.length || new Set(identity.nodeIds).size !== identity.nodeIds.length) throw new Error("原任务不属于当前画布，无法重试");
    let input: { mode?: unknown; metadata?: { nodeId?: unknown; outputNodeIds?: unknown } };
    try {
        input = JSON.parse(task.inputJson || "");
    } catch {
        throw new Error("原任务缺少可核对的生成快照，无法安全重试");
    }
    if (!input || typeof input !== "object" || Array.isArray(input)) throw new Error("原任务缺少可核对的生成快照，无法安全重试");
    const metadata = input.metadata;
    const outputs = metadata?.outputNodeIds;
    if (outputs !== undefined) {
        if (!Array.isArray(outputs) || outputs.some((id) => typeof id !== "string" || !id) || new Set(outputs).size !== outputs.length
            || outputs.length !== identity.nodeIds.length || identity.nodeIds.some((id) => !outputs.includes(id))) {
            throw new Error("原任务的输出节点已变化，请先查看生成历史");
        }
    }
    const nodeIds = new Set([
        ...(typeof metadata?.nodeId === "string" ? [metadata.nodeId] : []),
        ...(Array.isArray(outputs) ? outputs : []),
    ]);
    if (input.mode !== mode || identity.nodeIds.some((nodeId) => !nodeIds.has(nodeId))) {
        throw new Error("原任务与当前节点的生成快照不一致，无法安全重试");
    }
}
