import { CanvasNodeType, type CanvasConnection, type CanvasNodeData, type CanvasNodeMetadata } from "@/types/canvas";
import type { TeamGenerationAssetSnapshot } from "./team-canvas-generation-assets";

type PreparedFirstFrame = {
    nodes: CanvasNodeData[];
    connections: CanvasConnection[];
    nodeId: string;
    count: number;
    references: { image: string[]; video: string[]; audio: string[] };
};

export function applyPreparedTeamFirstFrame(
    prepared: PreparedFirstFrame,
    source: CanvasNodeData,
    frameId: string,
    prompt: string,
    snapshots: TeamGenerationAssetSnapshot[],
): Pick<PreparedFirstFrame, "nodes" | "connections"> {
    let { nodes, connections } = prepared;
    if (prepared.count !== 1 || prepared.references.image.filter((id) => id === frameId).length !== 1) throw new Error("首帧或生成数量与镜头不一致，请重新选择");
    if (prepared.references.image.some((id) => nodes.find((node) => node.id === id)?.type !== CanvasNodeType.Image)) throw new Error("绘图或转换结果暂不支持团队首帧视频，请先保存为图片");
    if (prepared.nodeId !== source.id) {
        const generated = nodes.find((node) => node.id === prepared.nodeId);
        if (!generated) throw new Error("视频目标无法核对");
        const incoming = connections.filter((edge) => edge.toNodeId === prepared.nodeId);
        const sourceEdges = connections.filter((edge) => edge.toNodeId === source.id);
        connections = connections.filter((edge) => edge.toNodeId !== prepared.nodeId && (edge.toNodeId !== source.id || nodes.find((node) => node.id === edge.fromNodeId)?.type === CanvasNodeType.Script));
        const rowId = sourceEdges.find((edge) => edge.relation === "storyboard-output")?.storyboardRowId;
        const assetIds = new Set(snapshots.map((item) => item.asset.id));
        connections = [...connections, ...incoming.map((edge) => {
            const assetId = (nodes.find((node) => node.id === edge.fromNodeId)?.metadata as CanvasNodeMetadata & { teamGenerationAssetId?: string } | undefined)?.teamGenerationAssetId;
            return { ...edge, toNodeId: source.id, ...(rowId && assetId && assetIds.has(assetId) && !prompt.includes(`@[node:${edge.fromNodeId}]`) ? { relation: "storyboard-asset-reference" as const, storyboardRowId: rowId } : {}) };
        })];
        const metadata = { ...generated.metadata };
        delete metadata.generatedFromNodeId;
        nodes = nodes.filter((node) => node.id !== prepared.nodeId).map((node) => node.id === source.id ? { ...node, metadata: { ...source.metadata, ...metadata } } : node);
    }
    nodes = nodes.map((node) => node.id === source.id ? { ...node, metadata: { ...node.metadata, videoEditOperation: "image_to_video", videoStartFrameNodeId: frameId } } : node);
    return { nodes, connections };
}
