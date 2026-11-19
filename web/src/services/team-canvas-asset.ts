import { createClientId } from "@/lib/client-id";
import { isEmbeddedRuntime } from "@/lib/embedded-runtime";
import { resourceIdFromStorageKey } from "@/lib/resource-reference";
import * as userScope from "@/lib/user-scope";
import { ApiError, http } from "@/services/api/request";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import type { Asset, ImageAsset } from "@/stores/use-asset-store";

function teamAssetDocument(asset: Asset): Asset {
    if (asset.kind !== "image" && asset.kind !== "video" && asset.kind !== "audio" && asset.kind !== "model") return asset;
    const data = { ...asset.data };
    if ("url" in data && data.url.startsWith("blob:")) data.url = "";
    if ("dataUrl" in data && data.dataUrl.startsWith("blob:")) data.dataUrl = "";
    return { ...asset, coverUrl: asset.coverUrl.startsWith("blob:") ? "" : asset.coverUrl, data } as Asset;
}

function sameTeamAsset(existing: unknown, submitted: Asset) {
    if (!existing || typeof existing !== "object") return false;
    const record = existing as { id?: unknown; kind?: unknown; data?: unknown };
    if (record.id !== submitted.id || record.kind !== submitted.kind || !record.data || typeof record.data !== "object") return false;
    const data = record.data as { content?: unknown; storageKey?: unknown };
    if (submitted.kind === "text") return data.content === submitted.data.content;
    if ("storageKey" in submitted.data) return Boolean(submitted.data.storageKey && data.storageKey === submitted.data.storageKey);
    return false;
}

export async function persistTeamCanvasAsset(session: TeamCanvasSession, asset: Asset, signal?: AbortSignal) {
    requireCurrentTeamCanvasSession(session);
    const document = teamAssetDocument(asset);
    const config = { headers: { Authorization: `Bearer ${session.auth.session}` }, signal };
    let receipt: { id: string };
    try {
        receipt = await http.post<{ id: string }>("/team/assets", { document }, config);
    } catch (error) {
        requireCurrentTeamCanvasSession(session);
        signal?.throwIfAborted();
        if (error instanceof ApiError && error.status !== 409 && error.status !== undefined && !error.retryable) throw error;
        try {
            const existing = await http.get<unknown>(`/team/assets/${encodeURIComponent(asset.id)}`, config);
            requireCurrentTeamCanvasSession(session);
            signal?.throwIfAborted();
            if (sameTeamAsset(existing, document)) return;
        } catch {
            requireCurrentTeamCanvasSession(session);
            signal?.throwIfAborted();
        }
        throw error;
    }
    requireCurrentTeamCanvasSession(session);
    signal?.throwIfAborted();
    if (receipt?.id !== asset.id) throw new Error("团队素材保存回执无效，请重新核对");
}

const promotedImageIds = new WeakMap<TeamCanvasSession, Map<string, string>>();
const PROMOTION_SOURCE = "teamCanvasPromotionSourceAssetId";

function sameProjectedTeamImage(existing: Asset, expected: ImageAsset) {
    const source = expected.metadata?.[PROMOTION_SOURCE];
    return sameTeamAsset(existing, expected) && (source === undefined || existing.metadata?.[PROMOTION_SOURCE] === source);
}

function promotedImageId(session: TeamCanvasSession, sourceId: string, storageKey: string) {
    let ids = promotedImageIds.get(session);
    if (!ids) { ids = new Map(); promotedImageIds.set(session, ids); }
    const key = JSON.stringify([sourceId, storageKey]);
    let id = ids.get(key);
    if (!id) {
        do { id = `team-image-${createClientId()}`; } while (id === sourceId);
        ids.set(key, id);
    }
    return id;
}

async function readTeamImageAsset(session: TeamCanvasSession, id: string, signal?: AbortSignal) {
    requireCurrentTeamCanvasSession(session);
    signal?.throwIfAborted();
    const asset = await http.get<unknown>(`/team/assets/${encodeURIComponent(id)}`, {
        headers: { Authorization: `Bearer ${session.auth.session}` }, signal,
    });
    requireCurrentTeamCanvasSession(session);
    signal?.throwIfAborted();
    return asset;
}

function requireTeamAssetScope(session: TeamCanvasSession, scope: string, signal?: AbortSignal) {
    requireCurrentTeamCanvasSession(session);
    signal?.throwIfAborted();
    if (userScope.getActiveUserScope() !== scope) throw new Error("团队素材作用域已切换，请重新打开画布");
}

