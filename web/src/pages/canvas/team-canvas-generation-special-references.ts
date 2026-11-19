import { canonicalize } from "json-canonicalize";

import { type TeamDrawingExportGuard } from "@/lib/canvas/canvas-drawing-guard";
import { DRAWING_DOCUMENTS_STORE_NAME, localForageInstance } from "@/lib/localforage-storage";
import { mediaConversionSourceFingerprint } from "@/lib/media-conversion/contracts";
import { resourceIdFromStorageKey } from "@/lib/resource-reference";
import { getActiveUserScope } from "@/lib/user-scope";
import { getCanvasDrawing } from "@/services/api/workspace-data";
import { normalizeTeamCanvasProject } from "@/services/team-canvas-document";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import type { CanvasProject } from "@/stores/canvas/use-canvas-store";
import { CanvasNodeType, type CanvasConnection, type CanvasNodeData, type CanvasNodeMetadata } from "@/types/canvas";

function specialReferenceReady(metadata?: CanvasNodeMetadata) {
    if (!metadata) return true;
    const status = metadata.taskStatus;
    const submission = metadata.generationSubmissionState;
    return metadata.status !== "loading" && !["queued", "running"].includes(status || "") && !["submitting", "unknown"].includes(submission || "")
        && !(submission === "accepted" && !["succeeded", "failed", "cancelled"].includes(status || ""))
        && !(metadata as CanvasNodeMetadata & { resourceReloadAvailable?: boolean }).resourceReloadAvailable && metadata.taskStage !== "submission_unknown"
        && !["submission_uncertain", "results_missing", "canvas_conflict", "download_failed", "result_apply_failed"].includes(metadata.generationErrorCode || "");
}

export function normalizeTeamConversionSources(nodes: CanvasNodeData[], connections: CanvasConnection[], targetIds: string[]) {
    const recipients = connections.filter((edge) => targetIds.includes(edge.fromNodeId) && nodes.some((node) => node.id === edge.toNodeId && node.type === CanvasNodeType.Config)).map((edge) => edge.toNodeId);
    const queue = [...targetIds, ...recipients];
    const reachable = new Set(queue);
    while (queue.length) {
        const target = queue.shift()!;
        for (const edge of connections) if (edge.toNodeId === target && !reachable.has(edge.fromNodeId)) { reachable.add(edge.fromNodeId); queue.push(edge.fromNodeId); }
    }
    const sources = new Map<string, CanvasNodeData>();
    for (const node of nodes) {
        if (!reachable.has(node.id) || node.type !== CanvasNodeType.MediaConversion || node.metadata?.mediaConversion?.status !== "completed") continue;
        const incoming = connections.filter((edge) => edge.toNodeId === node.id);
        const source = incoming.length === 1 ? nodes.find((item) => item.id === incoming[0].fromNodeId) : undefined;
        if (source && resourceIdFromStorageKey(source.metadata?.storageKey)) sources.set(source.id, source);
    }
    if (!sources.size) return nodes;
    const normalized = normalizeTeamCanvasProject({ nodes: [...sources.values()], connections: [] } as unknown as CanvasProject, true).nodes;
    const savedSources = new Map(normalized.map((node) => [node.id, node]));
    return nodes.map((node) => {
        const savedNode = savedSources.get(node.id);
        if (savedNode) return savedNode;
        const state = node.metadata?.mediaConversion;
        if (!reachable.has(node.id) || node.type !== CanvasNodeType.MediaConversion || state?.status !== "completed") return node;
        const incoming = connections.filter((edge) => edge.toNodeId === node.id);
        if (incoming.length !== 1) return node;
        const source = sources.get(incoming[0].fromNodeId), savedSource = savedSources.get(incoming[0].fromNodeId);
        if (!source || !savedSource) return node;
        const original = mediaConversionSourceFingerprint(source), saved = mediaConversionSourceFingerprint(savedSource);
        if (state.sourceFingerprint !== original && state.sourceFingerprint !== saved) return node;
        return state.sourceFingerprint === saved ? node : { ...node, metadata: { ...node.metadata, mediaConversion: { ...state, sourceFingerprint: saved } } };
    });
}

export function isTeamDrawingImage(node: CanvasNodeData) {
    const metadata = node.metadata;
    return node.type === CanvasNodeType.Drawing && Boolean(metadata?.drawingId) && Number.isSafeInteger(metadata?.drawingRevision)
        && (metadata?.drawingRevision || 0) > 0 && Number.isSafeInteger(metadata?.drawingShapeCount) && (metadata?.drawingShapeCount || 0) > 0
        && metadata?.drawingPageCount === 1 && specialReferenceReady(metadata);
}

export async function verifyTeamDrawingReferences(session: TeamCanvasSession, nodes: CanvasNodeData[], ids: string[], guard: TeamDrawingExportGuard, signal: AbortSignal) {
    const check = () => { signal.throwIfAborted(); requireCurrentTeamCanvasSession(session); guard.assertHeld(); };
    const scope = getActiveUserScope();
    const store = localForageInstance(DRAWING_DOCUMENTS_STORE_NAME);
    for (const id of ids) {
        check();
        const node = nodes.find((item) => item.id === id);
        if (!node || !isTeamDrawingImage(node)) throw new Error("绘图尚未确认保存，请先保存绘图");
        const metadata = node.metadata!;
        const drawingId = metadata.drawingId!;
        const raw = await store.getItem<unknown>(`${scope}:${session.canvasId}:${drawingId}`);
        check();
        if (raw != null && (typeof raw !== "object" || Array.isArray(raw))) throw new Error("绘图本地记录损坏，请先核对草稿");
        const cache = raw as { version?: unknown; draft?: unknown; removedGeneration?: unknown; committed?: { version?: unknown; engine?: unknown; revision?: unknown; snapshot?: unknown } } | null;
        if (cache && (cache.version !== 3 || cache.draft != null || cache.removedGeneration)) throw new Error("绘图有未保存草稿或待处理操作，请先处理后生成");
        const { drawing } = await getCanvasDrawing(session.canvasId, drawingId, { signal }, guard);
        check();
        const render = drawing.render;
        if (drawing.revision !== metadata.drawingRevision || drawing.shapeCount !== metadata.drawingShapeCount || drawing.pageCount !== metadata.drawingPageCount || !render?.resourceId || !render.pageId || !Number.isSafeInteger(render.width) || (render.width || 0) < 1 || !Number.isSafeInteger(render.height) || (render.height || 0) < 1 || render.mimeType !== "image/png" || render.background !== "white" || (render.storageKey && render.storageKey !== `resource:${render.resourceId}`)) throw new Error("绘图已变化或生成图未确认，请保存后重新报价");
        const committed = cache?.committed;
        if (committed && (committed.version !== 2 || committed.engine !== "excalidraw" || !Number.isSafeInteger(committed.revision) || Number(committed.revision) > drawing.revision || (committed.revision === drawing.revision && canonicalize(committed.snapshot) !== canonicalize(drawing.snapshot)))) throw new Error("绘图本地记录与团队版本不一致，请先核对绘图");
    }
}
