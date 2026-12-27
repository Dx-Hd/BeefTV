import { CanvasNodeType, type CanvasConnection, type CanvasNodeData, type StoryboardRow } from "@/types/canvas";
import {
    compositionMatches, includedVideoIds, requiredShotCount, storyboardComposition,
    type StoryboardVideoChoice, type VideoCompositionPlan,
} from "./canvas-storyboard-composition";

export type StoryboardPipelineItemState = "missing" | "idle" | "loading" | "success" | "error";

export type StoryboardPipelineStage = {
    total: number;
    created: number;
    success: number;
    failed: number;
    loading: number;
    incomplete: number;
    nodeIds: string[];
};

export type StoryboardPipelineRow = {
    row: StoryboardRow;
    imageNode?: CanvasNodeData;
    imageState: StoryboardPipelineItemState;
    videoNode?: CanvasNodeData;
    videoState: StoryboardPipelineItemState;
    composition: StoryboardVideoChoice;
};

export type StoryboardFinalStage = StoryboardPipelineStage & {
    state: "none" | "preview" | "stale" | "complete";
    included: number;
    required: number;
    currentNodeId?: string;
};

export type CanvasStoryboardPipelineProgress = {
    rows: StoryboardPipelineRow[];
    images: StoryboardPipelineStage;
    videos: StoryboardPipelineStage;
    final: StoryboardFinalStage;
    composition: VideoCompositionPlan;
    successfulVideoNodeIds: string[];
    finalNodeIds: string[];
};

export function deriveStoryboardPipelineProgress(scriptNode: CanvasNodeData, nodes: CanvasNodeData[], connections: CanvasConnection[]): CanvasStoryboardPipelineProgress {
    const rows = scriptNode.metadata?.storyboard?.rows || [];
    const nodeById = new Map(nodes.map((node) => [node.id, node]));
    const { plan, choices } = storyboardComposition(scriptNode, nodeById);
    const pipelineRows = rows.map((row, index): StoryboardPipelineRow => {
        const imageNode = row.imageNodeId ? nodeById.get(row.imageNodeId) : undefined;
        const videoNode = row.videoNodeId ? nodeById.get(row.videoNodeId) : undefined;
        return {
            row,
            imageNode: imageNode?.type === CanvasNodeType.Image ? imageNode : undefined,
            imageState: nodePipelineState(imageNode, CanvasNodeType.Image),
            videoNode: videoNode?.type === CanvasNodeType.Video ? videoNode : undefined,
            videoState: nodePipelineState(videoNode, CanvasNodeType.Video),
            composition: choices[index],
        };
    });
    const successfulVideoNodeIds = includedVideoIds(plan);
    const final = summarizeFinalStage(plan, nodes, connections, pipelineRows, successfulVideoNodeIds);
    return {
        rows: pipelineRows,
        images: summarizeStage(pipelineRows.map((item) => ({ state: item.imageState, node: item.imageNode })), rows.length),
        videos: summarizeStage(pipelineRows.map((item) => ({ state: item.videoState, node: item.videoNode })), rows.length),
        composition: plan,
        final,
        successfulVideoNodeIds,
        finalNodeIds: final.nodeIds,
    };
}

function nodePipelineState(node: CanvasNodeData | undefined, expectedType: CanvasNodeType): StoryboardPipelineItemState {
    if (!node || node.type !== expectedType) return "missing";
    if (node.metadata?.status === "success" && (node.metadata.content || node.metadata.storageKey)) return "success";
    if (node.metadata?.status === "loading") return "loading";
    if (node.metadata?.status === "error") return "error";
    return "idle";
}

