import type { TeamCanvas, TeamSession } from "@/services/api/team-member";

export type TeamCanvasSession = {
    auth: TeamSession;
    canvasId: string;
    /** The frame has authorized and reconciled this document before mounting the editor. */
    initialDocumentLoaded?: true;
    openingDocument?: TeamCanvas;
    scope: string;
};

let activeSession: TeamCanvasSession | undefined;
let sessionLifetime: AbortController | undefined;
let restoreFetch: (() => void) | undefined;
let pendingOpen: { auth: TeamSession; document: TeamCanvas } | undefined;

export function prepareTeamCanvasOpen(source: TeamCanvasSession, document: TeamCanvas) {
    requireCurrentTeamCanvasSession(source);
    pendingOpen = { auth: source.auth, document };
}

function isEmbeddedTeamCanvas() {
    return typeof window !== "undefined" && window.parent !== window && new URLSearchParams(window.location?.search).get("editor") === "1";
}

export function isTeamCanvasContext() {
    return Boolean(activeSession) || isEmbeddedTeamCanvas();
}

export function protectTeamCanvasFetch() {
    if (!isEmbeddedTeamCanvas()) return;
    const previous = globalThis.fetch;
    globalThis.fetch = (input, init) => {
        const request = new Request(input, init);
        const url = new URL(request.url);
        if (url.protocol !== "blob:" && url.protocol !== "data:" && (url.origin !== window.location.origin || (url.pathname.startsWith("/api/") && !url.pathname.startsWith("/api/team/")))) {
            return Promise.reject(new Error("该操作暂未接入团队工作区"));
        }
        return previous(request);
    };
}

export function startTeamCanvasSession(auth: TeamSession, canvasId: string): TeamCanvasSession {
    if (!auth.session || !auth.member.id || !auth.member.teamId || !canvasId) throw new Error("团队画布会话无效，请重新进入团队");
    if (activeSession) throw new Error("请先关闭当前团队画布");
    const session: TeamCanvasSession = { auth, canvasId, scope: `team-workspace-v1:${auth.member.teamId}:${auth.member.id}:${auth.member.role === "viewer" ? "viewer" : "editor"}` };
    // A menu switch has just read this document with the same credentials.
    // Only its immediate destination, after member revalidation, may consume it.
    const pending = pendingOpen;
    pendingOpen = undefined;
    if (pending?.document.id === canvasId && pending.auth.session === auth.session
        && pending.auth.member.id === auth.member.id && pending.auth.member.teamId === auth.member.teamId
        && pending.auth.member.role === auth.member.role && auth.member.active) {
        session.openingDocument = pending.document;
    }
    activeSession = session;
    sessionLifetime = new AbortController();
    if (typeof window !== "undefined") {
        const previous = globalThis.fetch;
        const guarded: typeof fetch = (input, init) => {
            const request = new Request(input, init);
            const url = new URL(request.url);
            if (url.protocol === "blob:" || url.protocol === "data:") return previous(request);
            if (url.origin !== window.location.origin || (url.pathname.startsWith("/api/") && !url.pathname.startsWith("/api/team/"))) {
                return Promise.reject(new Error("该操作暂未接入团队工作区"));
            }
            if (!url.pathname.startsWith("/api/team/") || url.pathname.startsWith("/api/team/account/")) return previous(request);
            const headers = new Headers(request.headers);
            if (!headers.has("Authorization")) headers.set("Authorization", `Bearer ${session.auth.session}`);
            return previous(new Request(request, { headers }));
        };
        globalThis.fetch = guarded;
        restoreFetch = () => { if (globalThis.fetch === guarded) globalThis.fetch = previous; };
    }
    return session;
}

export function getTeamCanvasSession() {
    return activeSession;
}

export function requireCurrentTeamCanvasSession(session: TeamCanvasSession) {
    if (activeSession !== session) throw new Error("团队已切换，请重新打开画布");
}

export function teamCanvasLifetimeSignal(session: TeamCanvasSession): AbortSignal {
    requireCurrentTeamCanvasSession(session);
    return sessionLifetime!.signal;
}

export function endTeamCanvasSession(session: TeamCanvasSession) {
    if (activeSession !== session) return;
    activeSession = undefined;
    sessionLifetime?.abort();
    sessionLifetime = undefined;
    restoreFetch?.();
    restoreFetch = undefined;
}
