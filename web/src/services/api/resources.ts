import { uploadFileInChunks } from "@/services/api/resource-chunks";
import { ResourceUploadError, normalizeUploadError } from "@/services/api/resource-upload-error";
import { isLocalRuntimeMode } from "@/lib/runtime-mode";
import { isResourceUrlForBase, ownedResourceIdFromMediaRefForBase, resourceIdFromStorageKey, teamResourceFileUrl } from "@/lib/resource-reference";
import { http, apiBaseURL, ApiError, personalAccountId, personalResourceUrl, type HttpRequestConfig } from "@/services/api/request";
import { startOperation } from "@/stores/use-operation-progress";
import { getTeamCanvasSession, isTeamCanvasContext } from "@/services/team-canvas-session";

export type RemoteResource = {
    id: string;
    userId: string;
    kind: "image" | "video" | "audio" | "file" | string;
    status: "pending" | "ready" | "failed" | "deleted" | string;
    provider: string;
    endpoint: string;
    bucket: string;
    objectKey: string;
    publicUrl: string;
    mimeType: string;
    size: number;
    width?: number;
    height?: number;
    durationMs?: number;
    etag?: string;
	playbackStatus?: string;
	playbackObjectKey?: string;
	playbackError?: string;
	error?: string;
    createdAt: string;
    updatedAt: string;
};

export type AccountFileStorageUsage = {
    usedBytes: number;
    totalBytes: number;
};

export async function prepareResourcePlayback(id: string, config?: HttpRequestConfig) {
    const team = getTeamCanvasSession();
    if (team) return (await import("@/services/team-resource")).prepareTeamPlayback(team, id, config);
    const data = await http.post<{ resource: RemoteResource }>(`/resources/${encodeURIComponent(id)}/playback`, {}, config);
    return data.resource;
}

export async function clearVideoPreviewCache(config?: HttpRequestConfig) {
    const result = await http.delete<{ cleared: number }>("/resources/playback-cache", { ...config });
    return result;
}

export type ArkPrivateAssetSync = {
    resourceId: string;
    status: "active" | string;
};

export type ResourceUploadMeta = {
    signal?: AbortSignal;
    width?: number;
    height?: number;
    durationMs?: number;
    fileName?: string;
    idempotencyKey?: string;
};

export { ResourceUploadError };

const resourceCache = new Map<string, RemoteResource>();
const resourceRequests = new Map<string, Promise<RemoteResource>>();
const missingResourceIds = new Set<string>();

export function resourceStorageKey(id: string) {
    return `resource:${id}`;
}

export const DEFAULT_CANVAS_DOCUMENT_LIMIT_MB = 64;
export const MAX_CANVAS_DOCUMENT_LIMIT_MB = 512;
const CANVAS_DOCUMENT_LIMIT_STORAGE_KEY = "beeftv-canvas-document-limit-mb";

function canvasLimitStorageKey() {
    const account = personalAccountId();
    return account ? `${CANVAS_DOCUMENT_LIMIT_STORAGE_KEY}:${account}` : CANVAS_DOCUMENT_LIMIT_STORAGE_KEY;
}

export function readLocalCanvasDocumentLimitMB(): number {
    try {
        const raw = typeof localStorage !== "undefined" ? localStorage.getItem(canvasLimitStorageKey()) : null;
        if (raw !== null && raw.trim() !== "") {
            const parsed = Number(raw);
            if (Number.isInteger(parsed) && parsed >= 0 && parsed <= MAX_CANVAS_DOCUMENT_LIMIT_MB) return parsed;
        }
    } catch {
        // Ignore storage read failures.
    }
    return DEFAULT_CANVAS_DOCUMENT_LIMIT_MB;
}

