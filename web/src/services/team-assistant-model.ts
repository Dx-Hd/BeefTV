import { useEffect, useSyncExternalStore } from "react";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import type { AssistantAttachment, AssistantTurn } from "@/services/api/agent-assistant";

type TeamAssistantModel = { modelKey: string; displayName: string; pointsPerCall: number; maxOutputTokens: number; configRevision: number; rateRevision: number };
type Snapshot = { models: TeamAssistantModel[]; selected: string; status: "loading" | "ready" | "error" };
const empty: Snapshot = { models: [], selected: "", status: "loading" };
const snapshots = new WeakMap<TeamCanvasSession, Snapshot>();
const requests = new WeakMap<TeamCanvasSession, Promise<void>>();
const listeners = new Set<() => void>();

export function teamAssistantMediaModelError(modelKey: string | undefined, attachments: readonly AssistantAttachment[], turns: readonly Pick<AssistantTurn, "attachments">[]) {
    if (/^gemini-/i.test(modelKey?.split("::")[1] || "")) return "";
    if (attachments.some(item => item.kind === "audio")) return "请先选择支持原生音频的 Gemini 兼容模型。";
    if (turns.some(turn => turn.attachments?.some(item => item.kind === "audio"))) return "这段对话包含音频，请使用支持原生音频的 Gemini 兼容模型，或新建对话。";
    return "";
}

export function teamAssistantModelSnapshot(session: TeamCanvasSession): Snapshot {
    return snapshots.get(session) || empty;
}

export function selectTeamAssistantModel(session: TeamCanvasSession, modelKey: string) {
    requireCurrentTeamCanvasSession(session);
    const snapshot = teamAssistantModelSnapshot(session);
    if (!snapshot.models.some(model => model.modelKey === modelKey)) return;
    snapshots.set(session, { ...snapshot, selected: modelKey });
    listeners.forEach(listener => listener());
}

export function loadTeamAssistantModels(session: TeamCanvasSession) {
    const existing = requests.get(session);
    if (existing) return existing;
    const request = (async () => {
        requireCurrentTeamCanvasSession(session);
        const response = await fetch("/api/team/text-models", { headers: { Authorization: `Bearer ${session.auth.session}` }, credentials: "same-origin", redirect: "error" });
        requireCurrentTeamCanvasSession(session);
        const payload = await response.json() as { code?: number; data?: { models?: unknown } };
        if (!response.ok || payload.code !== 0 || !Array.isArray(payload.data?.models)) throw new Error("团队文本模型不可用");
        const models = payload.data.models.filter((item): item is TeamAssistantModel => Boolean(item && typeof item === "object" &&
            typeof item.modelKey === "string" && item.modelKey.includes("::") && typeof item.displayName === "string" &&
            item.capability === "text" && item.protocol === "chat-completion" && Number.isSafeInteger(item.pointsPerCall) && item.pointsPerCall >= 0 &&
            Number.isSafeInteger(item.maxOutputTokens) && item.maxOutputTokens > 0 && item.maxOutputTokens <= 1000000 &&
            Number.isSafeInteger(item.configRevision) && item.configRevision >= 0 && Number.isSafeInteger(item.rateRevision) && item.rateRevision >= 0));
        const selected = teamAssistantModelSnapshot(session).selected;
        snapshots.set(session, { models, selected: models.some(model => model.modelKey === selected) ? selected : models[0]?.modelKey || "", status: "ready" });
    })().catch(() => {
        snapshots.set(session, { models: [], selected: "", status: "error" });
    }).finally(() => { requests.delete(session); listeners.forEach(listener => listener()); });
    requests.set(session, request);
    return request;
}

export function useTeamAssistantModels(session: TeamCanvasSession) {
    const snapshot = useSyncExternalStore(
        listener => { listeners.add(listener); return () => { listeners.delete(listener); }; },
        () => teamAssistantModelSnapshot(session),
        () => empty,
    );
    useEffect(() => { if (snapshot.status === "loading") void loadTeamAssistantModels(session); }, [session, snapshot.status]);
    return snapshot;
}