function summarizeStage(items: Array<{ state: StoryboardPipelineItemState; node?: CanvasNodeData }>, total: number): StoryboardPipelineStage {
    const success = items.filter((item) => item.state === "success").length;
    const failed = items.filter((item) => item.state === "error").length;
    const loading = items.filter((item) => item.state === "loading").length;
    const created = items.filter((item) => Boolean(item.node)).length;
    return {
        total,
        created,
        success,
        failed,
        loading,
        incomplete: Math.max(0, total - success),
        nodeIds: items.flatMap((item) => item.node ? [item.node.id] : []),
    };
}

function summarizeFinalStage(plan: VideoCompositionPlan, nodes: CanvasNodeData[], connections: CanvasConnection[], rows: StoryboardPipelineRow[], ids: string[]): StoryboardFinalStage {
    const required = requiredShotCount(plan);
    const included = ids.length;
    const sourceIds = new Set([plan.storyboardNodeId, ...ids, ...rows.map((item) => item.videoNode?.id)]);
    const linked = new Set(connections.filter((c) => sourceIds.has(c.fromNodeId)).map((c) => c.toNodeId));
    const candidates = nodes.filter((node) => {
        if (node.type !== CanvasNodeType.Video || node.metadata?.workflowKind !== "final") return false;
        const receipt = node.metadata.videoComposition;
        if (receipt) return receipt.storyboardNodeId === plan.storyboardNodeId;
        return linked.has(node.id) || node.metadata.videoMergeSourceNodeIds?.some((id) => sourceIds.has(id));
    });
    const outputs = candidates.filter((node) => nodePipelineState(node, CanvasNodeType.Video) === "success");
    const current = included > 0 && outputs.find(({ metadata }) => {
        if (!metadata) return false;
        const sources = metadata.videoMergeSourceNodeIds;
        if (!Array.isArray(sources) || sources.length !== included || !sources.every((id, i) => id === ids[i])) return false;
        // A legacy ordered list can account for a partial preview, but cannot
        // prove a final cut used today's versions, edits and audio tracks.
        return metadata.videoComposition
            ? compositionMatches(metadata.videoComposition, plan, metadata)
            : included < required;
    });
    const state = current ? included === required ? "complete" : "preview" : outputs.length ? "stale" : "none";
    const success = state === "complete" ? 1 : 0;
    const loading = !success && candidates.some((node) => node.metadata?.status === "loading") ? 1 : 0;
    const failed = !success && !loading && candidates.some((node) => node.metadata?.status === "error") ? 1 : 0;
    const total = rows.length || candidates.length ? 1 : 0;
    return {
        state, required, included, currentNodeId: current ? current.id : undefined,
        total, created: candidates.length ? 1 : 0, success, failed, loading, incomplete: total - success,
        nodeIds: candidates.map((node) => node.id),
    };
}

export function storyboardMergeAction(stage: StoryboardFinalStage) {
    if (stage.state === "complete") return { label: "正式成片已完成", disabled: true };
    if (!stage.included) return { label: stage.required ? "合成成片（暂无可用视频）" : "合成成片（未选用镜头）", disabled: true };
    const verb = stage.state === "stale" || stage.state === "preview" ? "重新合成" : "合成";
    const target = stage.included < stage.required ? `部分预览（${stage.included}/${stage.required} 镜）` : `正式成片（${stage.included} 镜）`;
    return { label: verb + target, disabled: Boolean(stage.loading) };
}

export function pipelineStatusLabel(stage: StoryboardPipelineStage | StoryboardFinalStage) {
    if ("state" in stage) {
        if (stage.state === "preview") return "部分预览";
        if (stage.state === "stale") return "待更新";
        if (stage.state === "complete") return "正式成片";
    }
    if (!stage.total) return "待开始";
    if (stage.success >= stage.total) return "已完成";
    if (stage.loading) return `${stage.success}/${stage.total} · 进行中`;
    if (stage.failed) return `${stage.success}/${stage.total} · 失败 ${stage.failed}`;
    if (stage.created) return `${stage.success}/${stage.total} · 已创建 ${stage.created}`;
    return `0/${stage.total}`;
}