function recordCanvasLimit(limit: unknown) {
    if (typeof limit !== "number" || !Number.isInteger(limit) || limit < 0 || limit > MAX_CANVAS_DOCUMENT_LIMIT_MB) {
        throw new Error("服务器未返回有效的画布容量上限");
    }
    try {
        localStorage.setItem(canvasLimitStorageKey(), String(limit));
    } catch {
        // 缓存不可用不影响服务端回执。
    }
    return limit;
}

export async function getAccountFileStorageUsage() {
    const data = await http.get<{ usage: AccountFileStorageUsage; canvasDocumentMB?: number }>("/resources/storage-usage");
    if (!Number.isSafeInteger(data.usage?.usedBytes) || data.usage.usedBytes < 0 || !Number.isSafeInteger(data.usage.totalBytes) || data.usage.totalBytes <= 0) {
        throw new Error("服务器未返回有效的容量统计");
    }
    if (data.canvasDocumentMB !== undefined) recordCanvasLimit(data.canvasDocumentMB);
    return data.usage;
}

export async function getCanvasDocumentLimitMB(): Promise<number> {
    const data = await http.get<{ canvasDocumentMB?: number }>("/resources/storage-usage");
    return recordCanvasLimit(data.canvasDocumentMB);
}

export async function updateCanvasDocumentLimitMB(canvasDocumentMB: number): Promise<number> {
    if (!Number.isInteger(canvasDocumentMB) || canvasDocumentMB < 0 || canvasDocumentMB > MAX_CANVAS_DOCUMENT_LIMIT_MB) {
        throw new Error(`单画布容量上限请填写 0（不限制）或 1–${MAX_CANVAS_DOCUMENT_LIMIT_MB} 之间的整数（MB）`);
    }
    const data = await http.patch<{ canvasDocumentMB?: number }>("/resources/storage-usage", { canvasDocumentMB });
    if (data.canvasDocumentMB !== canvasDocumentMB) throw new Error("服务器没有确认保存本次画布上限");
    return recordCanvasLimit(data.canvasDocumentMB);
}

export async function syncResourceToArkPrivateAsset(id: string) {
    const data = await http.post<{ sync: ArkPrivateAssetSync }>(`/resources/${encodeURIComponent(id)}/ark-private-asset`, undefined, { timeout: 240_000 });
    return data.sync;
}

export { resourceIdFromStorageKey };

export function isResourceUrl(url?: string) {
    return isResourceUrlForBase(url, apiBaseURL);
}

export function ownedResourceIdFromMediaRef(storageKey?: string, url?: string) {
    return ownedResourceIdFromMediaRefForBase(storageKey, url, apiBaseURL);
}

// 超过该阈值（与后端单请求 multipart 上限 50MB 一致）的本地媒体走分片上传，避免大视频导入失败。
const CHUNK_UPLOAD_THRESHOLD = 50 << 20;

