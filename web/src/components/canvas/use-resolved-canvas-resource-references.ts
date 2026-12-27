import { useEffect, useMemo, useRef, useState } from "react";

import type { CanvasResourceReference } from "@/lib/canvas/canvas-resource-references";
import { loadCanvasDrawingPreview } from "@/lib/canvas/canvas-drawing-storage";
import { resolveImageUrl } from "@/services/image-storage";
import { cacheResourceImagePreviewObjectUrl } from "@/services/resource-blob-cache";
import { getActiveUserScope } from "@/lib/user-scope";
import { ownedResourceIdFromMediaRef, resourceStorageKey, safeResourcePreviewFallback } from "@/services/api/resources";
import { getTeamCanvasSession, isTeamCanvasContext, type TeamCanvasSession } from "@/services/team-canvas-session";
import { acquireCanvasVideoPreview, canvasDerivedPreviewSourceKey } from "@/services/canvas-video-preview";

type ResolvedPreview = {
    identity: string;
    url: string;
    owner: PreviewRequest;
};

type PreviewRequest = { cancelled: boolean; sessionKey: string; release?: () => void };

function releaseRequest(request: PreviewRequest) {
    request.cancelled = true;
    request.release?.();
}

const previewPromiseCache = new Map<string, Promise<string>>();
const leasedReferenceOwners = new WeakMap<CanvasResourceReference, PreviewRequest>();
const teamSessionIds = new WeakMap<TeamCanvasSession, number>();
let nextTeamSessionId = 0;

function previewSessionKey() {
    const session = getTeamCanvasSession();
    if (!session) return isTeamCanvasContext() ? "team:waiting" : "personal:" + getActiveUserScope();
    let id = teamSessionIds.get(session);
    if (!id) { id = ++nextTeamSessionId; teamSessionIds.set(session, id); }
    return `team:${id}`;
}

function isActivelyLeasedReference(reference: CanvasResourceReference) {
    const owner = leasedReferenceOwners.get(reference);
    return Boolean(owner && !owner.cancelled && owner.sessionKey === previewSessionKey());
}

function withLeasedOwner(reference: CanvasResourceReference, url: string, owner: PreviewRequest) {
    const next = { ...safeReference(reference), previewUrl: safeResourcePreviewFallback(url) || undefined };
    leasedReferenceOwners.set(next, owner);
    return next;
}

function safeReference(reference: CanvasResourceReference) {
    const previewUrl = ownedResourceIdFromMediaRef(undefined, reference.previewUrl) ? "" : safeResourcePreviewFallback(reference.previewUrl);
    const mediaUrl = ownedResourceIdFromMediaRef(reference.storageKey, reference.mediaUrl) ? "" : safeResourcePreviewFallback(reference.mediaUrl);
    return previewUrl === (reference.previewUrl || "") && mediaUrl === (reference.mediaUrl || "") ? reference : { ...reference, previewUrl: previewUrl || undefined, mediaUrl: mediaUrl || undefined };
}

function previewStorageKey(reference: CanvasResourceReference) {
    const key = reference.kind === "video" ? reference.previewStorageKey : reference.storageKey;
    if (key) return key;
    const id = ownedResourceIdFromMediaRef(undefined, reference.previewUrl);
    return id ? resourceStorageKey(id) : undefined;
}

