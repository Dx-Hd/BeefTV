import { nanoid } from "nanoid";

import { ApiError, http } from "@/services/api/request";
import { teamCanvas } from "@/services/api/team-member";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";

function creationIntentKey(session: TeamCanvasSession) {
    return `team-canvas-create:${JSON.stringify([session.auth.member.teamId, session.auth.member.id, session.canvasId])}`;
}

export function teamCanvasCreationIntent(session: TeamCanvasSession): { id: string; fresh: boolean } {
    requireCurrentTeamCanvasSession(session);
    try {
        const key = creationIntentKey(session);
        const stored = window.sessionStorage.getItem(key);
        if (stored) {
            if (!/^[A-Za-z0-9_-]{21}$/.test(stored)) throw new Error("画布创建记录无效");
            return { id: stored, fresh: false };
        }
        const id = nanoid();
        window.sessionStorage.setItem(key, id);
        if (window.sessionStorage.getItem(key) !== id) throw new Error("画布创建记录未保存");
        return { id, fresh: true };
    } catch (error) {
        throw new Error("无法保存画布创建记录，请检查浏览器存储后重试", { cause: error });
    }
}

export function clearTeamCanvasCreationIntent(session: TeamCanvasSession, id: string): void {
    const key = creationIntentKey(session);
    if (window.sessionStorage.getItem(key) === id) window.sessionStorage.removeItem(key);
}

export async function createTeamCanvasRequest(session: TeamCanvasSession, id: string, signal: AbortSignal): Promise<void> {
    requireCurrentTeamCanvasSession(session);
    signal.throwIfAborted();
    try {
        const receipt = await http.post<{ id: string; revision: number }>("/team/canvases", {
            document: { id, title: "未命名画布", revision: 0, nodes: [], connections: [] },
        }, { headers: { Authorization: `Bearer ${session.auth.session}` }, signal });
        requireCurrentTeamCanvasSession(session);
        signal.throwIfAborted();
        if (receipt?.id !== id || !Number.isSafeInteger(receipt.revision) || receipt.revision < 1) throw new Error("画布创建回执无效");
    } catch (error) {
        signal.throwIfAborted();
        requireCurrentTeamCanvasSession(session);
        if (error instanceof ApiError && error.status && error.status < 500 && ![408, 409, 425, 429].includes(error.status)) throw error;
        try {
            const existing = await teamCanvas(session.auth.session, id, signal);
            requireCurrentTeamCanvasSession(session);
            signal.throwIfAborted();
            if (existing.id !== id || !Number.isSafeInteger(existing.revision) || !existing.revision || existing.revision < 1) throw new Error("画布回执无效");
        } catch (cause) {
            signal.throwIfAborted();
            requireCurrentTeamCanvasSession(session);
            if (cause instanceof ApiError && cause.status === 401) throw cause;
            throw new Error("画布创建结果未确认，请再次点击新建画布核对", { cause });
        }
    }
}