export async function uploadResourceFile(
    file: Blob,
    kind: "image" | "video" | "audio" | "file",
    meta?: ResourceUploadMeta,
    onProgress?: (uploadedBytes: number, totalBytes: number) => void,
): Promise<RemoteResource> {
    const name = meta?.fileName || (file instanceof File ? file.name : `${kind}.${extensionFromMime(file.type, kind)}`);
    const team = getTeamCanvasSession();
    const chunked = !team && file.size > CHUNK_UPLOAD_THRESHOLD;
    const controller = new AbortController();
    const signal = meta?.signal ? AbortSignal.any([meta.signal, controller.signal]) : controller.signal;
    let cancellable = chunked;
    const progress = startOperation(name, {
        totalBytes: file.size, detail: team ? "正在上传团队素材" : isLocalRuntimeMode() ? "正在保存到本地资源目录" : "正在准备上传",
        cancel: chunked ? () => {
            if (!cancellable) return;
            cancellable = false;
            progress.update({ detail: "正在取消上传", cancel: undefined });
            controller.abort();
        } : undefined,
    });
    const report = (loaded: number, total: number) => { progress.progress(loaded, total); onProgress?.(loaded, total); };
    // 分片与 multipart 两条路径的失败都要归一成 ResourceUploadError，
    // 否则调用方只能靠文案猜测该重试还是该报错。
    try {
        if (signal.aborted) throw new DOMException("上传已取消", "AbortError");
        if (team) {
            const resource = await (await import("@/services/team-resource")).uploadTeamResource(team, file, kind, name, meta, report);
            progress.done("文件已确认并保存");
            return resource;
        }
        if (chunked) {
            const resource = await uploadFileInChunks(file, name, kind, meta, report, signal, () => {
                cancellable = false;
                progress.update({ cancel: undefined });
            });
            rememberResource(resource);
            progress.done("文件已确认并保存");
            return resource;
        }
        const formData = new FormData();
        formData.append("kind", kind);
        formData.append("file", file, name);
        if (meta?.width) formData.append("width", String(Math.round(meta.width)));
        if (meta?.height) formData.append("height", String(Math.round(meta.height)));
        if (meta?.durationMs) formData.append("durationMs", String(Math.round(meta.durationMs)));
        const data = await http.post<{ resource: RemoteResource }>("/resources", formData, {
            ...uploadConfig(meta?.idempotencyKey),
            timeout: 180_000, signal,
            onUploadProgress: ({ loaded, total }) => {
                if (total && total > 0) report(Math.min(file.size, file.size * loaded / total), file.size);
                else progress.progress(loaded);
            },
        });
        rememberResource(data.resource);
        progress.done("文件已确认并保存");
        return data.resource;
    } catch (error) {
        if (signal.aborted || (error instanceof DOMException && error.name === "AbortError")) {
            progress.dismiss();
            throw new DOMException("上传已取消", "AbortError");
        }
        progress.fail("文件保存未完成，请查看上传提示后重试");
        const failure = normalizeUploadError(error);
        if (team) {
            const sizeFailure = failure.status === 413 || (error instanceof Error && /body too large|MaxBytes/i.test(error.message));
            const message = sizeFailure ? "文件超过团队当前上传上限，请联系管理员" : failure.status === 400 && failure.message === "团队信息无效" ? "团队素材上传失败，请检查文件大小及格式" : failure.message;
            throw new ResourceUploadError(message, { status: failure.status, permanent: sizeFailure || failure.permanent, cause: error });
        }
        throw failure;
    }
}

function rememberResource(resource: RemoteResource) {
    resourceCache.set(resource.id, resource);
}

export async function importResourceFromUrl(url: string, kind: "image" | "video" | "audio" | "file", meta?: Omit<ResourceUploadMeta, "fileName">) {
    const data = await http.post<{ resource: RemoteResource }>("/resources/import", { url, kind, width: meta?.width, height: meta?.height, durationMs: meta?.durationMs }, uploadConfig(meta?.idempotencyKey));
    rememberResource(data.resource);
    return data.resource;
}

function uploadConfig(idempotencyKey?: string): HttpRequestConfig {
    const value = idempotencyKey?.trim();
    return value ? { headers: { "X-Idempotency-Key": value } } : {};
}

function lookupAbortError(signal?: { aborted?: boolean }) {
    return signal?.aborted ? new DOMException("Aborted", "AbortError") : undefined;
}

function rememberLookupResult(cacheKey: string, resource: RemoteResource, signal?: { aborted?: boolean }) {
    const blocked = lookupAbortError(signal);
    if (blocked) throw blocked;
    resourceCache.set(cacheKey, resource);
    missingResourceIds.delete(cacheKey);
    return resource;
}

