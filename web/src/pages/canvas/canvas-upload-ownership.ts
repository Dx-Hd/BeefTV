import { useCallback, useLayoutEffect, useRef, type Dispatch, type SetStateAction } from "react";
import { canvasOwnerEpochMatches, type CanvasOwnerEpoch, type CanvasOwnerLifetime } from "@/pages/canvas/canvas-owner-epoch";
import type { CanvasNodeAssetResult, EnsureCanvasNodeAssetOptions } from "@/services/project-asset-sync";
import { connectAndAppendCanvasResourceMention } from "@/lib/canvas/canvas-text-mention";
import { CanvasNodeType, type CanvasConnection, type CanvasNodeData } from "@/types/canvas";

export function connectUploadedVideoReferences(nodes: CanvasNodeData[], connections: CanvasConnection[], targetId: string, sourceIds: string[], createId: () => string) {
    let nextNodes = nodes;
    let nextConnections = connections;
    let linkedCount = 0;
    for (const sourceId of sourceIds) {
        const target = nextNodes.find((node) => node.id === targetId);
        const source = nextNodes.find((node) => node.id === sourceId);
        if (target?.type !== CanvasNodeType.Video || !source || ![CanvasNodeType.Image, CanvasNodeType.Video, CanvasNodeType.Audio].includes(source.type as CanvasNodeType)) continue;
        try {
            const linked = connectAndAppendCanvasResourceMention(nextNodes, nextConnections, targetId, sourceId, createId());
            nextNodes = linked.nodes;
            nextConnections = linked.connections;
            linkedCount += 1;
        } catch {
            // Keep the uploaded node available for manual recovery.
        }
    }
    return { nodes: nextNodes, connections: nextConnections, linkedCount };
}

export type OwnedCanvasUploadGuard = {
    owner: CanvasOwnerEpoch;
    signal: AbortSignal;
    abort: () => void;
    alive: () => boolean;
    suppress: (error?: unknown) => boolean;
};

export type PersistOwnedCanvasUploadNodeInput = {
    owner: CanvasOwnerEpoch;
    getLiveCanvasId: () => string;
    getLiveLifetime?: () => number;
    mounted?: () => boolean;
    canvasId: string;
    domainProjectId?: string;
    node: CanvasNodeData;
    signal?: AbortSignal;
    source?: EnsureCanvasNodeAssetOptions["source"];
    category?: EnsureCanvasNodeAssetOptions["category"];
};

export type PersistOwnedCanvasUploadNodeResult = {
    applied: boolean;
    confirmed: boolean;
    assetId?: string;
    linkedToProject?: boolean;
    error?: unknown;
};

export type PersistOwnedCanvasUploadNodeDeps = {
    ensureCanvasNodeAsset: (options: EnsureCanvasNodeAssetOptions) => Promise<CanvasNodeAssetResult>;
    setNodes: (updater: (current: CanvasNodeData[]) => CanvasNodeData[]) => void;
    nodesRef?: { current: CanvasNodeData[] };
    invalidateProject?: (projectId: string) => Promise<void>;
    warn?: (message: string) => void;
};

function isAbortError(error: unknown) {
    return error instanceof Error && error.name === "AbortError";
}

export function isOwnedCanvasUploadStop(error: unknown) {
    return isAbortError(error);
}

export function ownedCanvasUploadMatches(input: {
    owner: CanvasOwnerEpoch;
    liveCanvasId: string;
    liveLifetime?: number;
    mounted?: boolean;
    signal?: AbortSignal;
}) {
    if (input.mounted === false) return false;
    if (input.signal?.aborted) return false;
    return canvasOwnerEpochMatches(input.owner, input.liveCanvasId, undefined, input.liveLifetime);
}

export function shouldSuppressOwnedCanvasCallback(
    error: unknown | undefined,
    input: {
        owner: CanvasOwnerEpoch;
        liveCanvasId: string;
        liveLifetime?: number;
        mounted?: boolean;
        signal?: AbortSignal;
    },
) {
    if (!ownedCanvasUploadMatches(input)) return true;
    if (error === undefined) return false;
    return isOwnedCanvasUploadStop(error);
}

export function createOwnedCanvasUploadGuard(input: {
    lifetime: CanvasOwnerLifetime;
    canvasId: string;
    getLiveCanvasId: () => string;
    mounted?: () => boolean;
}): OwnedCanvasUploadGuard {
    const owner = input.lifetime.capture(input.canvasId);
    const controller = new AbortController();
    const alive = () => {
        const matches = ownedCanvasUploadMatches({
            owner,
            liveCanvasId: input.getLiveCanvasId(),
            liveLifetime: input.lifetime.current(),
            mounted: input.mounted?.(),
            signal: controller.signal,
        });
        if (!matches) controller.abort();
        return matches;
    };
    return { owner,
        signal: controller.signal,
        abort: () => controller.abort(),
        alive,
        suppress(error) {
            if (!alive()) return true;
            return error !== undefined && isOwnedCanvasUploadStop(error);
        },
    };
}

