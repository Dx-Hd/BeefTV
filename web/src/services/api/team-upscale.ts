import { http } from "@/services/api/request";
import type { TeamGenerationCharge, TeamGenerationStatus } from "@/services/api/team-member";
import { UPSCALE_ESTIMATE_TIMEOUT_MS, UPSCALE_RECOVER_TIMEOUT_MS, type UpscaleCapability } from "@/services/api/media-upscale";

export type TeamUpscaleTarget = { canvasId: string; processorNodeId: string; sourceNodeId: string; outputNodeId: string };
export type TeamUpscaleQuote = TeamUpscaleTarget & {
    canvasRevision: number;
    modelKey: string;
    quoteHash: string;
    pricing: { rateRevision: number; mediaType: "image" | "video"; mode: string; model: string; scale: number; outputFormat: string; sourceWidth: number; sourceHeight: number; durationMs?: number; maxSourcePixels: number; pointsPerUnit: number; points: number };
};
export type TeamUpscaleRequest = TeamUpscaleTarget & { operationId: string; canvasRevision: number; rateRevision: number; quoteHash: string };
export type TeamUpscaleCharge = TeamGenerationCharge & { teamId: string; kind: "upscale"; modelKey: string; canvasRevision: number; rateRevision: number };
export type TeamUpscaleBatchItem = Omit<TeamUpscaleTarget, "canvasId">;
export type TeamUpscaleBatchQuote = { canvasId: string; canvasRevision: number; items: TeamUpscaleQuote[]; totalPoints: number };
export type TeamUpscaleBatchRequest = { operationId: string; canvasId: string; canvasRevision: number; items: Array<TeamUpscaleBatchItem & { rateRevision: number; quoteHash: string }> };
export type TeamUpscaleBatchResult = { charges: TeamUpscaleCharge[]; points: number; replayed: boolean };

const config = (session: string, signal?: AbortSignal) => ({ headers: { Authorization: `Bearer ${session}` }, signal });
const batchInspectionTimeout = (count: number) => UPSCALE_ESTIMATE_TIMEOUT_MS * Math.max(1, Math.min(24, count));

export const teamUpscaleCapabilities = (session: string, signal?: AbortSignal) =>
    http.get<{ modes: UpscaleCapability[]; supportedSourceTypes: string[]; videoAvailable: boolean }>("/team/upscale/capabilities", config(session, signal));
export const quoteTeamUpscale = (session: string, target: TeamUpscaleTarget, signal?: AbortSignal) =>
    http.post<TeamUpscaleQuote>("/team/upscale/quote", target, { ...config(session, signal), timeout: UPSCALE_ESTIMATE_TIMEOUT_MS });
export const submitTeamUpscale = (session: string, request: TeamUpscaleRequest, signal?: AbortSignal) =>
    http.post<{ charge: TeamUpscaleCharge; replayed: boolean }>("/team/upscale/submit", request, { ...config(session, signal), timeout: UPSCALE_ESTIMATE_TIMEOUT_MS });
export const findTeamUpscaleByOperation = (session: string, operationId: string, signal?: AbortSignal) =>
    http.get<{ charge: TeamUpscaleCharge }>(`/team/upscale/by-operation/${encodeURIComponent(operationId)}`, config(session, signal));
export const quoteTeamUpscaleBatch = (session: string, canvasId: string, items: TeamUpscaleBatchItem[], signal?: AbortSignal) =>
    http.post<TeamUpscaleBatchQuote>("/team/upscale/batch/quote", { canvasId, items }, { ...config(session, signal), timeout: batchInspectionTimeout(items.length) });
export const submitTeamUpscaleBatch = (session: string, request: TeamUpscaleBatchRequest, signal?: AbortSignal) =>
    http.post<TeamUpscaleBatchResult>("/team/upscale/batch/submit", request, { ...config(session, signal), timeout: batchInspectionTimeout(request.items.length) });
export const findTeamUpscaleBatchByOperation = (session: string, operationId: string, signal?: AbortSignal) =>
    http.get<TeamUpscaleBatchResult>(`/team/upscale/batch/by-operation/${encodeURIComponent(operationId)}`, { ...config(session, signal), timeout: UPSCALE_RECOVER_TIMEOUT_MS });
export const teamUpscaleStatus = (session: string, taskId: string, signal?: AbortSignal) =>
    http.get<TeamGenerationStatus>(`/team/upscale/task/${encodeURIComponent(taskId)}`, config(session, signal));
export const cancelTeamUpscale = (session: string, taskId: string, signal?: AbortSignal) =>
    http.post<TeamGenerationStatus>(`/team/upscale/task/${encodeURIComponent(taskId)}/cancel`, {}, config(session, signal));
export const recoverTeamUpscale = (session: string, taskId: string, signal?: AbortSignal) =>
    http.post<TeamGenerationStatus>(`/team/upscale/task/${encodeURIComponent(taskId)}/recover`, {}, config(session, signal));
