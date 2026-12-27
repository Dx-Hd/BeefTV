import { canonicalize } from "json-canonicalize";
import { sameCanvasDocument } from "@/lib/canvas/canvas-content";
import { generationBatchStatus } from "@/lib/canvas/canvas-generation-batch";
import { attachNodeEffectKey } from "@/services/generation-task-materializer";
import type { CanvasTaskBindReceipt, WorkspaceOperationResult } from "@/services/api/operations";
import type { GenerationTask } from "@/services/api/task-center";
import type { CanvasProject } from "@/stores/canvas/use-canvas-store";
import type { CanvasGenerationBatch, CanvasNodeData } from "@/types/canvas";

type BindTarget = { canvasId: string; nodeId: string; task: GenerationTask; outputIndex: number; operationId: string };
export type BatchProjection = { base: CanvasProject; target: CanvasNodeData; revision: number };

// The signed-in backend owns task lifecycle fields. Media, user edits, batch
// membership and operation identities are deliberately excluded from this list.
const telemetry = new Set([
    "taskStatus", "taskProgress", "taskStage", "taskOutcome", "taskUpdatedAt", "taskStartedAt",
    "taskCompletedAt", "taskDurationMs", "taskErrorCode", "taskProviderRequestId", "taskOfficialStatus", "taskReceiptRecorded",
]);

const resultFields = new Set([
    ...telemetry, "status", "taskType", "content", "storageKey", "assetId", "resourceId", "nodeRole", "resultOrigin",
    "mimeType", "bytes", "naturalWidth", "naturalHeight", "durationMs", "hasAudio", "generationEffectKeys",
    "previewContent", "videoPreview", "outputParameterWarning", "taskOutcomeSource", "generationFailure",
    "taskFailureDiagnostics", "generationErrorSummary", "generationProviderCode",
    "generationPreflightError", "errorDetails", "generationErrorCode", "resourceReloadAvailable", "failedPromptFingerprint", "failedInputFingerprint",
]);

function uniqueTarget(project: CanvasProject, id: string) {
    let match: CanvasNodeData | undefined;
    for (const node of project.nodes) {
        if (node.id !== id) continue;
        if (match) return;
        match = node;
    }
    return match;
}

export function confirmedBatchTarget(base: CanvasProject | undefined, request: BindTarget): BatchProjection | undefined {
    const { task, nodeId, canvasId, outputIndex } = request;
    if (!base || base.id !== canvasId || !base.revision || !Number.isSafeInteger(base.revision) || base.revision < 1
        || !nodeId || task.status !== "succeeded" || !task.id?.trim() || !task.clientOperationId?.trim()
        || (task.projectId && task.projectId !== canvasId) || (task.clientContext?.nodeId && task.clientContext.nodeId !== nodeId)) return;
    const target = uniqueTarget(base, nodeId);
    const meta = target?.metadata;
    if (!target || !meta?.taskBatchId?.trim() || meta.taskId !== task.id || meta.taskClientOperationId !== task.clientOperationId
        || (meta.taskOutputIndex ?? 0) !== outputIndex || (meta.taskType && meta.taskType !== task.type)
        || (target.type !== "image" && target.type !== "video")) return;
    return { base, target, revision: base.revision };
}

function bindingFields(node: CanvasNodeData, ignored: Set<string>) {
    const { updatedAt: _updatedAt, metadata, ...fields } = node;
    return { ...fields, metadata: Object.fromEntries(Object.entries(metadata || {}).filter(([key]) => !ignored.has(key))) };
}

