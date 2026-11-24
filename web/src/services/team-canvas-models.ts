import { useEffect, useSyncExternalStore } from "react";

import { versionedVideoCapability, type ModelCapabilityConfig, type VideoCapabilityConfig } from "@/lib/model-capabilities";
import { http } from "@/services/api/request";
import { canvasVideoAudioSetting } from "@/lib/video-generation-options";
import { teamAudioPointRates, teamImagePointRates, teamPointRates, type TeamAudioPointRate, type TeamImagePointRate, type TeamPointRate } from "@/services/api/team-member";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";

export type TeamAudioOptions = {
    defaultVoice: string;
    defaultFormat: string;
    allowCustomVoice: boolean;
    speed: { min: number; max: number; default: number };
    voices: Array<{ id: string; name: string }>;
    instructionsSupported: boolean;
};

export type CanvasReferenceLimits = Pick<VideoCapabilityConfig["references"], "maxImages" | "maxVideos" | "maxAudios" | "totalReferences">;

export type TeamCanvasModel = {
    modelKey: string;
    displayName: string;
    capability: "image" | "video" | "audio" | "text";
    protocol: string;
    capabilityConfig?: ModelCapabilityConfig;
    canvasReferenceLimits?: CanvasReferenceLimits;
    videoCapabilitiesVersion?: string;
    supportsFirstFrame?: boolean;
    audioOptions?: TeamAudioOptions;
    pointsPerCall?: number;
    maxOutputTokens?: number;
    configRevision?: number;
    rateRevision?: number;
};

export type TeamCanvasTextModel = TeamCanvasModel & { capability: "text"; pointsPerCall: number; maxOutputTokens: number; configRevision: number; rateRevision: number };

export type TeamCanvasCatalog = {
    models: TeamCanvasModel[];
    imageRates: TeamImagePointRate[];
    videoRates: TeamPointRate[];
    audioRates: TeamAudioPointRate[];
    status: "loading" | "ready" | "error";
    textStatus?: "loading" | "ready" | "error";
};

const empty: TeamCanvasCatalog = { models: [], imageRates: [], videoRates: [], audioRates: [], status: "loading", textStatus: "loading" };
const catalogs = new WeakMap<TeamCanvasSession, TeamCanvasCatalog>();
const requests = new WeakMap<TeamCanvasSession, Promise<void>>();
const textRequests = new WeakMap<TeamCanvasSession, Promise<void>>();
const listeners = new Set<() => void>();

export function teamCanvasCatalog(session: TeamCanvasSession): TeamCanvasCatalog {
    return catalogs.get(session) || empty;
}

export function teamCanvasModel(session: TeamCanvasSession, key: string) {
    return teamCanvasCatalog(session).models.find((model) => model.modelKey === key);
}

export function teamModelSupportsFirstFrame(model: TeamCanvasModel | undefined): boolean {
    if (!model || model.capability !== "video") return false;
    if (typeof model.supportsFirstFrame === "boolean") return model.supportsFirstFrame;
    const video = versionedVideoCapability(model.capabilityConfig?.video, model.videoCapabilitiesVersion);
    return model.modelKey.startsWith("beeftv::") && Boolean(video?.operations?.includes("image_to_video"));
}

export function teamSelectedVideoSupportsFirstFrame(session: TeamCanvasSession | null | undefined, modelKey: string): boolean {
    if (!session) return true;
    const trimmed = modelKey.trim();
    if (!trimmed) return true;
    const catalog = teamCanvasCatalog(session);
    const model = catalog.models.find((item) => item.modelKey === trimmed);
    if (model) return teamModelSupportsFirstFrame(model);
    if (catalog.status === "ready") return false;
    return trimmed.startsWith("beeftv::");
}

export function teamVideoModelSwitchMetadataPatch(
    session: TeamCanvasSession | null | undefined,
    modelKey: string,
    existingOperation?: string,
): Record<string, undefined> | null {
    if (!session || teamSelectedVideoSupportsFirstFrame(session, modelKey)) return null;
    return {
        videoStartFrameNodeId: undefined,
        videoEndFrameNodeId: undefined,
        videoMiddleFrameNodeId: undefined,
        videoMiddleFrameTime: undefined,
        videoReferenceOrder: undefined,
        ...(existingOperation === "image_to_video" || existingOperation === "reference_to_video"
            ? { videoEditOperation: undefined }
            : null),
    };
}

export function teamFixedVideoAudio(model: TeamCanvasModel | undefined): boolean | undefined {
    if (model?.capability !== "video" || !model.modelKey.startsWith("beeftv::")) return undefined;
    const video = versionedVideoCapability(model.capabilityConfig?.video, model.videoCapabilitiesVersion);
    return video && !video.generateAudio.supported ? video.generateAudio.default : undefined;
}

