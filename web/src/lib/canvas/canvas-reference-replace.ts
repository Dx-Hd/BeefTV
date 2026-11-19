import { nanoid } from "nanoid";

import { writeCanvasNodePrompt } from "@/lib/canvas/canvas-node-prompt";
import { replaceCanvasReferenceToken } from "@/lib/canvas/canvas-reference-issues";
import { applyCanvasConnectionPromptSync, buildCanvasNodeMentionReferenceMap, buildOrderedCanvasResourceReferences, canvasNodeMentionToken, replaceCanvasReferenceMentions } from "@/lib/canvas/canvas-resource-references";
import { CanvasNodeType, type CanvasConnection, type CanvasNodeData } from "@/types/canvas";

export type CanvasReferenceReplaceTarget = {
    id: string;
    nodeId?: string;
    assetId?: string;
    label?: string;
    title?: string;
};

export type CanvasReferenceReplaceResult = {
    nodes: CanvasNodeData[];
    connections: CanvasConnection[];
    notice: string | null;
};

/** Replace a node or asset binding and synchronize every prompt affected by the changed edges. */
export function replaceCanvasNodeReference(
    nodes: CanvasNodeData[],
    connections: CanvasConnection[],
    targetNodeId: string,
    oldReference: CanvasReferenceReplaceTarget,
    sourceNodeId: string,
    createId: () => string = () => nanoid(),
): CanvasReferenceReplaceResult {
    const unchanged = { nodes, connections, notice: null };
    const target = nodes.find((node) => node.id === targetNodeId);
    const assetMatch = /^@\[asset:([^\]\s]+)\]$/.exec(sourceNodeId);
    const assetId = assetMatch?.[1];
    const sourceNode = assetId ? undefined : nodes.find((node) => node.id === sourceNodeId);
    if (!target || target.metadata?.locked || (!assetId && (!sourceNode || sourceNode.id === targetNodeId || !buildOrderedCanvasResourceReferences([sourceNode]).length))) return unchanged;
    if ((assetId && assetId === oldReference.assetId) || (sourceNode && sourceNode.id === oldReference.nodeId)) return unchanged;
    if (!oldReference.assetId && !oldReference.nodeId) return unchanged;

    const configNode = connections
        .filter((connection) => connection.fromNodeId === targetNodeId)
        .map((connection) => nodes.find((node) => node.id === connection.toNodeId))
        .find((node) => node?.type === CanvasNodeType.Config);
    const configId = configNode?.id;
    const oldEdges = connections.filter((edge) => oldReference.nodeId && edge.fromNodeId === oldReference.nodeId && (edge.toNodeId === targetNodeId || edge.toNodeId === configId));
    const configHasInputs = Boolean(configId && connections.some((edge) => edge.toNodeId === configId && edge.fromNodeId !== targetNodeId && buildOrderedCanvasResourceReferences(nodes.filter((node) => node.id === edge.fromNodeId)).length));
    const targetHasInputs = connections.some((edge) => edge.toNodeId === targetNodeId && buildOrderedCanvasResourceReferences(nodes.filter((node) => node.id === edge.fromNodeId)).length);
    const receiverId = oldEdges[0]?.toNodeId || (configId && (configHasInputs || !targetHasInputs) ? configId : targetNodeId);
    if (nodes.find((node) => node.id === receiverId)?.metadata?.locked) return unchanged;

    const removedIds = new Set(oldEdges.map((edge) => edge.id));
    const retained = connections.filter((edge) => !removedIds.has(edge.id));
    if (sourceNode) {
        const pending = [receiverId];
        const visited = new Set<string>();
        while (pending.length) {
            const id = pending.pop()!;
            if (id === sourceNode.id) return unchanged;
            if (visited.has(id)) continue;
            visited.add(id);
            pending.push(...retained.filter((edge) => edge.fromNodeId === id).map((edge) => edge.toNodeId));
        }
    }

    let nextConnections = connections;
    if (oldEdges.length || sourceNode) {
        const alreadyConnected = sourceNode && retained.some((edge) => edge.fromNodeId === sourceNode.id && edge.toNodeId === receiverId);
        let inserted = false;
        nextConnections = connections.flatMap((edge) => {
            if (!removedIds.has(edge.id)) return [edge];
            if (!inserted && sourceNode && !alreadyConnected) {
                inserted = true;
                return [{ ...edge, fromNodeId: sourceNode.id }];
            }
            return [];
        });
        if (sourceNode && !alreadyConnected && !inserted) nextConnections.push({ id: createId(), fromNodeId: sourceNode.id, toNodeId: receiverId });
    }

    const previousMap = buildCanvasNodeMentionReferenceMap(nodes, connections);
    const nextMap = buildCanvasNodeMentionReferenceMap(nodes, nextConnections);
    if (sourceNode && !nextMap.get(targetNodeId)?.some((reference) => reference.nodeId === sourceNode.id)) return unchanged;
    const replacement = assetId ? `@[asset:${assetId}]` : canvasNodeMentionToken(sourceNode!.id);
    const oldAssetToken = oldReference.assetId ? `@[asset:${oldReference.assetId}]` : "";
    const sharedAsset = Boolean(oldAssetToken && configNode && (configNode.metadata?.composerContent ?? configNode.metadata?.prompt ?? "").includes(oldAssetToken));
    const sharedConfigSources = new Set(sharedAsset ? connections.filter((edge) => edge.toNodeId === configId).map((edge) => edge.fromNodeId) : []);
    let marker = "@[canvas-reference-replacement]";
    while (nodes.some((node) => (node.metadata?.composerContent ?? node.metadata?.prompt ?? "").includes(marker))) marker += "_";

    let preparedNodes = nodes.map((node) => {
        const previousReferences = previousMap.get(node.id) || [];
        const oldNodeReference = oldReference.nodeId ? previousReferences.find((reference) => reference.nodeId === oldReference.nodeId) : undefined;
        const oldStillConnected = oldReference.nodeId && nextMap.get(node.id)?.some((reference) => reference.nodeId === oldReference.nodeId);
        const affectedByEdge = Boolean(oldNodeReference && !oldStillConnected);
        const affectedByExplicitReference = node.id === targetNodeId || (sharedAsset && (node.id === configId || sharedConfigSources.has(node.id)));
        if (!affectedByEdge && !affectedByExplicitReference) return node;
        const prompt = node.metadata?.composerContent ?? node.metadata?.prompt ?? "";
        let nextPrompt = prompt;
        if (oldReference.assetId) {
            nextPrompt = replaceCanvasReferenceToken(prompt, `@[asset:${oldReference.assetId}]`, marker);
        } else if (oldNodeReference || node.id === targetNodeId) {
            const reference = oldNodeReference || { nodeId: oldReference.nodeId };
            const uniqueTitle = oldNodeReference?.title && previousReferences.filter((item) => item.title === oldNodeReference.title).length === 1 ? oldNodeReference.title : undefined;
            nextPrompt = replaceCanvasReferenceMentions(prompt, { ...reference, title: uniqueTitle }, marker);
        }
        let nextNode = nextPrompt === prompt ? node : writeCanvasNodePrompt(node, nextPrompt);
        const metadata = nextNode.metadata;
        if (oldReference.nodeId && metadata && (affectedByEdge || node.id === targetNodeId)) {
            const newNodeId = sourceNode && nextMap.get(node.id)?.some((reference) => reference.nodeId === sourceNode.id) ? sourceNode.id : undefined;
            const replaceId = (id: string | undefined) => id === oldReference.nodeId ? newNodeId : id;
            const replaceIds = (ids: string[] | undefined) => ids?.includes(oldReference.nodeId!) ? [...new Set(ids.map(replaceId).filter((id): id is string => Boolean(id)))] : ids;
            const frameKeys = ["videoStartFrameNodeId", "videoEndFrameNodeId", "videoMiddleFrameNodeId"] as const;
            const replacedFrame = frameKeys.find((key) => metadata[key] === oldReference.nodeId);
            const frameIds = Object.fromEntries(frameKeys.map((key) => [key, newNodeId && replacedFrame && key !== replacedFrame && (metadata[key] === newNodeId || metadata[key] === oldReference.nodeId) ? undefined : replaceId(metadata[key])])) as Record<typeof frameKeys[number], string | undefined>;
            nextNode = { ...nextNode, metadata: {
                ...metadata,
                ...frameIds,
                ...(metadata.videoMiddleFrameNodeId && !frameIds.videoMiddleFrameNodeId ? { videoMiddleFrameTime: undefined } : null),
                videoReferenceOrder: replaceIds(metadata.videoReferenceOrder),
                referenceAssetNodeIds: replaceIds(metadata.referenceAssetNodeIds),
            } };
        }
        return nextNode;
    });
    preparedNodes = applyCanvasConnectionPromptSync(nodes, connections, preparedNodes, nextConnections);
    const nextNodes = preparedNodes.map((node) => {
        const prompt = node.metadata?.composerContent ?? node.metadata?.prompt ?? "";
        return prompt.includes(marker) ? writeCanvasNodePrompt(node, prompt.split(marker).join(replacement)) : node;
    });
    const nextLabel = sourceNode?.title || "素材库素材";
    return { nodes: nextNodes, connections: nextConnections, notice: `已将参考素材「${oldReference.label || oldReference.title || "素材"}」替换为「${nextLabel}」，提示词已同步更新` };
}
