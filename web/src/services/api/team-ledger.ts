import { http } from "./request";
import { teamPointAdminPath } from "./team-member";

export type PointAvailability = { required: number; teamBalance: number; memberRemaining: number | null; available: number; shortage?: "team" | "member" | "both" };
export const getMyPointAvailability = (session: string, required: number, signal?: AbortSignal) => http.get<PointAvailability>("/team/points/availability", { headers: { Authorization: `Bearer ${session}` }, params: { required }, signal });

export type LedgerEntry = {
    id: string;
    kind: string;
    amount: number;
    note: string;
    createdAt: string;
    actorName: string;
    memberId?: string;
    memberName?: string;
    sourceEventId?: string;
    effectiveTotal?: number;
    correctedTotal?: number;
    taskId?: string;
    taskStatus?: string;
    canvasId?: string;
    canvasTitle?: string;
    canvasAvailable: boolean;
    nodeId?: string;
    modelKey?: string;
    chargeStatus?: string;
    chargePoints: number;
};
export type LedgerPage = { items: LedgerEntry[]; total: number; snapshot: number };
export type LedgerFilter = { from?: string; until?: string; memberId?: string; kind?: string; eventId?: string; page: number; size: number; snapshot?: number };
export type GrantAdjustment = { sourceEventId: string; expectedTotal: number; correctedTotal: number; reason: string };
export function readLedger(accountId: string, teamId: string, params: LedgerFilter, signal?: AbortSignal) {
    return http.get<LedgerPage>(`${teamPointAdminPath(teamId)}/ledger`, { headers: { "X-DXTV-Account": accountId }, params, signal });
}
export function correctGrant(accountId: string, teamId: string, operationId: string, adjustment: GrantAdjustment) {
    const { sourceEventId, ...values } = adjustment;
    return http.post<{ id: string }>(`${teamPointAdminPath(teamId)}/ledger/${encodeURIComponent(sourceEventId)}/corrections`, { operationId, ...values }, { headers: { "X-DXTV-Account": accountId } });
}
