import type { ArtCritiqueNodeState } from "@/lib/art-critique/contracts";
import type { TeamArtCritiqueQuote, TeamArtCritiqueReceipt, TeamArtCritiqueStageRequest, TeamArtCritiqueTransport } from "@/services/team-art-critique-execution";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import { assertArtCritiqueOwner, captureArtCritiqueOwner } from "@/services/team-art-critique-scope";
import { http } from "@/services/api/request";

function config(session: TeamCanvasSession, signal?: AbortSignal) {
    requireCurrentTeamCanvasSession(session);
    return { headers: { Authorization: `Bearer ${session.auth.session}` }, signal };
}

export const teamArtCritiqueTransport: TeamArtCritiqueTransport = {
    async lookup(session, _runId, request, signal) {
        const owner = captureArtCritiqueOwner(session);
        const result = await http.post<TeamArtCritiqueReceipt>("/team/art-critique/lookup", { request }, config(session, signal));
        assertArtCritiqueOwner(owner);
        return result;
    },
    async quote(session, request, signal) {
        const owner = captureArtCritiqueOwner(session);
        const result = await http.post<TeamArtCritiqueQuote>("/team/art-critique/quote", request, config(session, signal));
        assertArtCritiqueOwner(owner);
        return result;
    },
    async resume(session, _runId, request, signal) {
        const owner = captureArtCritiqueOwner(session);
        const result = await http.post<TeamArtCritiqueReceipt>("/team/art-critique/resume", { request }, { ...config(session, signal), timeout: 0 });
        assertArtCritiqueOwner(owner);
        return result;
    },
    async submit(session, _runId, request, quote, signal) {
        const owner = captureArtCritiqueOwner(session);
        const result = await http.post<{ receipt: TeamArtCritiqueReceipt; replayed: boolean }>("/team/art-critique/submit", { request, quote, confirmed: true }, { ...config(session, signal), timeout: 0 });
        assertArtCritiqueOwner(owner);
        return result.receipt;
    },
};

export type TeamArtCritiqueModel = {
    modelKey: string;
    displayName: string;
    configRevision: number;
    rateRevision: number;
    maxOutputTokens: number;
    maxImageBytes: number;
    maxImagePixels: number;
    stages: Array<{ stage: string; points: number }>;
};

export async function getTeamArtCritiqueModels(session: TeamCanvasSession, signal?: AbortSignal) {
    const owner = captureArtCritiqueOwner(session);
    const result = await http.get<{ models: TeamArtCritiqueModel[] }>("/team/art-critique/models", config(session, signal));
    assertArtCritiqueOwner(owner);
    return result.models;
}

export type TeamArtCritiqueReportVerification = {
    status: "missing" | "unverified" | "verified" | "stale";
    canvasId: string;
    nodeId: string;
    canvasRevision: number;
    runId?: string;
    deliveredRevision?: number;
    stateSha256?: string;
    verifiedState?: ArtCritiqueNodeState;
};

export async function verifyTeamArtCritiqueReport(session: TeamCanvasSession, nodeId: string, signal?: AbortSignal) {
    const owner = captureArtCritiqueOwner(session);
    const result = await http.get<TeamArtCritiqueReportVerification>("/team/art-critique/report", { ...config(session, signal), params: { canvasId: session.canvasId, nodeId } });
    assertArtCritiqueOwner(owner);
    if (result.canvasId !== session.canvasId || result.nodeId !== nodeId || !Number.isSafeInteger(result.canvasRevision) || result.canvasRevision < 1 || !["missing", "unverified", "verified", "stale"].includes(result.status)) throw new Error("团队批改报告核验回执无效");
    if (result.status === "verified" || result.status === "stale") {
        if (!result.runId || !Number.isSafeInteger(result.deliveredRevision) || !result.deliveredRevision || result.deliveredRevision < 1 || result.deliveredRevision > result.canvasRevision || !result.stateSha256 || !/^[a-f0-9]{64}$/.test(result.stateSha256) || !result.verifiedState || result.verifiedState.status !== "completed" || result.verifiedState.lastRunId !== result.runId || !result.verifiedState.report) throw new Error("团队批改报告核验回执无效");
    } else if (result.verifiedState !== undefined || result.stateSha256 !== undefined || result.runId !== undefined) throw new Error("团队批改报告核验回执无效");
    return result;
}

export type TeamArtCritiqueActiveRun = {
    state: "missing" | "open" | "review";
    runId?: string;
    canvasId?: string;
    canvasRevision?: number;
    nodeId?: string;
    sourceNodeId?: string;
    resourceId?: string;
    contentSha256?: string;
    modelKey?: string;
    configRevision: number;
    request?: TeamArtCritiqueStageRequest;
    receipt?: TeamArtCritiqueReceipt;
};

export async function getActiveTeamArtCritique(session: TeamCanvasSession, nodeId: string, signal?: AbortSignal) {
    const owner = captureArtCritiqueOwner(session);
    const result = await http.get<TeamArtCritiqueActiveRun>("/team/art-critique/active", { ...config(session, signal), params: { canvasId: session.canvasId, nodeId } });
    assertArtCritiqueOwner(owner);
    return result;
}

export async function cancelTeamArtCritique(session: TeamCanvasSession, request: TeamArtCritiqueStageRequest, signal?: AbortSignal) {
    const owner = captureArtCritiqueOwner(session);
    const result = await http.post<TeamArtCritiqueReceipt>("/team/art-critique/cancel", { request }, config(session, signal));
    assertArtCritiqueOwner(owner);
    return result;
}

export type TeamArtCritiqueDelivery = {
    runId: string;
    canvasId: string;
    canvasRevision: number;
    nodeId: string;
    sourceNodeId: string;
    resourceId: string;
    contentSha256: string;
    state: ArtCritiqueNodeState;
};

export async function applyTeamArtCritique(session: TeamCanvasSession, delivery: TeamArtCritiqueDelivery, signal?: AbortSignal) {
    const owner = captureArtCritiqueOwner(session);
    const result = await http.post<{ runId: string; canvasId: string; nodeId: string; revision: number; replayed: boolean }>("/team/art-critique/apply", delivery, config(session, signal));
    assertArtCritiqueOwner(owner);
    return result;
}