export function teamVideoAudioSetting(model: TeamCanvasModel | undefined, rate: TeamPointRate | undefined, selected?: unknown) {
    const option = model?.capabilityConfig?.video?.generateAudio;
    const defaultEnabled = rate?.allowGenerateAudio === true && (!option || option.supported || option.default);
    return canvasVideoAudioSetting(selected, defaultEnabled, teamFixedVideoAudio(model));
}

export function fetchTeamCanvasModels(token: string, signal?: AbortSignal) {
    return http.get<{ models: TeamCanvasModel[] }>("/team/models", { headers: { Authorization: `Bearer ${token}` }, signal });
}

export function loadTeamCanvasCatalog(session: TeamCanvasSession): Promise<void> {
    const existing = requests.get(session);
    if (existing) return existing;
    const request = Promise.all([
        fetchTeamCanvasModels(session.auth.session),
        teamImagePointRates(session.auth.session),
        teamPointRates(session.auth.session),
        teamAudioPointRates(session.auth.session),
    ]).then(([catalog, imageRates, videoRates, audioRates]) => {
        requireCurrentTeamCanvasSession(session);
        if (!Array.isArray(catalog.models) || !Array.isArray(imageRates) || !Array.isArray(videoRates) || !Array.isArray(audioRates)) throw new Error("团队模型目录无效");
        const models = catalog.models.filter((item) => item && typeof item.modelKey === "string" && item.modelKey.includes("::") && typeof item.displayName === "string" && typeof item.protocol === "string" && ["image", "video", "audio"].includes(item.capability));
        const current = teamCanvasCatalog(session);
        catalogs.set(session, { ...current, models: [...models, ...current.models.filter((item) => item.capability === "text" && !models.some((media) => media.modelKey === item.modelKey))], imageRates, videoRates, audioRates, status: "ready" });
    }).catch(() => {
        const current = teamCanvasCatalog(session);
        catalogs.set(session, { ...current, models: current.models.filter((item) => item.capability === "text"), imageRates: [], videoRates: [], audioRates: [], status: "error" });
    }).finally(() => {
        requests.delete(session);
        listeners.forEach((listener) => listener());
    });
    requests.set(session, request);
    return request;
}

export function loadTeamCanvasTextCatalog(session: TeamCanvasSession): Promise<void> {
    const existing = textRequests.get(session);
    if (existing) return existing;
    const request = http.get<{ models: TeamCanvasTextModel[] }>("/team/text-models", { headers: { Authorization: `Bearer ${session.auth.session}` } })
        .then((catalog) => {
            requireCurrentTeamCanvasSession(session);
            if (!Array.isArray(catalog.models)) throw new Error("团队文本模型目录无效");
            const current = teamCanvasCatalog(session);
            const media = current.models.filter((item) => item.capability !== "text");
            const seen = new Set(media.map((item) => item.modelKey));
            const models = catalog.models.filter((item) => {
                const parts = typeof item?.modelKey === "string" ? item.modelKey.split("::") : [];
                const valid = parts.length === 2 && parts.every((part) => part.trim() && part === part.trim()) && !seen.has(item.modelKey) && typeof item.displayName === "string" && item.capability === "text" && item.protocol === "chat-completion" && Number.isSafeInteger(item.pointsPerCall) && item.pointsPerCall >= 0 && Number.isSafeInteger(item.maxOutputTokens) && item.maxOutputTokens >= 1 && item.maxOutputTokens <= 1000000 && Number.isSafeInteger(item.configRevision) && item.configRevision >= 0 && Number.isSafeInteger(item.rateRevision) && item.rateRevision >= 0;
                if (valid) seen.add(item.modelKey);
                return valid;
            });
            catalogs.set(session, { ...current, models: [...media, ...models], textStatus: "ready" });
        }).catch(() => {
            const current = teamCanvasCatalog(session);
            catalogs.set(session, { ...current, models: current.models.filter((item) => item.capability !== "text"), textStatus: "error" });
        }).finally(() => {
            textRequests.delete(session);
            listeners.forEach((listener) => listener());
        });
    textRequests.set(session, request);
    return request;
}

export function useTeamCanvasCatalog(session: TeamCanvasSession | undefined) {
    const snapshot = useSyncExternalStore(
        (listener) => { listeners.add(listener); return () => { listeners.delete(listener); }; },
        () => session ? teamCanvasCatalog(session) : empty,
        () => empty,
    );
    useEffect(() => {
        if (!session) return;
        if (teamCanvasCatalog(session).status === "loading") void loadTeamCanvasCatalog(session);
        if (teamCanvasCatalog(session).textStatus === "loading") void loadTeamCanvasTextCatalog(session);
        const retry = () => {
            const catalog = teamCanvasCatalog(session);
            if (catalog.status === "error") void loadTeamCanvasCatalog(session);
            if (catalog.textStatus === "error") void loadTeamCanvasTextCatalog(session);
        };
        if (typeof window === "undefined") return;
        window.addEventListener("focus", retry);
        window.addEventListener("online", retry);
        return () => { window.removeEventListener("focus", retry); window.removeEventListener("online", retry); };
    }, [session]);
    return snapshot;
}