function safeProgress(node: CanvasNodeData, batchId: string, completedSibling = false) {
    const meta = node.metadata;
    if (!meta || meta.taskBatchId !== batchId || !meta.taskId || !meta.taskClientOperationId?.startsWith("batch:" + batchId + ":")
        || !meta.taskClientOperationId.endsWith(":0") || meta.retryOf || meta.attemptGroupId
        || meta.generationSubmissionState !== "accepted"
        || !["running", "queued", "succeeded"].includes(meta.taskStatus || "")
        || (meta.taskOutcome && !["running", "fetching", "ready"].includes(meta.taskOutcome.phase))
        || (meta.taskOfficialStatus && ["failed", "cancelled"].includes(meta.taskOfficialStatus))
        || meta.errorDetails || meta.generationFailure || meta.taskFailureDiagnostics
        || (meta.taskErrorCode && !(meta.taskErrorCode === "DELIVERY_PENDING" && meta.taskOutcome?.phase === "fetching"
            && meta.taskStatus === "running"))) return false;
    if (completedSibling && meta.status === "success") {
        return meta.taskStatus === "succeeded" && meta.taskOutcome?.phase === "ready" && meta.resultOrigin === "generated"
            && meta.nodeRole === "result" && Boolean(meta.content) && Boolean(meta.storageKey?.startsWith("resource:"))
            && Boolean(meta.generationEffectKeys?.includes(attachNodeEffectKey(meta.taskId, node.id, meta.taskOutputIndex ?? 0)));
    }
    if (meta.status !== "loading" || meta.generationEffectKeys?.length || meta.videoPreview || meta.previewContent) return false;
    return !["storageKey", "content", "assetId", "resourceId", "url", "dataUrl"].some((key) =>
        Boolean((meta as Record<string, unknown>)[key]) || Boolean((node as unknown as Record<string, unknown>)[key]));
}

function sourceBatchProgress(before: CanvasNodeData, after: CanvasNodeData, batch: CanvasGenerationBatch, confirmed: Map<string, CanvasNodeData>, current: Map<string, CanvasNodeData>) {
    const list = after.metadata?.generationBatches;
    const next = list?.find((item) => item.id === batch.id);
    if (!next || !list || next.items.length !== batch.items.length || next.status !== generationBatchStatus(next)) return false;
    for (let i = 0; i < batch.items.length; i++) {
        const from = batch.items[i], to = next.items[i];
        if (canonicalize(from) === canonicalize(to)) continue;
        const previous = confirmed.get(from.nodeId), live = current.get(from.nodeId);
        if (!previous || !live || !safeProgress(previous, batch.id, true) || !safeProgress(live, batch.id, true)
            || !["queued", "running"].includes(from.status) || !["running", "succeeded"].includes(to.status)
            || to.submissionUncertain || from.submissionUncertain || to.status === from.status) return false;
        if (to.status === "succeeded" && (previous.metadata?.status !== "success" || live.metadata?.status !== "success")) return false;
        if (to.status === "running" && !["running", "succeeded"].includes(live.metadata?.taskStatus || "")) return false;
        if (canonicalize({ ...from, status: to.status, submissionUncertain: to.submissionUncertain }) !== canonicalize(to)) return false;
    }
    // Only the derived statuses and display timestamps may advance. This also
    // protects control revisions, sibling batches, membership, and row order.
    const expected = { ...batch, updatedAt: next.updatedAt, status: next.status, items: next.items };
    const generationBatches = before.metadata?.generationBatches?.map((entry) => entry === batch ? expected : entry);
    return canonicalize({ ...before, updatedAt: after.updatedAt, metadata: { ...before.metadata, generationBatches } }) === canonicalize(after);
}

/** Only a known first attempt with no edits beyond in-flight progress can
 * bypass the pre-bind save. This never updates the journal or live nodes. */
