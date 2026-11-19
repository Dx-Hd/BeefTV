import { bindCanvasNodeResourceAsset, canvasNodeResourceId, canvasNodesMissingResourceAssetBinding } from "@/lib/canvas/canvas-node-asset";
import { http } from "@/services/api/request";
import type { CanvasNodeAssetResult } from "@/services/project-asset-sync";
import { readTeamCanvasProject } from "@/services/team-canvas-repository";
import { getTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import type { CanvasConnection, CanvasNodeData } from "@/types/canvas";

export class CanvasMediaPersistUnconfirmedError extends Error {
    constructor() {
        super("素材还没有保存完成，无法写入画布，请稍后重试");
        this.name = "CanvasMediaPersistUnconfirmedError";
    }
}

export class CanvasMediaReadbackUnconfirmedError extends Error {
    constructor(cause?: unknown) {
        super("媒体结果已提交团队画布，但回读暂未确认；请重新打开画布核对，已上传素材已保留。", { cause });
        this.name = "CanvasMediaReadbackUnconfirmedError";
    }
}

export class CanvasMediaReadbackConflictError extends Error {
    constructor() {
        super("媒体结果已提交，但回读时节点或素材已变化；请核对团队画布，已上传素材已保留。");
        this.name = "CanvasMediaReadbackConflictError";
    }
}

function throwIfAborted(signal?: AbortSignal) {
    if (signal?.aborted) throw new DOMException("Aborted", "AbortError");
}

export async function readTeamCanvasMediaProject(
    session: TeamCanvasSession,
    canvasId: string,
    committedRevision: number,
    mediaNodes: CanvasNodeData[],
    assetIds: ReadonlyMap<string, string>,
    signal?: AbortSignal,
) {
    const assertCurrent = () => {
        throwIfAborted(signal);
        if (getTeamCanvasSession() !== session) throw new DOMException("Aborted", "AbortError");
    };
    assertCurrent();
    let project;
    try {
        project = await readTeamCanvasProject(session, canvasId);
    } catch (error) {
        assertCurrent();
        throw new CanvasMediaReadbackUnconfirmedError(error);
    }
    assertCurrent();
    if (!Number.isSafeInteger(committedRevision) || committedRevision < 1 || project.revision! < committedRevision) {
        throw new CanvasMediaReadbackUnconfirmedError();
    }
    for (const node of mediaNodes) {
        const matches = project.nodes.filter((item) => item.id === node.id);
        const saved = matches[0];
        const resourceId = canvasNodeResourceId(node);
        const assetId = assetIds.get(node.id);
        if (matches.length !== 1 || saved.type !== node.type || !resourceId || !assetId || canvasNodeResourceId(saved) !== resourceId || saved.metadata?.assetId !== assetId) {
            throw new CanvasMediaReadbackConflictError();
        }
    }
    return project;
}

export async function readSavedCanvasMediaProject(
    canvasId: string,
    session: TeamCanvasSession | undefined,
    committedRevision: number,
    mediaNodes: CanvasNodeData[],
    assetIds: ReadonlyMap<string, string>,
    signal?: AbortSignal,
) {
    if (session) return readTeamCanvasMediaProject(session, canvasId, committedRevision, mediaNodes, assetIds, signal);
    throwIfAborted(signal);
    if (getTeamCanvasSession()) throw new DOMException("Aborted", "AbortError");
    const { project } = await http.get<{ project: { nodes: CanvasNodeData[] } }>(`/canvas-projects/${encodeURIComponent(canvasId)}`, { signal });
    throwIfAborted(signal);
    if (getTeamCanvasSession()) throw new DOMException("Aborted", "AbortError");
    return project;
}

function isPersistStop(error: unknown) {
    return (error instanceof Error && error.name === "AbortError") || error instanceof CanvasMediaPersistUnconfirmedError;
}

export type PersistOwnedCanvasMediaNodesInput = {
    canvasId: string;
    domainProjectId?: string;
    mediaNodes: CanvasNodeData[];
    mediaConnections?: CanvasConnection[];
    signal?: AbortSignal;
};

export type PersistOwnedCanvasMediaNodesStore = {
    nodes: CanvasNodeData[];
    connections: CanvasConnection[];
};

export type PersistOwnedCanvasMediaNodesDeps = {
    ensureCanvasNodeAsset: (options: {
        canvasId: string;
        domainProjectId?: string;
        node: CanvasNodeData;
        source: "canvas-manual";
        signal?: AbortSignal;
    }) => Promise<CanvasNodeAssetResult>;
    getStoredProject: (canvasId: string) => PersistOwnedCanvasMediaNodesStore | undefined;
    hasProject: (canvasId: string) => boolean;
    openProject?: (canvasId: string) => Promise<unknown>;
    updateProject: (canvasId: string, patch: PersistOwnedCanvasMediaNodesStore) => void;
    flushPersistence: () => Promise<void>;
    syncSnapshot?: (canvasId: string, patch: PersistOwnedCanvasMediaNodesStore) => Promise<unknown>;
    readSavedProject?: (canvasId: string, assetIds: ReadonlyMap<string, string>) => Promise<{ nodes: CanvasNodeData[] } | undefined>;
    assertOwnership?: () => void;
    setNodes: (updater: (current: CanvasNodeData[]) => CanvasNodeData[]) => void;
    getLiveProjectId: () => string;
    getLiveNodes: () => CanvasNodeData[];
    getLiveConnections: () => CanvasConnection[];
    isLocalWorkspace: () => boolean;
    warn?: (message: string, kind?: "readback-unconfirmed") => void;
    error?: (message: string, error: unknown) => void;
};

export async function persistOwnedCanvasMediaNodes(
    input: PersistOwnedCanvasMediaNodesInput,
    deps: PersistOwnedCanvasMediaNodesDeps,
): Promise<Map<string, string>> {
    const originalProjectId = input.canvasId;
    const mediaConnections = input.mediaConnections ?? [];
    const assetIds = new Map<string, string>();

    const assertPersistOwnership = () => {
        throwIfAborted(input.signal);
        if (deps.getLiveProjectId() !== originalProjectId) {
            throw new DOMException("Aborted", "AbortError");
        }
        deps.assertOwnership?.();
    };

    const persistAsset = async (node: CanvasNodeData, required: boolean) => {
        assertPersistOwnership();
        try {
            const result = await deps.ensureCanvasNodeAsset({
                canvasId: originalProjectId,
                domainProjectId: input.domainProjectId,
                node,
                source: "canvas-manual",
                signal: input.signal,
            });
            assertPersistOwnership();
            if (!result.confirmed) throw new CanvasMediaPersistUnconfirmedError();
            assetIds.set(node.id, result.assetId);
            return result.assetId;
        } catch (error) {
            if (isPersistStop(error)) throw error;
            assertPersistOwnership();
            const details = error instanceof Error ? error.message : "未知错误";
            if (required) {
                deps.warn?.(`已有媒体节点尚未完成素材库绑定，无法保存当前画布：${details}`);
                throw error;
            }
            deps.warn?.(`媒体节点已创建，但素材库写入失败：${details}`);
            return undefined;
        }
    };

    for (const mediaNode of input.mediaNodes) {
        await persistAsset(mediaNode, false);
    }

    assertPersistOwnership();
    const latestNodes = new Map(deps.getLiveNodes().map((node) => [node.id, node]));
    const storedProject = deps.getStoredProject(originalProjectId);
    for (const node of storedProject?.nodes || []) {
        if (!latestNodes.has(node.id)) latestNodes.set(node.id, node);
    }
    for (const mediaNode of input.mediaNodes) {
        const assetId = assetIds.get(mediaNode.id);
        latestNodes.set(mediaNode.id, assetId ? { ...mediaNode, metadata: { ...mediaNode.metadata, assetId } } : mediaNode);
    }
    for (const [id, node] of latestNodes.entries()) {
        if (node.metadata?.assetId) continue;
        const primaryId = node.metadata?.isBatchRoot ? node.metadata.primaryImageId : undefined;
        const primaryNode = primaryId ? latestNodes.get(primaryId) : undefined;
        const primaryAssetId = primaryId ? (assetIds.get(primaryId) || primaryNode?.metadata?.assetId) : undefined;
        const rootResourceId = canvasNodeResourceId(node);
        const primaryResourceId = primaryNode ? canvasNodeResourceId(primaryNode) : "";
        if (primaryAssetId && rootResourceId && primaryResourceId && rootResourceId === primaryResourceId) {
            assetIds.set(id, primaryAssetId);
            latestNodes.set(id, { ...node, metadata: { ...node.metadata, assetId: primaryAssetId } });
        }
    }
    const siblingCandidates = [...latestNodes.values()];
    for (const [id, node] of latestNodes.entries()) {
        if (node.metadata?.assetId) continue;
        const bound = bindCanvasNodeResourceAsset(node, siblingCandidates, []);
        if (bound.metadata?.assetId) {
            assetIds.set(id, bound.metadata.assetId);
            latestNodes.set(id, bound);
        }
    }

    for (const node of canvasNodesMissingResourceAssetBinding([...latestNodes.values()])) {
        const assetId = await persistAsset(node, true);
        if (assetId) latestNodes.set(node.id, { ...node, metadata: { ...node.metadata, assetId } });
    }

    assertPersistOwnership();
    if (assetIds.size > 0) {
        deps.setNodes((current) => current.map((item) => {
            const assetId = assetIds.get(item.id);
            return assetId ? { ...item, metadata: { ...item.metadata, assetId } } : item;
        }));
    }

    assertPersistOwnership();
    if (!deps.hasProject(originalProjectId) && deps.isLocalWorkspace()) {
        await deps.openProject?.(originalProjectId);
        assertPersistOwnership();
    }
    if (!deps.hasProject(originalProjectId)) {
        throw new Error("当前画布未载入本地项目库，无法保存媒体结果");
    }

    assertPersistOwnership();
    const storedAfterOpen = deps.getStoredProject(originalProjectId);
    const latestConnections = new Map((storedAfterOpen?.connections || []).map((connection) => [connection.id, connection]));
    for (const connection of deps.getLiveConnections()) latestConnections.set(connection.id, connection);
    for (const connection of mediaConnections) latestConnections.set(connection.id, connection);
    const snapshot = { nodes: [...latestNodes.values()], connections: [...latestConnections.values()] };
    deps.updateProject(originalProjectId, snapshot);
    try {
        assertPersistOwnership();
        await deps.flushPersistence();
        assertPersistOwnership();
        if (deps.isLocalWorkspace()) {
            await deps.syncSnapshot?.(originalProjectId, snapshot);
            assertPersistOwnership();
            const saved = await deps.readSavedProject?.(originalProjectId, assetIds);
            assertPersistOwnership();
            if (!saved || input.mediaNodes.some((node) => !saved.nodes.some((savedNode) => savedNode.id === node.id))) {
                throw new Error("本地项目库回读校验未包含待保存的媒体节点");
            }
        }
    } catch (error) {
        if (isPersistStop(error)) throw error;
        assertPersistOwnership();
        if (error instanceof CanvasMediaReadbackUnconfirmedError) {
            deps.warn?.(error.message, "readback-unconfirmed");
            return assetIds;
        }
        deps.error?.(`媒体节点保存到本地画布失败：${error instanceof Error ? error.message : "未知错误"}`, error);
        throw error;
    }
    return assetIds;
}