export function useCanvasUploadPermission(input: {
    readOnly: boolean;
    lifetime: CanvasOwnerLifetime;
    canvasId: string;
    canvasIdRef: { current: string };
    mountedRef: { current: boolean };
    setNodes: Dispatch<SetStateAction<CanvasNodeData[]>>;
    setConnections: Dispatch<SetStateAction<CanvasConnection[]>>;
}) {
    const { readOnly, lifetime, canvasId, canvasIdRef, mountedRef } = input;
    const readOnlyRef = useRef(readOnly);
    const permissionRef = useRef(new AbortController());
    useLayoutEffect(() => {
        readOnlyRef.current = readOnly;
        if (readOnly) {
            lifetime.invalidate();
            permissionRef.current.abort();
        } else if (permissionRef.current.signal.aborted) {
            permissionRef.current = new AbortController();
        }
    }, [lifetime, readOnly]);
    const createUploadGuard = useCallback(() => {
        const guard = createOwnedCanvasUploadGuard({
            lifetime, canvasId, getLiveCanvasId: () => canvasIdRef.current, mounted: () => mountedRef.current,
        });
        const signal = AbortSignal.any([guard.signal, permissionRef.current.signal]);
        return {
            ...guard,
            signal,
            alive: () => !readOnlyRef.current && !signal.aborted && guard.alive(),
            suppress: (error?: unknown) => signal.aborted || readOnlyRef.current || guard.suppress(error),
        };
    }, [canvasId, canvasIdRef, lifetime, mountedRef]);
    const setNodes = useCallback<Dispatch<SetStateAction<CanvasNodeData[]>>>((update) => {
        const epoch = lifetime.current();
        if (readOnlyRef.current) return;
        input.setNodes((current) => readOnlyRef.current || epoch !== lifetime.current()
            ? current : typeof update === "function" ? update(current) : update);
    }, [input.setNodes, lifetime]);
    const setConnections = useCallback<Dispatch<SetStateAction<CanvasConnection[]>>>((update) => {
        const epoch = lifetime.current();
        if (readOnlyRef.current) return;
        input.setConnections((current) => readOnlyRef.current || epoch !== lifetime.current()
            ? current : typeof update === "function" ? update(current) : update);
    }, [input.setConnections, lifetime]);
    return { readOnlyRef, createUploadGuard, setNodes, setConnections };
}

export async function persistOwnedCanvasUploadNode(
    input: PersistOwnedCanvasUploadNodeInput,
    deps: PersistOwnedCanvasUploadNodeDeps,
): Promise<PersistOwnedCanvasUploadNodeResult> {
    const abandoned: PersistOwnedCanvasUploadNodeResult = { applied: false, confirmed: false };
    const stillOwned = () => ownedCanvasUploadMatches({
        owner: input.owner,
        liveCanvasId: input.getLiveCanvasId(),
        liveLifetime: input.getLiveLifetime?.(),
        mounted: input.mounted?.(),
        signal: input.signal,
    });
    if (!stillOwned()) return abandoned;
    try {
        const result = await deps.ensureCanvasNodeAsset({
            canvasId: input.owner.canvasId,
            domainProjectId: input.domainProjectId,
            node: input.node,
            source: input.source ?? "canvas-upload",
            category: input.category,
            signal: input.signal,
        });
        if (!stillOwned()) return { ...abandoned, assetId: result.assetId };
        const stampAssetId = (current: CanvasNodeData[]) => current.map((item) => (
            item.id === input.node.id
                ? { ...item, metadata: { ...item.metadata, assetId: result.assetId } }
                : item
        ));
        if (deps.nodesRef) {
            deps.nodesRef.current = stampAssetId(deps.nodesRef.current);
        }
        deps.setNodes((current) => {
            if (!stillOwned()) return current;
            const next = stampAssetId(current);
            if (deps.nodesRef) deps.nodesRef.current = next;
            return next;
        });
        if (result.confirmed && input.domainProjectId) {
            await deps.invalidateProject?.(input.domainProjectId);
            if (!stillOwned()) return { applied: true, confirmed: false, assetId: result.assetId, linkedToProject: result.linkedToProject };
        }
        return { applied: true, confirmed: result.confirmed, assetId: result.assetId, linkedToProject: result.linkedToProject };
    } catch (error) {
        if (shouldSuppressOwnedCanvasCallback(error, {
            owner: input.owner,
            liveCanvasId: input.getLiveCanvasId(),
            liveLifetime: input.getLiveLifetime?.(),
            mounted: input.mounted?.(),
            signal: input.signal,
        })) {
            return abandoned;
        }
        deps.warn?.(error instanceof Error ? `媒体已添加到画布，但素材同步失败：${error.message}` : "媒体已添加到画布，但素材同步失败");
        return { ...abandoned, error };
    }
}