export function getResource(id: string, config?: HttpRequestConfig): Promise<RemoteResource> {
    const blocked = lookupAbortError(config?.signal);
    if (blocked) return Promise.reject(blocked);
    const team = getTeamCanvasSession();
    if (team) return import("@/services/team-resource").then(({ lookupTeamResource }) => lookupTeamResource(team, id, config));
    const cacheKey = id;
    const cached = resourceCache.get(cacheKey);
    const ensureMetadata = config?.params?.metadata === "ensure";
    if (cached && !ensureMetadata) return Promise.resolve(cached);
    if (missingResourceIds.has(cacheKey)) return Promise.reject(new Error("资源不存在或已被删除"));
    const sharePending = !config?.signal && !ensureMetadata;
    if (sharePending) {
        const pending = resourceRequests.get(cacheKey);
        if (pending) return pending;
    }
    const task = http.get<{ resource: RemoteResource }>(`/resources/${encodeURIComponent(id)}`, {
        ...config,
        signal: config?.signal,
    })
        .then((data) => rememberLookupResult(cacheKey, data.resource, config?.signal))
        .catch((error) => {
            if (error instanceof DOMException && error.name === "AbortError") throw error;
            const abandoned = lookupAbortError(config?.signal);
            if (abandoned) throw abandoned;
            if (error instanceof ApiError && error.status === 404) missingResourceIds.add(cacheKey);
            throw error;
        })
        .finally(() => {
            if (sharePending && resourceRequests.get(cacheKey) === task) resourceRequests.delete(cacheKey);
        });
    if (sharePending) resourceRequests.set(cacheKey, task);
    return task;
}

// refreshResource 绕过缓存强制拉取资源最新状态（转码副本就绪轮询用），并回写缓存。
export function refreshResource(id: string, config?: HttpRequestConfig): Promise<RemoteResource> {
    const blocked = lookupAbortError(config?.signal);
    if (blocked) return Promise.reject(blocked);
    const team = getTeamCanvasSession();
    if (team) return import("@/services/team-resource").then(({ lookupTeamResource }) => lookupTeamResource(team, id, config));
    const cacheKey = id;
    return http.get<{ resource: RemoteResource }>(`/resources/${encodeURIComponent(id)}`, {
        ...config,
        signal: config?.signal,
    }).then((data) => rememberLookupResult(cacheKey, data.resource, config?.signal));
}

export async function getResourceOSSUrl(storageKey?: string) {
    if (isLocalRuntimeMode()) {
        throw new Error("本地素材不会上传到对象存储；当前视频渠道要求公网 URL，请改用支持本地素材的渠道或直接提供公网素材地址");
    }
    const id = resourceIdFromStorageKey(storageKey);
    if (!id) throw new Error("当前媒体尚未上传到后端资源存储");
    try {
        const data = await http.get<{ url: string }>(`/resources/${encodeURIComponent(id)}/oss-url`);
        if (!data.url) throw new Error("后端未返回对象存储地址");
        return data.url;
    } catch (error) {
        if (error instanceof ApiError) throw new Error(error.message || "获取对象存储地址失败");
        throw error;
    }
}

export function resourceFileUrl(id: string) {
    const base = String(apiBaseURL).replace(/\/+$/, "");
    if (isTeamCanvasContext()) return teamResourceFileUrl(id, apiBaseURL);
    return personalResourceUrl(`${base}/resources/${encodeURIComponent(id)}/file`);
}

function resourceProxyFileUrl(id: string) {
    const base = String(apiBaseURL).replace(/\/+$/, "");
    return personalResourceUrl(`${base}/resources/${encodeURIComponent(id)}/file?proxy=1`);
}

export function safeResourcePreviewFallback(url = "") {
    if (!url || !isTeamCanvasContext()) return url;
    try {
        const pathname = decodeURIComponent(new URL(url, window.location.href).pathname);
        if (/\/(?:api\/)?(?:team\/)?resources\/.+\/file$/u.test(pathname)) return "";
    } catch {
        return "";
    }
    return url;
}

