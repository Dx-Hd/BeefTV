import { unzip } from "fflate";

import { createClientId } from "@/lib/client-id";
import { openCanvasArchive } from "@/lib/canvas/canvas-export";
import { isEmbeddedRuntime } from "@/lib/embedded-runtime";
import { APP_STATE_STORE_NAME, localForageInstance } from "@/lib/localforage-storage";
import { getActiveUserScope } from "@/lib/user-scope";
import { confinedArchivePath } from "@/lib/zip";
import { http } from "@/services/api/request";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";

const MAX_ARCHIVE_BYTES = 12 * 1024 * 1024;
const MAX_UNPACKED_BYTES = 10 * 1024 * 1024;
const MAX_FILE_BYTES = 4 * 1024 * 1024;
const SUPPORTED_MEDIA = new Set(["image/png", "image/jpeg", "image/webp", "audio/wav", "audio/x-wav", "audio/mpeg", "video/mp4", "video/webm"]);

type TeamCanvasImportResult = { status: "staging" | "committed"; projectIds?: string[]; assetIds?: string[]; resourceIds?: string[]; hasStaging?: boolean };
export type TeamCanvasImportIntent = { operationId: string; digest: string; archive: Blob };

function assertTeamImportSession(session: TeamCanvasSession, write: boolean, signal?: AbortSignal) {
    signal?.throwIfAborted();
    requireCurrentTeamCanvasSession(session);
    const expected = isEmbeddedRuntime() ? `embedded-workspace-v1:${session.scope}` : session.scope;
    if (getActiveUserScope() !== expected) throw new Error("团队画布作用域已切换，请重新进入团队");
    if (write && session.auth.member.role === "viewer") throw new Error("查看成员不能导入画布");
}

async function checkArchiveLimits(file: Blob) {
    if (!file.size || file.size > MAX_ARCHIVE_BYTES) throw new Error("画布备份超过当前导入大小限制");
    const bytes = new Uint8Array(await file.arrayBuffer());
    const names = new Set<string>();
    let total = 0;
    await new Promise<void>((resolve, reject) => unzip(bytes, {
        filter(info) {
            const name = confinedArchivePath(info.name);
            if (names.has(name)) throw new Error("画布备份包含重复文件");
            names.add(name);
            if (names.size > 256 || info.originalSize > MAX_UNPACKED_BYTES) throw new Error("画布备份解压后超过当前限制");
            total += info.originalSize;
            if (total > MAX_UNPACKED_BYTES) throw new Error("画布备份解压后超过当前限制");
            return true;
        },
    }, (error, entries) => {
        if (error) { reject(error); return; }
        if (Object.values(entries).reduce((sum, item) => sum + item.byteLength, 0) > MAX_UNPACKED_BYTES) {
            reject(new Error("画布备份解压后超过当前限制"));
            return;
        }
        resolve();
    }));
    return bytes;
}

function validImportOperation(operationId: string) {
    if (!/^[A-Za-z0-9._:-]{1,128}$/.test(operationId)) throw new Error("导入操作编号无效");
}

function validateImportResult(result: TeamCanvasImportResult) {
    if (!result || (result.status !== "staging" && result.status !== "committed") || (result.hasStaging !== undefined && typeof result.hasStaging !== "boolean")) throw new Error("团队画布导入状态无效");
    if (result.status === "committed" && (!Array.isArray(result.projectIds) || !result.projectIds.length || result.projectIds.some((id) => typeof id !== "string" || !id) || new Set(result.projectIds).size !== result.projectIds.length)) throw new Error("团队画布导入回执无效，请核对原操作");
    for (const ids of [result.assetIds, result.resourceIds]) {
        if (ids !== undefined && (!Array.isArray(ids) || ids.some((id) => typeof id !== "string" || !id) || new Set(ids).size !== ids.length)) throw new Error("团队画布导入回执无效，请核对原操作");
    }
    return result;
}

function isEmpty(value: unknown) {
    return value == null || value === "" || (Array.isArray(value) && value.length === 0) || (typeof value === "object" && !Array.isArray(value) && Object.keys(value).length === 0);
}

