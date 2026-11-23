import { canonicalize } from "json-canonicalize";

import { referencedAssetIdsInPrompt } from "@/lib/canvas/canvas-resource-references";
import { resourceIdFromStorageKey } from "@/lib/resource-reference";
import { http } from "@/services/api/request";
import { resourceFileUrl } from "@/services/api/resources";
import { lookupTeamResource } from "@/services/team-resource";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import type { Asset } from "@/stores/use-asset-store";

type TeamAssetDocument = {
    id?: unknown;
    kind?: unknown;
    title?: unknown;
    status?: unknown;
    teamRevision?: unknown;
    data?: { storageKey?: unknown; content?: unknown; mimeType?: unknown };
};

export type TeamGenerationAssetSnapshot = { asset: Asset; revision: string };

export async function loadTeamGenerationAssets(session: TeamCanvasSession, prompt: string, signal?: AbortSignal): Promise<TeamGenerationAssetSnapshot[]> {
    const ids = referencedAssetIdsInPrompt(prompt);
    return Promise.all(ids.map(async (id) => {
        requireCurrentTeamCanvasSession(session);
        signal?.throwIfAborted();
        const document = await http.get<TeamAssetDocument>(`/team/assets/${encodeURIComponent(id)}`, {
            signal, headers: { Authorization: `Bearer ${session.auth.session}` },
        });
        requireCurrentTeamCanvasSession(session);
        signal?.throwIfAborted();
        if (!document || document.id !== id || typeof document.teamRevision !== "string" || !/^[a-f0-9]{64}$/i.test(document.teamRevision) || document.status === "archived" || !document.data) throw new Error("团队素材不可用或版本无法确认，请重新选择");
        const base = { id, title: typeof document.title === "string" ? document.title : "团队素材", coverUrl: "", tags: [] as string[], createdAt: "", updatedAt: "" };
        if (document.kind === "text") {
            const content = document.data.content;
            if (typeof content !== "string" || !content.trim()) throw new Error("团队文字素材为空，请重新选择");
            if (/@\[(?:asset|node|skill):|@(?:图片|视频|音频|文本|角色|绘图)\d+/u.test(content)) throw new Error("文字素材内嵌引用暂不支持团队生成，请先展开引用");
            return { asset: { ...base, kind: "text", data: { content } }, revision: document.teamRevision };
        }
        if (document.kind !== "image" && document.kind !== "video" && document.kind !== "audio") throw new Error("当前素材类型暂不支持团队生成");
        const storageKey = document.data.storageKey;
        if (typeof storageKey !== "string") throw new Error("团队素材没有可核对的资源，请重新选择");
        const resourceId = resourceIdFromStorageKey(storageKey);
        if (!resourceId || resourceId !== resourceId.trim() || /[\u0000-\u001f\u007f/\\]/u.test(resourceId)) throw new Error("团队素材没有可核对的资源，请重新选择");
        const resource = await lookupTeamResource(session, resourceId, { signal });
        requireCurrentTeamCanvasSession(session);
        signal?.throwIfAborted();
        if (resource.id !== resourceId || resource.userId !== session.auth.member.teamId || resource.kind !== document.kind || resource.status !== "ready" || resource.size <= 0 || !resource.mimeType.toLowerCase().startsWith(`${document.kind}/`)) throw new Error("团队素材资源不可用或不属于当前团队，请重新选择");
        const mime = typeof document.data.mimeType === "string" ? document.data.mimeType.trim().toLowerCase() : "";
        if (mime && mime !== "application/octet-stream" && mime !== resource.mimeType.toLowerCase()) throw new Error("团队素材与资源类型不一致，请重新选择");
        const url = resourceFileUrl(resourceId);
        const common = { storageKey, bytes: resource.size, mimeType: resource.mimeType };
        if (document.kind === "image") return { asset: { ...base, kind: "image", data: { ...common, dataUrl: url, width: resource.width || 0, height: resource.height || 0 } }, revision: document.teamRevision };
        if (document.kind === "video") return { asset: { ...base, kind: "video", data: { ...common, url, width: resource.width || 0, height: resource.height || 0, durationMs: resource.durationMs } }, revision: document.teamRevision };
        return { asset: { ...base, kind: "audio", data: { ...common, url, durationMs: resource.durationMs } }, revision: document.teamRevision };
    }));
}

export async function verifyTeamGenerationAssetsUnchanged(session: TeamCanvasSession, prompt: string, snapshots: TeamGenerationAssetSnapshot[], signal?: AbortSignal) {
    if (!snapshots.length) return;
    const current = await loadTeamGenerationAssets(session, prompt, signal);
    if (canonicalize(current) !== canonicalize(snapshots)) throw new Error("团队素材已变化，请重新报价");
}