async function projectConfirmedTeamImage(
    assertCurrent: () => void,
    scope: string,
    store: typeof import("@/stores/use-asset-store"),
    expected: ImageAsset,
    document: unknown,
) {
    const { normalizeWorkspaceAssetPayload } = await import("@/services/workspace-asset-read");
    assertCurrent();
    const confirmed = normalizeWorkspaceAssetPayload(document);
    if (confirmed.kind !== "image" || !sameTeamAsset(confirmed, expected)) throw new Error("团队素材投影不一致，请重新核对");
    store.runAssetStoreProjection(() => store.useAssetStore.setState((state) => {
        assertCurrent();
        if (store.peekAssetStoreDraft(scope, confirmed.id)) throw new Error("团队素材存在未处理的本地草稿，请先处理后重试");
        if (state.assets.some((item) => item.id === confirmed.id && !sameProjectedTeamImage(item, confirmed))) {
            throw new Error("团队素材与本地记录不一致，请重新核对");
        }
        const present = state.assets.some((item) => item.id === confirmed.id);
        return { assets: present ? state.assets.map((item) => item.id === confirmed.id ? confirmed : item) : [confirmed, ...state.assets] };
    }));
    assertCurrent();
}

export async function prepareTeamCanvasImageAsset(session: TeamCanvasSession, asset: ImageAsset, storageKey: string, signal?: AbortSignal): Promise<string> {
    requireCurrentTeamCanvasSession(session);
    signal?.throwIfAborted();
    if (session.auth.member.role === "viewer") throw new ApiError("查看成员不能编辑画布", { status: 403 });
    const scope = userScope.getActiveUserScope();
    const teamScope = isEmbeddedRuntime() ? `embedded-workspace-v1:${session.scope}` : session.scope;
    if (scope !== teamScope) throw new Error("团队素材作用域不匹配，请重新打开画布");
    const resourceId = resourceIdFromStorageKey(storageKey);
    if (asset.kind !== "image" || !asset.id || asset.id.trim() !== asset.id || !resourceId || resourceId.trim() !== resourceId) {
        throw new Error("团队图片素材或资源无效");
    }
    let scopeChanged = false;
    const scopeAbort = new AbortController();
    const unwatchScope = userScope.onStorageNamespaceChange(() => { scopeChanged = true; scopeAbort.abort(); });
    const scopedSignal = signal ? AbortSignal.any([signal, scopeAbort.signal]) : scopeAbort.signal;
    const assertCurrent = () => {
        if (scopeChanged) throw new Error("团队素材作用域已切换，请重新打开画布");
        requireTeamAssetScope(session, scope, scopedSignal);
    };
    try {
        assertCurrent();
        const store = await import("@/stores/use-asset-store");
        assertCurrent();
        await store.hydrateAssetStoreDrafts(scope);
        assertCurrent();
        const originalResourceId = resourceIdFromStorageKey(asset.data.storageKey);
        let existing: unknown;
        if (originalResourceId) {
            if (asset.data.storageKey !== storageKey) throw new Error("团队素材与图片资源不一致，请重新选择");
            if (store.peekAssetStoreDraft(scope, asset.id)) throw new Error("团队素材存在未处理的本地草稿，请先处理后重试");
            existing = await readTeamImageAsset(session, asset.id, scopedSignal);
            assertCurrent();
            if (!sameTeamAsset(existing, asset)) throw new Error("团队素材与图片资源不一致，请重新选择");
        }
        const { lookupTeamResource } = await import("@/services/team-resource");
        assertCurrent();
        const resource = await lookupTeamResource(session, resourceId, { signal: scopedSignal });
        assertCurrent();
        if (resource.kind !== "image" || resource.status !== "ready" || resource.size <= 0) throw new Error("团队图片资源不可用，请重新选择");
        if (originalResourceId) {
            await projectConfirmedTeamImage(assertCurrent, scope, store, asset, existing);
            assertCurrent();
            return asset.id;
        }

        const id = promotedImageId(session, asset.id, storageKey);
        if (store.peekAssetStoreDraft(scope, id)) throw new Error("团队素材存在未处理的本地草稿，请先处理后重试");
        const now = new Date().toISOString();
        const promoted: ImageAsset = {
            id, kind: "image", title: asset.title, coverUrl: "", tags: [...asset.tags],
            ...(asset.category ? { category: asset.category } : {}),
            metadata: { [PROMOTION_SOURCE]: asset.id, ...(typeof asset.metadata?.prompt === "string" ? { prompt: asset.metadata.prompt } : {}) },
            data: { ...asset.data, dataUrl: "", storageKey }, createdAt: now, updatedAt: now,
        };
        if (store.useAssetStore.getState().assets.some((item) => item.id === id && !sameProjectedTeamImage(item, promoted))) {
            throw new Error("团队素材与本地记录不一致，请重新核对");
        }
        await persistTeamCanvasAsset(session, promoted, scopedSignal);
        assertCurrent();
        existing = await readTeamImageAsset(session, id, scopedSignal);
        assertCurrent();
        const metadata = existing && typeof existing === "object" && "metadata" in existing ? existing.metadata : undefined;
        if (!sameTeamAsset(existing, promoted) || !metadata || typeof metadata !== "object" || !(PROMOTION_SOURCE in metadata) || metadata[PROMOTION_SOURCE] !== asset.id) {
            throw new Error("团队素材登记回执不匹配，请重新核对");
        }
        await projectConfirmedTeamImage(assertCurrent, scope, store, promoted, existing);
        assertCurrent();
        return id;
    } catch (error) {
        if (scopeChanged) throw new Error("团队素材作用域已切换，请重新打开画布");
        throw error;
    } finally {
        unwatchScope();
    }
}