async function validateTeamArchive(file: Blob) {
    const bytes = await checkArchiveLimits(file);
    const archive = await openCanvasArchive(file);
    if (archive.data.version !== 4 || archive.data.folders?.length || archive.data.skippedFiles?.length || !archive.data.projects.length || archive.data.projects.length > 8) {
        throw new Error("当前仅支持少量不含文件夹的完整 v4 画布备份");
    }
    let referencedBytes = 0;
    const seenFiles = new Map<string, string>();
    const verifyFile = (item: { storageKey: string; path: string; mimeType: string; bytes: number }) => {
        const blob = archive.files.get(confinedArchivePath(item.path));
        const supportedKey = (item.storageKey.startsWith("resource:") && item.storageKey.length > "resource:".length)
            || ["image", "audio", "video"].some((kind) => item.storageKey.startsWith(`${kind}:`) && item.storageKey.length > kind.length + 1 && item.mimeType.startsWith(`${kind}/`));
        if (!supportedKey || !SUPPORTED_MEDIA.has(item.mimeType) || !blob || blob.size !== item.bytes || blob.size <= 0 || blob.size > MAX_FILE_BYTES) {
            throw new Error("当前仅支持完整的图片、音频和 MP4/WebM 视频团队素材");
        }
        if (!seenFiles.has(item.storageKey)) referencedBytes += blob.size;
        seenFiles.set(item.storageKey, item.path);
    };
    for (const item of archive.data.projects) {
        const project = item.project;
        if (project.projectId || project.folderId || !isEmpty(project.timeline) || !isEmpty(project.directorScenes) || !isEmpty(project.chatSessions)) {
            throw new Error("暂不支持关联项目、文件夹、时间线、导演内容或助手会话的导入");
        }
        for (const node of project.nodes) {
            if (!["text", "image", "audio", "video", "drawing", "frame"].includes(node.type)) throw new Error("当前仅支持文字、图片、音频、视频、绘图和分组背板节点");
        }
        item.files.forEach(verifyFile);
        for (const drawing of item.drawingDocuments || []) {
            if (drawing.version !== 2 || drawing.engine !== "excalidraw") throw new Error("暂不支持该绘图格式");
            for (const path of [drawing.previewPath, drawing.generationRender?.path]) {
                if (!path) continue;
                const blob = archive.files.get(confinedArchivePath(path));
                if (!blob || blob.size <= 0 || blob.size > MAX_FILE_BYTES) throw new Error("绘图预览或生成图不完整");
                referencedBytes += blob.size;
            }
            if (drawing.shapeCount > 0 && (!drawing.previewPath || !drawing.generationRender)) throw new Error("非空绘图缺少预览或生成图");
        }
    }
    const sidecar = archive.files.get("team-assets.json");
    if (sidecar) {
        let value: { version?: unknown; assets?: unknown };
        try { value = JSON.parse(await sidecar.text()) as typeof value; } catch { throw new Error("团队素材清单无效"); }
        if (value.version !== 1 || !Array.isArray(value.assets) || value.assets.length > 64) throw new Error("团队素材清单无效");
        const ids = new Set<string>();
        for (const item of value.assets) {
            if (!item || typeof item !== "object") throw new Error("团队素材清单无效");
            const asset = item as { document?: { id?: unknown; kind?: unknown; teamRevision?: unknown }; files?: unknown };
            if (typeof asset.document?.id !== "string" || !asset.document.id || ids.has(asset.document.id) || !["text", "image", "audio", "video"].includes(String(asset.document.kind)) || typeof asset.document.teamRevision !== "string" || !/^[a-f0-9]{64}$/.test(asset.document.teamRevision) || !Array.isArray(asset.files)) throw new Error("当前仅支持文字、图片、WAV 和 MP3 音频、MP4 和 WebM 视频素材");
            ids.add(asset.document.id);
            for (const source of asset.files) {
                if (!source || typeof source !== "object") throw new Error("团队素材文件清单无效");
                const entry = source as { storageKey?: unknown; path?: unknown; mimeType?: unknown; bytes?: unknown };
                if (typeof entry.storageKey !== "string" || typeof entry.path !== "string" || typeof entry.mimeType !== "string" || typeof entry.bytes !== "number") throw new Error("团队素材文件清单无效");
                verifyFile({ storageKey: entry.storageKey, path: entry.path, mimeType: entry.mimeType, bytes: entry.bytes });
            }
        }
    }
    if (referencedBytes > 8 * 1024 * 1024) throw new Error("导入媒体文件总量超过当前限制");
    return bytes;
}

