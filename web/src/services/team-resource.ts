import { createClientId } from "@/lib/client-id";
import { ApiError, http, type HttpRequestConfig } from "@/services/api/request";
import type { RemoteResource, ResourceUploadMeta } from "@/services/api/resources";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";

type TeamResource = {
    id: string;
    kind: string;
    status: string;
    mimeType: string;
    size: number;
    width: number;
    height: number;
    durationMs: number;
    createdAt: string;
    updatedAt?: string;
    etag?: string;
    playbackStatus?: string;
};

const uploadIdentities = new WeakMap<TeamCanvasSession, WeakMap<Blob, Map<string, string>>>();
const requestedIdentities = new WeakMap<TeamCanvasSession, Map<string, string>>();

function uploadIdentity(session: TeamCanvasSession, file: Blob, kind: string, requested?: string) {
    let files = uploadIdentities.get(session);
    if (!files) { files = new WeakMap(); uploadIdentities.set(session, files); }
    let kinds = files.get(file);
    if (!kinds) { kinds = new Map(); files.set(file, kinds); }
    let identity = kinds.get(kind);
    if (!identity) {
        const value = requested?.trim() || "";
        let requestedKeys = requestedIdentities.get(session);
        if (!requestedKeys) { requestedKeys = new Map(); requestedIdentities.set(session, requestedKeys); }
        identity = value && requestedKeys.get(value) || (value && /^[A-Za-z0-9._:-]{1,128}$/.test(value) ? value : `canvas-upload:${createClientId()}`);
        if (value) requestedKeys.set(value, identity);
        kinds.set(kind, identity);
    }
    return identity;
}

function toRemoteResource(session: TeamCanvasSession, item: TeamResource): RemoteResource {
    if (!item || typeof item.id !== "string" || !item.id.trim() || typeof item.kind !== "string" || typeof item.status !== "string" || !Number.isSafeInteger(item.size) || item.size < 0) {
        throw new Error("团队资源回执无效，请重新核对");
    }
    return {
        id: item.id, userId: session.auth.member.teamId, kind: item.kind, status: item.status,
        provider: "team", endpoint: "", bucket: "", objectKey: "", publicUrl: "",
        mimeType: item.mimeType || "application/octet-stream", size: item.size,
        width: item.width, height: item.height, durationMs: item.durationMs,
        createdAt: item.createdAt || "", updatedAt: item.updatedAt || item.createdAt || "",
        playbackStatus: item.playbackStatus, etag: item.etag,
    };
}

export async function uploadTeamResource(session: TeamCanvasSession, file: Blob, kind: "image" | "video" | "audio" | "file", name: string, meta?: ResourceUploadMeta, onProgress?: (loaded: number, total: number) => void): Promise<RemoteResource> {
    requireCurrentTeamCanvasSession(session);
    if (session.auth.member.role === "viewer") throw new ApiError("查看成员不能上传素材", { status: 403 });
    if (file.size <= 0) throw new ApiError("不能上传空文件", { status: 400 });
    const identity = uploadIdentity(session, file, kind, meta?.idempotencyKey);
    const form = new FormData();
    form.append("file", file, name);
    form.append("kind", kind);
    if (meta?.width) form.append("width", String(Math.round(meta.width)));
    if (meta?.height) form.append("height", String(Math.round(meta.height)));
    if (meta?.durationMs) form.append("durationMs", String(Math.round(meta.durationMs)));
    const item = await http.post<TeamResource>("/team/resources", form, {
        headers: { Authorization: `Bearer ${session.auth.session}`, "X-Idempotency-Key": identity },
        timeout: 180_000, signal: meta?.signal,
        onUploadProgress: onProgress ? ({ loaded, total }) => {
            if (total && total > 0) onProgress(Math.min(file.size, file.size * loaded / total), file.size);
        } : undefined,
    });
    requireCurrentTeamCanvasSession(session);
    const result = toRemoteResource(session, item);
    if (result.kind !== kind || result.status !== "ready" || result.size !== file.size) throw new Error("团队资源尚未确认保存，请重新核对");
    return result;
}

export async function readTeamResource(session: TeamCanvasSession, id: string, config?: HttpRequestConfig): Promise<Blob> {
    requireCurrentTeamCanvasSession(session);
    const response = await http.raw<Blob>({
        ...config, method: "get", url: `/team/resources/${encodeURIComponent(id)}/file`, responseType: "blob", timeout: 0,
        headers: { ...config?.headers, Authorization: `Bearer ${session.auth.session}` },
    });
    requireCurrentTeamCanvasSession(session);
    return response.data instanceof Blob ? response.data : new Blob([response.data]);
}

export async function prepareTeamPlayback(session: TeamCanvasSession, id: string, config?: HttpRequestConfig): Promise<RemoteResource> {
    requireCurrentTeamCanvasSession(session);
    const { resource } = await http.post<{ resource: TeamResource }>(`/team/resources/${encodeURIComponent(id)}/playback`, {}, {
        ...config, headers: { ...config?.headers, Authorization: `Bearer ${session.auth.session}` },
    });
    requireCurrentTeamCanvasSession(session);
    if (resource?.id !== id) throw new Error("团队播放回执与素材不匹配");
    return toRemoteResource(session, resource);
}

export async function lookupTeamResource(session: TeamCanvasSession, id: string, config?: HttpRequestConfig): Promise<RemoteResource> {
    requireCurrentTeamCanvasSession(session);
    const item = await http.get<TeamResource>(`/team/resources/${encodeURIComponent(id)}`, {
        ...config, headers: { ...config?.headers, Authorization: `Bearer ${session.auth.session}` },
    });
    requireCurrentTeamCanvasSession(session);
    if (config?.signal?.aborted) throw new DOMException("请求已取消", "AbortError");
    const result = toRemoteResource(session, item);
    if (result.id !== id) throw new Error("团队资源回执不匹配，请重新核对");
    return result;
}
