import { ApiError } from "@/services/api/request";
import { getTeamCanvasSession, isTeamCanvasContext, requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import type { AgentCancelState, AssistantHistory, AssistantSessionList } from "./agent-assistant";

export type TeamAssistantQuote = {
    turnId: string;
    sessionId: string;
    callId: string;
    modelKey: string;
    points: number;
    canvasRevision: number;
    maxOutputTokens: number;
    configRevision: number;
    rateRevision: number;
};

export function matchesTeamAssistantQuote(quote: TeamAssistantQuote | null | undefined, turnId: string | undefined, sessionId: string | null): quote is TeamAssistantQuote {
    return Boolean(quote && turnId && sessionId && quote.turnId === turnId && quote.sessionId === sessionId &&
        typeof quote.callId === "string" && quote.callId.length > 0 && quote.callId.length <= 128 &&
        typeof quote.modelKey === "string" && quote.modelKey.length > 0 &&
        Number.isSafeInteger(quote.points) && quote.points >= 0 && Number.isSafeInteger(quote.canvasRevision) && quote.canvasRevision >= 1 &&
        Number.isSafeInteger(quote.maxOutputTokens) && quote.maxOutputTokens > 0 &&
        Number.isSafeInteger(quote.configRevision) && quote.configRevision >= 0 && Number.isSafeInteger(quote.rateRevision) && quote.rateRevision >= 0);
}

export function teamAssistantSession(canvasId?: string): TeamCanvasSession | undefined {
    const session = getTeamCanvasSession();
    if (!session && isTeamCanvasContext()) throw new Error("团队会话尚未就绪，请重新打开画布。");
    if (session && canvasId !== undefined && canvasId !== session.canvasId) throw new Error("当前团队画布已切换，请重新打开对话。");
    return session;
}

async function teamResponse(session: TeamCanvasSession, path: string, init: RequestInit = {}) {
    requireCurrentTeamCanvasSession(session);
    const response = await fetch(`/api/team/assistant${path}`, {
        ...init,
        headers: { "Content-Type": "application/json", Authorization: `Bearer ${session.auth.session}` },
        credentials: "same-origin",
        redirect: "error",
    });
    requireCurrentTeamCanvasSession(session);
    return response;
}

async function teamJSON<T>(session: TeamCanvasSession, path: string, init: RequestInit = {}): Promise<T> {
    const response = await teamResponse(session, path, init);
    let payload: { code?: number; data?: T; reason?: string; msg?: string } | null = null;
    try { payload = await response.json(); } catch { /* 不把非 JSON 响应当作成功。 */ }
    if (!response.ok || payload?.code !== 0 || payload.data === undefined) {
        throw new ApiError(payload?.msg || "团队助手暂时不可用，请稍后重试。", { status: response.status, reason: payload?.reason });
    }
    return payload.data;
}

const post = (body: unknown, signal?: AbortSignal): RequestInit => ({ method: "POST", body: JSON.stringify(body), signal });

export function teamAssistantStatus(session: TeamCanvasSession) {
    return teamJSON<{ available: boolean; reason?: string }>(session, `/status?canvasId=${encodeURIComponent(session.canvasId)}`);
}

export function teamAssistantSessions(session: TeamCanvasSession) {
    return teamJSON<AssistantSessionList>(session, `/sessions?canvasId=${encodeURIComponent(session.canvasId)}`);
}

export function teamAssistantHistory(session: TeamCanvasSession, sessionId?: string) {
    const query = new URLSearchParams({ canvasId: session.canvasId });
    if (sessionId) query.set("sessionId", sessionId);
    return teamJSON<AssistantHistory & { active?: AssistantHistory["active"] & { teamModelQuote?: TeamAssistantQuote } }>(session, `/history?${query}`);
}

export async function createTeamAssistantSession(session: TeamCanvasSession) {
    const result = await teamJSON<{ sessionId: string }>(session, "/sessions", post({ canvasId: session.canvasId }));
    if (!result.sessionId) throw new Error("没能新建对话，请重试。");
    return result.sessionId;
}

export async function activateTeamAssistantSession(session: TeamCanvasSession, sessionId: string) {
    const result = await teamJSON<{ sessionId: string }>(session, "/sessions/activate", post({ canvasId: session.canvasId, sessionId }));
    if (!result.sessionId) throw new Error("没能切换对话，请重试。");
    return result.sessionId;
}

export function deleteTeamAssistantSession(session: TeamCanvasSession, sessionId: string) {
    const query = new URLSearchParams({ canvasId: session.canvasId, sessionId });
    return teamJSON<{ deleted: boolean; sessionId: string; currentSessionId: string | null }>(session, `/sessions?${query}`, { method: "DELETE" });
}

export async function beginTeamAssistantTurn(session: TeamCanvasSession, permission: "read" | "edit", signal?: AbortSignal) {
    const result = await teamJSON<{ turnId: string }>(session, "/turns", post({ canvasId: session.canvasId, permission }, signal));
    if (!/^[a-f0-9]{48}$/.test(result.turnId || "")) throw new Error("没能开始对话，请重试。");
    return result.turnId;
}

export function streamTeamAssistant(session: TeamCanvasSession, body: Record<string, unknown>, signal?: AbortSignal) {
    return teamResponse(session, "/chat", post(body, signal));
}

export function cancelTeamAssistant(session: TeamCanvasSession, target?: { sessionId: string; requestId: string }) {
    return teamJSON<{ state?: AgentCancelState }>(session, "/cancel", post({ canvasId: session.canvasId, ...target }));
}

export function decideTeamAssistantQuote(session: TeamCanvasSession, quote: TeamAssistantQuote, accepted: boolean) {
    return teamJSON<{ accepted: boolean }>(session, "/chat/confirm", post({ canvasId: session.canvasId, ...quote, accepted }));
}