export function useResolvedCanvasResourceReferences(references: CanvasResourceReference[], options?: { projectId?: string; videoPreviewEnabled?: boolean }) {
    const projectId = options?.projectId;
    const videoPreviewEnabled = options?.videoPreviewEnabled;
    const sessionKey = previewSessionKey();
    const requests = useMemo(
        () => references.flatMap((reference) => {
            if (isActivelyLeasedReference(reference)) return [];
            const decodeVideo = videoPreviewEnabled ?? reference.active;
            const identity = previewIdentity(reference, projectId, decodeVideo);
            return identity ? [{ reference, decodeVideo, identity: JSON.stringify([sessionKey, reference.id, identity, reference.kind === "video" && decodeVideo]) }] : [];
        }),
        [projectId, references, sessionKey, videoPreviewEnabled],
    );
    const [resolvedById, setResolvedById] = useState<Record<string, ResolvedPreview>>({});
    const inFlight = useRef(new Map<string, PreviewRequest>());

    useEffect(() => () => {
        for (const request of inFlight.current.values()) releaseRequest(request);
        inFlight.current.clear();
    }, []);

    useEffect(() => {
        const activeKeys = new Set(requests.map(({ identity }) => identity));
        for (const [key, request] of inFlight.current) {
            if (activeKeys.has(key)) continue;
            releaseRequest(request);
            inFlight.current.delete(key);
        }
        requests.forEach(({ reference, identity, decodeVideo }) => {
            if (inFlight.current.has(identity)) return;
            const request: PreviewRequest = { cancelled: false, sessionKey };
            inFlight.current.set(identity, request);
            const isCurrent = () => !request.cancelled;
            void (async () => {
                let url = await resolveReferencePreview(reference, identity, projectId);
                if (!isCurrent()) return;
                // A blob supplied by another preview consumer is lease-owned,
                // not a durable poster. Visible consumers need their own lease.
                if (reference.videoPreviewSource && !reference.previewStorageKey && url.startsWith("blob:")) url = "";
                // Lists include unused nodes and assets; decode only used videos
                // or thumbnails currently visible in the mention menu.
                if (!url && reference.videoPreviewSource && decodeVideo) {
                    const lease = acquireCanvasVideoPreview(reference.videoPreviewSource);
                    request.release = lease.release;
                    url = (await lease.promise)?.content || "";
                }
                if (!isCurrent()) return;
                if (!url) { inFlight.current.delete(identity); request.release?.(); return; }
                setResolvedById((current) => {
                    if (current[reference.id]?.owner === request && current[reference.id]?.url === url) return current;
                    return { ...current, [reference.id]: { identity, url, owner: request } };
                });
            })();
        });
    }, [projectId, requests]);

    return useMemo(
        () => references.map((reference) => {
            if (isActivelyLeasedReference(reference)) return safeReference(reference);
            const staleLease = leasedReferenceOwners.has(reference);
            const decodeVideo = videoPreviewEnabled ?? reference.active;
            const key = previewIdentity(reference, projectId, decodeVideo);
            const identity = key ? JSON.stringify([sessionKey, reference.id, key, reference.kind === "video" && decodeVideo]) : "";
            const resolved = identity ? resolvedById[reference.id] : undefined;
            const owned = resolved?.identity === identity && inFlight.current.get(identity) === resolved.owner && !resolved.owner.cancelled;
            if (owned) return withLeasedOwner(reference, resolved.url, resolved.owner);
            // Never render a derived URL without an active owner, including the
            // first render after scrolling back.
            return safeReference(staleLease || (reference.videoPreviewSource && !reference.previewStorageKey && reference.previewUrl?.startsWith("blob:")) ? { ...reference, previewUrl: undefined } : reference);
        }),
        [projectId, references, resolvedById, sessionKey, videoPreviewEnabled],
    );
}

function previewIdentity(reference: CanvasResourceReference, projectId?: string, decodeVideo = false) {
    // 只有当 drawingId 和 projectId 同时存在时才返回绘图身份,避免不完整的缓存键导致运行时错误
    if (reference.drawingId) {
        if (!projectId) return "";
        return `drawing:${projectId}:${reference.drawingId}:${reference.drawingRevision || 0}`;
    }
    const storageKey = previewStorageKey(reference);
    if (reference.kind === "video" && reference.videoPreviewSource) {
        if (!storageKey && !decodeVideo) return "";
        return `video:${storageKey || ""}:${canvasDerivedPreviewSourceKey(reference.videoPreviewSource)}`;
    }
    if (!storageKey || !["image", "video", "character"].includes(reference.kind)) return "";
    return `${reference.kind}:${storageKey}`;
}

function resolveReferencePreview(reference: CanvasResourceReference, identity: string, projectId?: string) {
    const teamContext = isTeamCanvasContext();
    const storageKey = previewStorageKey(reference);
    if (reference.kind === "video" && !storageKey) return Promise.resolve(safeResourcePreviewFallback(reference.previewUrl));
    const cached = teamContext ? undefined : previewPromiseCache.get(identity);
    if (cached) return cached;
    if (reference.drawingId && projectId) {
        const pending = loadCanvasDrawingPreview(projectId, reference.drawingId)
            .then((preview) => preview ? blobToDataUrl(preview) : safeResourcePreviewFallback(reference.previewUrl))
            .catch(() => safeResourcePreviewFallback(reference.previewUrl))
            .then((url) => {
                if (!url && !teamContext) previewPromiseCache.delete(identity);
                return url;
            });
        if (!teamContext) previewPromiseCache.set(identity, pending);
        return pending;
    }
    const resourceId = ownedResourceIdFromMediaRef(storageKey, reference.previewUrl);
    if (resourceId) return cacheResourceImagePreviewObjectUrl(resourceStorageKey(resourceId), 512).catch(() => "");
    const pending = resolveImageUrl(storageKey, reference.previewUrl || "", { cacheMiss: true })
        .catch(() => safeResourcePreviewFallback(reference.previewUrl))
        .then((url) => {
            if (!url && !teamContext) previewPromiseCache.delete(identity);
            return url;
        });
    if (!teamContext) previewPromiseCache.set(identity, pending);
    return pending;
}

function blobToDataUrl(blob: Blob) {
    return new Promise<string>((resolve, reject) => {
        const reader = new FileReader();
        reader.onerror = () => reject(reader.error || new Error("读取绘图预览失败"));
        reader.onload = () => resolve(typeof reader.result === "string" ? reader.result : "");
        reader.readAsDataURL(blob);
    });
}