export function onlyBatchProgress(projection: BatchProjection, live: CanvasProject | null | undefined, task: GenerationTask) {
    const { base, target, revision } = projection;
    const batchId = target.metadata!.taskBatchId!;
    if (!live || live.revision !== revision || live.id !== base.id || live.nodes.length !== base.nodes.length
        || task.retryOf || task.attemptGroupId || task.providerCancelStatus || task.errorCode
        || (task.outcome && task.outcome.phase !== "ready") || !safeProgress(target, batchId)
        || !sameCanvasDocument({ ...base, nodes: [] }, { ...live, nodes: [] })) return false;
    const batches = base.nodes.flatMap((node) => node.metadata?.generationBatches || []).filter((b) => b.id === batchId);
    const batch = batches[0];
    if (batches.length !== 1 || batch.projectId !== base.id || batch.server?.state !== "running" || batch.status !== "running") return false;
    const confirmed = new Map(base.nodes.map((node) => [node.id, node]));
    const current = new Map(live.nodes.map((node) => [node.id, node]));
    const members = new Set<string>();
    if (confirmed.size !== base.nodes.length || !confirmed.get(batch.sourceNodeId)?.metadata?.generationBatches?.includes(batch)) return false;
    for (const item of batch.items) {
        const meta = confirmed.get(item.nodeId)?.metadata;
        // A persisted failure must not force every later successful sibling to save
        // the entire table again. A change to that failure still fails both checks below.
        const settledFailure = item.nodeId !== target.id && item.status === "failed"
            && meta?.taskStatus === "failed" && meta.taskOutcome?.phase === "failed" && meta.status === "error";
        if (members.has(item.nodeId) || !meta || meta.taskBatchId !== batchId || !item.taskId || item.taskId !== meta.taskId
            || item.retryCount !== 0 || item.submissionUncertain || (!settledFailure && !["queued", "running", "succeeded"].includes(item.status))
            || meta.taskClientOperationId !== `batch:${batchId}:${item.id}:0`) return false;
        members.add(item.nodeId);
    }
    if (!members.has(target.id)) return false;
    for (let i = 0; i < base.nodes.length; i++) {
        const before = base.nodes[i], next = live.nodes[i];
        if (before.id !== next.id) return false;
        if (before === next || canonicalize(before) === canonicalize(next)) continue;
        if (before.id === batch.sourceNodeId) {
            if (!sourceBatchProgress(before, next, batch, confirmed, current)) return false;
            continue;
        }
        if (!members.has(before.id) || !safeProgress(before, batchId, before !== target) || !safeProgress(next, batchId, before !== target)
            || canonicalize(bindingFields(before, telemetry)) !== canonicalize(bindingFields(next, telemetry))) return false;
    }
    return true;
}

/** Reconstruct the server's exact next revision from its confirmed predecessor.
 * Any inconsistency requires the ordinary full-canvas receipt for the same op. */
export function expandBatchReceipt(projection: BatchProjection, request: BindTarget, response: WorkspaceOperationResult<CanvasTaskBindReceipt>) {
    const { base, target, revision } = projection;
    const receipt = response.result;
    const { operationId, canvasId, nodeId, task, outputIndex } = request;
    const node = receipt?.node as CanvasNodeData | undefined;
    const meta = node?.metadata;
    const output = task.outputs?.find((item) => item.outputIndex === outputIndex);
    if (response.op !== "canvas.task.bind" || response.opId !== operationId || response.replayed !== false || response.revision !== revision + 1
        || receipt?.projectionRevision !== revision || receipt.revision !== revision + 1 || receipt.applied !== true || receipt.alreadyBound
        || receipt.bindingStatus !== "bound" || receipt.canvasId !== canvasId || receipt.nodeId !== nodeId || receipt.taskId !== task.id
        || receipt.outputIndex !== outputIndex || receipt.effectKey !== operationId || receipt.mediaType !== target.type
        || !receipt.updatedAt || !Number.isFinite(Date.parse(receipt.updatedAt))
        || !node || node.id !== target.id || node.type !== target.type || typeof node.title !== "string"
        || !Number.isFinite(node.position?.x) || !Number.isFinite(node.position?.y) || !(node.width > 0) || !(node.height > 0)
        || !meta || meta.status !== "success" || meta.taskId !== task.id || meta.taskStatus !== "succeeded"
        || meta.taskType !== task.type || !Array.isArray(meta.generationEffectKeys) || !meta.generationEffectKeys.includes(operationId)
        || !receipt.resourceId || (output?.resourceId && output.resourceId !== receipt.resourceId)
        || (output?.mediaType && output.mediaType !== node.type) || meta.storageKey !== "resource:" + receipt.resourceId
        || receipt.storageKey !== meta.storageKey || !meta.content || receipt.content !== meta.content || meta.assetId !== receipt.assetId
        || canonicalize(bindingFields(target, resultFields)) !== canonicalize(bindingFields(node, resultFields))) return;
    return {
        ...base, revision: receipt.revision, updatedAt: receipt.updatedAt,
        nodes: base.nodes.map((current) => current === target ? node : current),
    };
}