export async function prepareTeamCanvasImport(session: TeamCanvasSession, archive: Blob, signal?: AbortSignal): Promise<TeamCanvasImportIntent> {
    assertTeamImportSession(session, true, signal);
    const bytes = await validateTeamArchive(archive);
    assertTeamImportSession(session, true, signal);
    const hash = await crypto.subtle.digest("SHA-256", bytes);
    const digest = Array.from(new Uint8Array(hash), (value) => value.toString(16).padStart(2, "0")).join("");
    const key = `team-canvas-import:v1:${session.auth.member.teamId}:${session.auth.member.id}:${digest}`;
    if (!navigator.locks) throw new Error("当前浏览器不支持安全导入锁");
    const operationId = await navigator.locks.request(key, async () => {
        assertTeamImportSession(session, true, signal);
        const store = localForageInstance(APP_STATE_STORE_NAME);
        const existing = await store.getItem<string>(key);
        assertTeamImportSession(session, true, signal);
        if (existing && /^[A-Za-z0-9._:-]{1,128}$/.test(existing)) return existing;
        if (existing) throw new Error("导入操作记录无效，请重新进入团队");
        const id = `canvas-import:${createClientId()}`;
        await store.setItem(key, id);
        if (await store.getItem<string>(key) !== id) throw new Error("导入操作记录未保存");
        assertTeamImportSession(session, true, signal);
        return id;
    });
    return { operationId, digest, archive };
}

export async function prepareAnotherTeamCanvasImport(session: TeamCanvasSession, intent: TeamCanvasImportIntent, signal?: AbortSignal): Promise<TeamCanvasImportIntent> {
    assertTeamImportSession(session, true, signal);
    const status = await getTeamCanvasImportStatus(session, intent, signal);
    if (status.status !== "committed") throw new Error("原导入尚未完成，请先核对原操作");
    if (status.hasStaging) throw new Error("原导入的临时文件尚未确认清理，请先重新选择同一备份核对");
    const key = `team-canvas-import:v1:${session.auth.member.teamId}:${session.auth.member.id}:${intent.digest}`;
    if (!navigator.locks) throw new Error("当前浏览器不支持安全导入锁");
    const operationId = await navigator.locks.request(key, async () => {
        assertTeamImportSession(session, true, signal);
        const store = localForageInstance(APP_STATE_STORE_NAME);
        if (await store.getItem<string>(key) !== intent.operationId) throw new Error("导入操作已变化，请重新选择备份");
        const id = `canvas-import:${createClientId()}`;
        await store.setItem(key, id);
        if (await store.getItem<string>(key) !== id) throw new Error("导入操作记录未保存");
        assertTeamImportSession(session, true, signal);
        return id;
    });
    return { ...intent, operationId };
}

export async function submitTeamCanvasImport(session: TeamCanvasSession, intent: TeamCanvasImportIntent, signal?: AbortSignal) {
    assertTeamImportSession(session, true, signal);
    validImportOperation(intent.operationId);
    const result = await http.post<TeamCanvasImportResult>(`/team/canvas-imports/${encodeURIComponent(intent.operationId)}`, intent.archive, {
        headers: { Authorization: `Bearer ${session.auth.session}`, "Content-Type": "application/zip" }, signal, timeout: 180_000,
    });
    assertTeamImportSession(session, true, signal);
    if (validateImportResult(result).status !== "committed") throw new Error("团队画布导入回执无效，请核对原操作");
    return result;
}

export async function getTeamCanvasImportStatus(session: TeamCanvasSession, intent: Pick<TeamCanvasImportIntent, "operationId">, signal?: AbortSignal) {
    assertTeamImportSession(session, false, signal);
    validImportOperation(intent.operationId);
    const result = await http.get<TeamCanvasImportResult>(`/team/canvas-imports/${encodeURIComponent(intent.operationId)}`, { headers: { Authorization: `Bearer ${session.auth.session}` }, signal });
    assertTeamImportSession(session, false, signal);
    return validateImportResult(result);
}