export function resolveResourceUrl(storageKey?: string, fallback = "") {
    const id = resourceIdFromStorageKey(storageKey);
    // 资源引用本身已经包含稳定 ID；恢复/展示阶段不需要再查一遍元数据。
    // 需要 publicUrl、mime 或尺寸时必须显式调用 getResource，避免隐式 N+1。
    if (id) return resourceFileUrl(id);
    const legacyId = ownedResourceIdFromMediaRef(undefined, fallback);
    if (legacyId && isTeamCanvasContext()) return resourceFileUrl(legacyId);
    return legacyId ? personalResourceUrl(`${String(apiBaseURL).replace(/\/+$/, "")}/resources/${encodeURIComponent(legacyId)}/file${fallback.match(/[?#].*$/u)?.[0] || ""}`) : fallback;
}

// playbackVariantUrl 返回浏览器兼容播放副本 URL（H.265→H.264 转码结果）。
// 副本就绪前由后端回退原件，调用方再按需降级。
export function playbackVariantUrl(id: string, team = isTeamCanvasContext()) {
    const url = team ? teamResourceFileUrl(id, apiBaseURL) : resourceFileUrl(id);
    return url + (url.includes("?") ? "&" : "?") + "variant=playback&proxy=1";
}

/**
 * Load a browser-compatible video through the authenticated API client. Native
 * media elements cannot attach the desktop launch token, and large videos must
 * not inherit the API client's short JSON-request timeout.
 */
export type ResourcePlayback = { blob: Blob; compatible: boolean };

export async function getResourcePlayback(storageKey: string, config?: HttpRequestConfig): Promise<ResourcePlayback | null> {
    const id = resourceIdFromStorageKey(storageKey);
    if (!id) return null;
    const team = getTeamCanvasSession();
    if (team) return { blob: await (await import("@/services/team-resource")).readTeamResource(team, id, config), compatible: false };
    const response = await http.raw<Blob>({
        ...config,
        method: "get",
        url: `/resources/${encodeURIComponent(id)}/file?variant=playback&proxy=1`,
        responseType: "blob",
        timeout: 0,
    });
    return {
        blob: response.data instanceof Blob ? response.data : new Blob([response.data]),
        // A ready database row may outlive its copy. The file endpoint then
        // serves the original with its original ETag; it must remain eligible
        // for decoder-error recovery.
        compatible: String(response.headers.etag || "").endsWith(':pb"'),
    };
}

export async function getResourcePlaybackBlob(storageKey: string, config?: HttpRequestConfig) {
    return (await getResourcePlayback(storageKey, config))?.blob ?? null;
}

export async function getResourceBlob(storageKey: string, config?: HttpRequestConfig) {
    const id = resourceIdFromStorageKey(storageKey);
    if (!id) return null;
    const team = getTeamCanvasSession();
    if (team) return (await import("@/services/team-resource")).readTeamResource(team, id, config);
    // Do not use a bare fetch here. Desktop mode protects resource routes with
    // X-Desktop-Token, which is attached by the shared axios client. A native
    // <video> element cannot add that header itself, so materialized media must
    // first be downloaded through this authenticated path and exposed as a
    // local object URL by resource-blob-cache.
    try {
        const response = await http.raw<Blob>({
            ...config,
            method: "get",
            url: `/resources/${encodeURIComponent(id)}/file?proxy=1`,
            responseType: "blob",
            // Images may be much larger than JSON responses; keep the shared
            // authenticated media path independent of the 4 s JSON timeout.
            timeout: 0,
        });
        return response.data instanceof Blob ? response.data : new Blob([response.data]);
    } catch (error) {
        if ((error instanceof DOMException && error.name === "AbortError")) throw error;
        return null;
    }
}

function extensionFromMime(mimeType: string, kind: string) {
    if (mimeType.includes("png")) return "png";
    if (mimeType.includes("jpeg")) return "jpg";
    if (mimeType.includes("webp")) return "webp";
    if (mimeType.includes("gif")) return "gif";
    if (mimeType.includes("mp4")) return "mp4";
    if (mimeType.includes("webm")) return "webm";
    if (mimeType.includes("mpeg")) return "mp3";
    if (mimeType.includes("wav")) return "wav";
    return kind === "image" ? "png" : "bin";
}
