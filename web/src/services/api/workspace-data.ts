import type { Asset } from "@/stores/use-asset-store";
import type { CanvasProject } from "@/stores/canvas/use-canvas-store";
import { guardedTeamDrawingOperation, type TeamDrawingExportGuard } from "@/lib/canvas/canvas-drawing-guard";
import { ApiError, http, compactApiParams, type HttpRequestConfig } from "@/services/api/request";
import { getTeamCanvasSession, requireCurrentTeamCanvasSession } from "@/services/team-canvas-session";

export type AssetFolder = {
    id: string;
    name: string;
    position: number;
    createdAt: string;
    updatedAt: string;
};

export type CanvasLibrarySummary = Pick<CanvasProject, "id" | "workspaceProjectId" | "projectId" | "folderId" | "title" | "revision" | "createdAt" | "updatedAt"> & {
    nodeCount: number;
    previewNodes: CanvasProject["nodes"];
    canvasCount?: number;
    canvasTitle?: string;
};

export function listWorkspaceCanvasProjectsPage(options: {
    page: number; pageSize: number; projectId?: string; query?: string; sort?: string; signal?: AbortSignal;
    groupBy?: "workspace"; workspaceProjectId?: string; folderId?: string;
}) {
    return http.get<{ projects: CanvasLibrarySummary[]; page: number; pageSize: number; total: number; hasMore: boolean }>("/canvas-projects", {
        signal: options.signal,
        params: compactApiParams({ page: options.page, pageSize: options.pageSize, projectId: options.projectId, q: options.query, sort: options.sort,
            groupBy: options.groupBy, folderId: options.folderId, workspaceProjectId: options.workspaceProjectId }),
    });
}

export function listAssetFolders(config?: HttpRequestConfig) {
    return http.get<{ folders: AssetFolder[] }>("/asset-folders", config);
}

export function createAssetFolder(name: string, config?: HttpRequestConfig) {
    return http.post<{ folder: AssetFolder }>("/asset-folders", { name }, config);
}

export function updateAssetFolder(id: string, name: string, config?: HttpRequestConfig) {
    return http.patch<{ folder: AssetFolder }>(`/asset-folders/${encodeURIComponent(id)}`, { name }, config);
}

export function deleteAssetFolder(id: string, config?: HttpRequestConfig) {
    return http.delete<{ id: string }>(`/asset-folders/${encodeURIComponent(id)}`, config);
}

export type CanvasLibraryFolderRecord = {
    id: string;
    name: string;
    coverResourceId?: string;
    createdAt: string;
    updatedAt: string;
};

export type CanvasDrawingRenderRecord = {
    resourceId?: string;
    pageId?: string;
    width?: number;
    height?: number;
    mimeType?: string;
    background?: "white";
    storageKey?: string;
};

export type CanvasDrawingRecord = {
    drawingId: string;
    engine: "excalidraw";
    revision: number;
    snapshot?: unknown;
    shapeCount: number;
    pageCount: number;
    previewResourceId?: string;
    render?: CanvasDrawingRenderRecord;
    createdAt: string;
    updatedAt: string;
};

export function listCanvasLibraryFolders(config?: HttpRequestConfig) {
    return http.get<{ folders: CanvasLibraryFolderRecord[] }>("/canvas-folders", config);
}

export function putCanvasLibraryFolder(id: string, folder: { id: string; name: string; coverResourceId?: string; createdAt?: string; updatedAt?: string }, config?: HttpRequestConfig) {
    return http.put<{ folder: CanvasLibraryFolderRecord }>(`/canvas-folders/${encodeURIComponent(id)}`, { folder }, config);
}

export function deleteCanvasLibraryFolder(id: string, config?: HttpRequestConfig) {
    return http.delete<{ id: string }>(`/canvas-folders/${encodeURIComponent(id)}`, config);
}

function canvasDrawingRequest(canvasId: string, drawingId: string, write: boolean, config?: HttpRequestConfig) {
    const team = getTeamCanvasSession();
    if (team && team.canvasId !== canvasId) throw new Error("请从团队页面打开其他画布");
    if (team && write && team.auth.member.role === "viewer") throw new ApiError("查看成员不能修改绘图", { status: 403 });
    const base = team ? `/team/canvases/${encodeURIComponent(canvasId)}` : `/canvas-projects/${encodeURIComponent(canvasId)}`;
    return {
        path: `${base}/drawings/${encodeURIComponent(drawingId)}`,
        config: team ? { ...config, headers: { ...config?.headers, Authorization: `Bearer ${team.auth.session}` } } : config,
        team,
    };
}

function validateTeamDrawing(record: CanvasDrawingRecord, drawingId: string, revision?: number) {
    if (!record || record.drawingId !== drawingId || record.engine !== "excalidraw" || !Number.isSafeInteger(record.revision) || record.revision < 1 || (revision !== undefined && record.revision !== revision)) {
        throw new Error("团队绘图回执无效，请保留草稿并重新核对");
    }
}

export const getCanvasDrawing = guardedTeamDrawingOperation(async (canvasId: string, drawingId: string, config?: HttpRequestConfig, exportGuard?: TeamDrawingExportGuard) => {
    const request = canvasDrawingRequest(canvasId, drawingId, false, config);
    const result = await http.get<{ drawing: CanvasDrawingRecord }>(request.path, request.config);
    if (request.team) {
        requireCurrentTeamCanvasSession(request.team);
        validateTeamDrawing(result?.drawing, drawingId);
    }
    return result;
}, (...args) => args[2]);

export const putCanvasDrawing = guardedTeamDrawingOperation(async (canvasId: string, drawingId: string, drawing: {
    drawingId: string;
    engine: "excalidraw";
    revision: number;
    snapshot: unknown;
    shapeCount: number;
    pageCount: number;
    previewResourceId?: string;
    render?: CanvasDrawingRenderRecord;
}, config?: HttpRequestConfig) => {
    const request = canvasDrawingRequest(canvasId, drawingId, true, config);
    return http.put<{ drawing: CanvasDrawingRecord }>(request.path, { drawing }, request.config).then((result) => {
        if (request.team) {
            requireCurrentTeamCanvasSession(request.team);
            validateTeamDrawing(result?.drawing, drawingId, drawing.revision + 1);
        }
        return result;
    });
});

export const deleteCanvasDrawing = guardedTeamDrawingOperation(async (canvasId: string, drawingId: string, config?: HttpRequestConfig) => {
    const request = canvasDrawingRequest(canvasId, drawingId, true, config);
    return http.delete<{ id: string }>(request.path, request.config).then((result) => {
        if (request.team) requireCurrentTeamCanvasSession(request.team);
        return result;
    });
});

export function moveAssetsToFolder(assetIds: string[], folderId = "", config?: HttpRequestConfig) {
    return http.patch<{ assetIds: string[]; folderId: string }>("/assets/folder", { assetIds, folderId }, config);
}

export function getWorkspaceAsset(id: string, signal?: AbortSignal, config?: HttpRequestConfig) {
    return http.get<{ asset: Asset }>(`/assets/${encodeURIComponent(id)}`, { signal, ...config });
}

export type WorkspaceAssetSummary = {
    id: string;
    folderId?: string;
    kind?: string;
    category?: string;
    status?: string;
    title: string;
    createdAt: string;
    updatedAt: string;
};

export function putWorkspaceAsset(id: string, asset: Asset, config?: HttpRequestConfig) {
    return http.put<{ asset: WorkspaceAssetSummary }>(`/assets/${encodeURIComponent(id)}`, { asset }, config);
}

export function deleteWorkspaceAssetRecord(id: string, config?: HttpRequestConfig) {
    return http.delete<{ id: string }>(`/assets/${encodeURIComponent(id)}`, config);
}

export type CanvasHistoryEntry = {
    id: string;
    canvasId: string;
    revision: number;
    title: string;
    nodeCount: number;
    connectionCount: number;
    payloadBytes: number;
    reason: "automatic" | "before_restore";
    createdAt: string;
    contentUpdatedAt: string;
};

function canvasHistoryRequest(id: string) {
    const team = getTeamCanvasSession();
    if (team && team.canvasId !== id) throw new Error("请从团队页面打开其他画布");
    return team
        ? { path: `/team/canvases/${encodeURIComponent(id)}/history`, headers: { Authorization: `Bearer ${team.auth.session}` } }
        : { path: `/canvas-projects/${encodeURIComponent(id)}/history`, headers: undefined };
}

export function listCanvasHistory(id: string, signal?: AbortSignal) {
    const request = canvasHistoryRequest(id);
    return http.get<{ snapshots: CanvasHistoryEntry[]; currentRevision: number }>(request.path, { signal, headers: request.headers });
}

export function getCanvasHistoryEntry(id: string, snapshotId: string, signal?: AbortSignal) {
    const request = canvasHistoryRequest(id);
    return http.get<{ snapshot: CanvasHistoryEntry; project: CanvasProject }>(`${request.path}/${encodeURIComponent(snapshotId)}`, { signal, headers: request.headers });
}

export type CanvasHistoryRestoreSummary = Pick<CanvasProject, "id" | "title" | "createdAt" | "updatedAt"> & {
    revision: number;
};

export function restoreCanvasHistory(id: string, snapshotId: string, revision: number, config?: HttpRequestConfig) {
    const request = canvasHistoryRequest(id);
    return http.post<{ project: CanvasHistoryRestoreSummary }>(
        `${request.path}/${encodeURIComponent(snapshotId)}/restore`,
        { revision },
        { ...config, headers: { ...config?.headers, ...request.headers } },
    );
}
