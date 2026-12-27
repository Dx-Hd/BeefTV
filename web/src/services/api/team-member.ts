import type { CanvasDocumentDelta } from "@/services/canvas-document-delta";
import type { CanvasDocumentCommitResult, WorkspaceOperationResult } from "@/services/api/operations";
import { probeMediaMetadata } from "@/lib/media-metadata";
import type { GenerationFailureDiagnostics } from "@/lib/generation-error";
import type { TaskOutcome } from "@/lib/task-outcome";
import { http } from "@/services/api/request";
import type { Team, TeamGroup, TeamGroupLink, TeamInvitation, TeamMember, TeamPoints, TeamPointUsage, TeamRole } from "@/services/api/team";
import type { CanvasConnection, CanvasNodeData } from "@/types/canvas";

export type SystemConfigPermissionKey = "channels" | "storage" | "points" | "agents";
export type TeamSession = { member: TeamMember; session: string };
export type TeamUser = { id: string; login: string; displayName: string; active: boolean; isSuperAdmin?: boolean; permissions?: SystemConfigPermissionKey[]; createdAt: string };
export type TeamAccountTeam = { teamId: string; teamName: string; memberId: string; role: TeamRole; active: boolean };
export type TeamAccountSession = { user: TeamUser; session: string; teams: TeamAccountTeam[] };
export type TeamCanvas = { id: string; title?: string; projectId?: string; nodeCount?: number; nodes?: CanvasNodeData[]; connections?: CanvasConnection[]; revision?: number };
export type TeamProject = { id: string; name: string; status: "active" | "archived"; revision: number; canvasCount: number };
export type TeamAsset = { id: string; kind: string; title: string; teamRevision: string; data?: { storageKey?: string; content?: string; width?: number; height?: number; mimeType?: string } };
export type TeamMedia = { id: string; kind: string; mimeType: string; size: number; width: number; height: number; durationMs: number; createdAt: string };
export type TeamPointRate = { modelKey: string; resolution: string; pointsPerSecond: number; allowPortrait: boolean; allowGenerateAudio: boolean; allowImageReferences: boolean; allowVideoReferences: boolean; allowAudioReferences: boolean; referenceRates?: { frameRoles?: string; operation?: string; referenceImages: number; referenceVideos: number; referenceAudios: number; generateAudio: boolean; pointsPerSecond: number }[] };
export type TeamImagePointRate = { modelKey: string; size: string; quality: string; pointsPerImage: number; allowReferenceImage: boolean; referenceRates?: { referenceImages: number; pointsPerImage: number }[]; advancedRates?: { referenceImages: number; hasMask: boolean; transparentBackground: boolean; pointsPerImage: number }[] };
export type TeamAudioPointRate = { modelKey: string; voice: string; format: string; pointsPerThousand: number; advancedRates?: { audioSpeed: string; audioPitch: string; audioVolume: string; referenceAudios: number; pointsPerThousand: number }[] };
export type TeamVideoFramePlan = { operation: "image_to_video" | "reference_to_video"; frameRoles: string; middleFrameTime?: number; references: Array<{ nodeId: string; kind: "image" | "video" | "audio"; storageKey: string; role: "reference" | "first_frame" | "last_frame" | "middle_frame" }> };
export type TeamGenerationQuote = { canvasId: string; nodeId: string; referenceNodeIds?: string[]; maskNodeId?: string; firstFrameNodeId?: string; videoFramePlan?: TeamVideoFramePlan; audioCharacter?: { nodeId: string; usesSample: boolean }; emotionSourceSha256?: string; promptFingerprint?: string; effectivePrompt?: string; canvasRevision: number; configRevision: number; pricing: { rateRevision: number; modelKey: string; kind: "image" | "video" | "audio"; size?: string; quality?: string; hasMask?: boolean; transparentBackground?: boolean; referenceImages?: number; referenceVideos?: number; audioVoice?: string; audioFormat?: string; audioSpeed?: string; audioPitch?: string; audioVolume?: string; referenceAudios?: number; textCharacters?: number; resolution: string; aspectRatio?: string; generateAudio?: boolean; durationMs: number; points: number; pointsPerSecond: number } };
export type TeamGenerationRequest = { operationId: string; canvasId: string; nodeId: string; canvasRevision: number; configRevision: number; rateRevision: number; emotionSourceSha256?: string; promptFingerprint?: string };
export type TeamGenerationCharge = { id: string; teamId?: string; memberId: string; canvasId: string; nodeId: string; taskId: string; kind?: string; status: "reserved" | "settled" | "refunded"; points: number; aspectRatio?: string };
export type TeamGenerationStatus = { charge: TeamGenerationCharge; taskStatus: string; progress: number; outcome?: TaskOutcome; error?: string; errorCode?: string; failureDiagnostics?: GenerationFailureDiagnostics };
export function isTeamOriginalMediaRecovery(status: TeamGenerationStatus) {
    if (status.taskStatus !== "failed" || status.outcome?.phase !== "retrievable") return false;
    return status.charge.kind === "video" && status.outcome.reason === "provider_result_pending"
        || status.charge.kind === "image" && ["image_recovery_pending", "provider_result_pending"].includes(status.outcome.reason)
        || status.charge.kind === "audio" && status.outcome.reason === "team_character_audio_recovery_pending";
}
export type TeamGenerationBatchItem = { nodeId: string; count: number };
export type TeamGenerationBatchQuote = { canvasId: string; canvasRevision: number; totalPoints: number; totalTasks: number; items: { count: number; quote: Pick<TeamGenerationQuote, "nodeId" | "canvasRevision" | "configRevision" | "firstFrameNodeId" | "videoFramePlan" | "promptFingerprint" | "effectivePrompt" | "pricing"> }[] };
export type TeamGenerationBatchRequest = { operationId: string; canvasId: string; canvasRevision: number; items: (TeamGenerationBatchItem & { configRevision: number; rateRevision: number; promptFingerprint?: string })[] };
export type TeamGenerationBatchResult = { charges: TeamGenerationCharge[]; points: number; replayed: boolean };

const config = (session: string, signal?: AbortSignal, accountId?: string) => ({ headers: { ...(session ? { Authorization: `Bearer ${session}` } : {}), ...(accountId ? { "X-DXTV-Account": accountId } : {}) }, signal });

export type TeamPointAdministration = TeamPoints & { members: TeamMember[]; usage: TeamPointUsage[] };
const pointAdminTeams = "/team/account/point-admin/teams";
export const teamPointAdminPath = (teamId: string) => `${pointAdminTeams}/${encodeURIComponent(teamId)}`;
export const listPointAdminTeams = (accountId: string, signal?: AbortSignal) =>
    http.get<Team[]>(pointAdminTeams, config("", signal, accountId));
export const readTeamPointAdministration = (accountId: string, teamId: string, signal?: AbortSignal) =>
    http.get<TeamPointAdministration>(teamPointAdminPath(teamId), config("", signal, accountId));
export const grantAccountTeamPoints = (accountId: string, teamId: string, operationId: string, amount: number, expectedBalance?: number) =>
    http.post<{ account: TeamPoints["account"] }>(`${teamPointAdminPath(teamId)}/points/grants`, { operationId, amount, expectedBalance }, config("", undefined, accountId));
export const setAccountMemberPointLimit = (accountId: string, teamId: string, memberId: string, limit: number | null, revision: number) =>
    http.put(`${teamPointAdminPath(teamId)}/members/${encodeURIComponent(memberId)}/point-limit`, { limit, revision }, config("", undefined, accountId));

export const joinTeam = (invitation: string, login: string, displayName: string, password: string) =>
    http.post<TeamSession>("/team/join", { invitation, login, displayName, password });
export const loginTeam = (teamId: string, login: string, password: string) =>
    http.post<TeamSession>("/team/login", { teamId, login, password });
export const registerTeamAccount = (login: string, displayName: string, password: string) =>
    http.post<TeamAccountSession>("/team/register", { login, displayName, password });
export const loginTeamAccount = (login: string, password: string) =>
    http.post<TeamAccountSession>("/team/account/login", { login, password });
export const teamAccountMe = (session: string, signal?: AbortSignal, accountId?: string) =>
    http.get<{ user: TeamUser; teams: TeamAccountTeam[] }>("/team/account/me", config(session, signal, accountId));
export const teamAccountSystemPermissions = (session: string, signal?: AbortSignal, accountId?: string) =>
    http.get<{ superAdminUserId: string; registrationClosed?: boolean; users: TeamUser[] }>("/team/account/system-permissions", config(session, signal, accountId));
export const updateTeamAccountRegistrationPolicy = (session: string, registrationClosed: boolean, accountId?: string) =>
    http.put<{ registrationClosed: boolean }>("/team/account/system-permissions-policy", { registrationClosed }, config(session, undefined, accountId));
export const updateTeamAccountSystemPermissions = (session: string, userId: string, permissions: SystemConfigPermissionKey[], accountId?: string) =>
    http.put<{ user: TeamUser }>(`/team/account/system-permissions/${encodeURIComponent(userId)}`, { permissions }, config(session, undefined, accountId));
export const adminManageTeamAccountUser = (session: string, userId: string, change: { active?: boolean; newPassword?: string; transferSuperAdmin?: boolean }, accountId?: string) =>
    http.patch<{ user: TeamUser }>(`/team/account/system-permissions/${encodeURIComponent(userId)}`, change, config(session, undefined, accountId));
export const adminCreateTeamAccountUser = (session: string, input: { login: string; displayName: string; password: string }, accountId?: string) =>
    http.post<{ user: TeamUser }>("/team/account/system-permissions/users", input, config(session, undefined, accountId));
export const changeTeamAccountPassword = (session: string, oldPassword: string, newPassword: string, accountId?: string) =>
    http.post<{ updated: boolean }>("/team/account/password", { oldPassword, newPassword }, config(session, undefined, accountId));
export const createAccountTeam = (session: string, name: string, accountId: string) =>
    http.post<{ team: { id: string; name: string }; member: TeamMember; session: string }>("/team/account/teams", { name }, config(session, undefined, accountId));
export const enterAccountTeam = (session: string, teamId: string, accountId: string) =>
    http.post<TeamSession>("/team/account/enter", { teamId }, config(session, undefined, accountId));
export const joinAccountTeam = (session: string, invitation: string, accountId: string) =>
    http.post<TeamSession>("/team/account/join", { invitation }, config(session, undefined, accountId));
export const logoutTeamAccount = (session: string, accountId: string) => http.post("/team/account/logout", undefined, config(session, undefined, accountId));
export const logoutTeam = (session: string) => http.post("/team/logout", undefined, config(session));
export const teamMemberMe = (session: string, signal?: AbortSignal) => http.get<TeamMember & { capabilities?: { canvasDelta?: boolean } }>("/team/me", config(session, signal));
export const teamPoints = (session: string, signal?: AbortSignal) => http.get<TeamPoints>("/team/points", config(session, signal));
export const teamPointUsage = (session: string, signal?: AbortSignal) => http.get<TeamPointUsage[]>("/team/points/usage", config(session, signal));
export const teamPointRates = (session: string, signal?: AbortSignal) => http.get<TeamPointRate[]>("/team/point-rates", config(session, signal));
export const teamImagePointRates = (session: string, signal?: AbortSignal) => http.get<TeamImagePointRate[]>("/team/image-point-rates", config(session, signal));
export const teamAudioPointRates = (session: string, signal?: AbortSignal) => http.get<TeamAudioPointRate[]>("/team/audio-point-rates", config(session, signal));
export const quoteTeamGeneration = (session: string, canvasId: string, nodeId: string) => http.post<TeamGenerationQuote>("/team/generation/quote", { canvasId, nodeId }, config(session));
export const submitTeamGeneration = (session: string, request: TeamGenerationRequest) => http.post<{ charge: TeamGenerationCharge; replayed: boolean }>("/team/generation/submit", request, config(session));
export const teamGenerationCapabilities = (session: string, signal?: AbortSignal) => http.get<{ batch: boolean; advancedAudio?: boolean; advancedImage?: boolean }>("/team/generation/capabilities", config(session, signal));
export const quoteTeamGenerationBatch = (session: string, canvasId: string, items: TeamGenerationBatchItem[]) => http.post<TeamGenerationBatchQuote>("/team/generation/batch/quote", { canvasId, items }, config(session));
export const submitTeamGenerationBatch = (session: string, request: TeamGenerationBatchRequest) => http.post<TeamGenerationBatchResult>("/team/generation/batch/submit", request, config(session));
export const teamGenerationStatus = (session: string, chargeId: string, signal?: AbortSignal) => http.get<TeamGenerationStatus>(`/team/generation/${encodeURIComponent(chargeId)}`, config(session, signal));
export const teamGenerationStatusByTask = (session: string, taskId: string, signal?: AbortSignal) => http.get<TeamGenerationStatus>(`/team/generation/task/${encodeURIComponent(taskId)}`, config(session, signal));
export const cancelTeamGeneration = (session: string, taskId: string) => http.post<TeamGenerationStatus>(`/team/generation/task/${encodeURIComponent(taskId)}/cancel`, undefined, config(session));
export const recoverTeamDelivery = (session: string, taskId: string) => http.post<TeamGenerationStatus>(`/team/generation/task/${encodeURIComponent(taskId)}/recover-delivery`, undefined, { ...config(session), timeout: 180_000 });
export const recoverTeamOriginalMedia = (session: string, taskId: string, signal?: AbortSignal) => http.post<TeamGenerationStatus>(`/team/generation/task/${encodeURIComponent(taskId)}/recover-original`, undefined, { ...config(session, signal), timeout: 180_000 });
export const teamProjects = (session: string, signal?: AbortSignal) => http.get<TeamProject[]>("/team/projects", config(session, signal));
export const createTeamProject = (session: string, name: string) => http.post<TeamProject>("/team/projects", { name }, config(session));
export const renameTeamProject = (session: string, id: string, name: string, revision: number) => http.patch(`/team/projects/${encodeURIComponent(id)}`, { name, revision }, config(session));
export const deleteTeamProject = (session: string, id: string, revision: number) => http.delete(`/team/projects/${encodeURIComponent(id)}`, { ...config(session), params: { revision } });
export const assignTeamCanvasProject = (session: string, canvasId: string, projectId: string, revision: number, signal?: AbortSignal) => http.put<TeamCanvas>(`/team/canvases/${encodeURIComponent(canvasId)}/project`, { projectId, revision }, config(session, signal));
export const teamCanvases = (session: string, signal?: AbortSignal) => http.get<TeamCanvas[]>("/team/canvases", config(session, signal));
export const teamCanvas = (session: string, id: string, signal?: AbortSignal) => http.get<TeamCanvas>(`/team/canvases/${encodeURIComponent(id)}`, config(session, signal));
export const teamCanvasRevision = (session: string, id: string, signal?: AbortSignal) => http.get<{ revision: number }>(`/team/canvases/${encodeURIComponent(id)}/revision`, config(session, signal));
export const deleteTeamCanvas = (session: string, id: string, revision: number) => http.delete(`/team/canvases/${encodeURIComponent(id)}`, { ...config(session), params: { revision } });
export const createTeamCanvas = (session: string, id: string, title: string) => http.post("/team/canvases", { document: { id, title, revision: 0, nodes: [], connections: [] } }, config(session));
export const patchTeamCanvas = (session: string, id: string, expectedRevision: number, opId: string, delta: CanvasDocumentDelta) =>
    http.patch<WorkspaceOperationResult<CanvasDocumentCommitResult>>(
        `/team/canvases/${encodeURIComponent(id)}`, { opId, expectedRevision, delta }, { ...config(session), timeout: 180_000 },
    );
export const saveTeamCanvas = (session: string, id: string, revision: number, document: { title: string; nodes: CanvasNodeData[]; connections: CanvasConnection[] }) => http.put<{ document: TeamCanvas }>(`/team/canvases/${encodeURIComponent(id)}`, { revision, document }, { ...config(session), timeout: 180_000 });
export const teamAssets = (session: string, signal?: AbortSignal) => http.get<TeamAsset[]>("/team/assets", config(session, signal));
export const teamAsset = (session: string, id: string, signal?: AbortSignal) => http.get<TeamAsset>(`/team/assets/${encodeURIComponent(id)}`, config(session, signal));
export const teamMedia = (session: string, signal?: AbortSignal) => http.get<TeamMedia[]>("/team/resources", config(session, signal));
export const createTeamAsset = (session: string, document: unknown, signal?: AbortSignal) => http.post("/team/assets", { document }, config(session, signal));
export const editTeamAsset = (session: string, asset: TeamAsset, title: string, content?: string) => http.patch<TeamAsset>(`/team/assets/${encodeURIComponent(asset.id)}`, { revision: asset.teamRevision, title, ...(content === undefined ? {} : { content }) }, config(session));
export const memberRoster = (session: string, signal?: AbortSignal) => http.get<TeamMember[]>("/team/members", config(session, signal));
export const memberGroups = (session: string, signal?: AbortSignal) => http.get<{ groups: TeamGroup[]; members: TeamGroupLink[] }>("/team/groups", config(session, signal));
export const memberInvitations = (session: string, signal?: AbortSignal) => http.get<TeamInvitation[]>("/team/invitations", config(session, signal));
export const memberInvite = (session: string, role: TeamRole) => http.post<{ invitation: TeamInvitation; code: string }>("/team/invitations", { role, hours: 24 }, config(session));
export const memberRevokeInvitation = (session: string, id: string) => http.delete(`/team/invitations/${encodeURIComponent(id)}`, config(session));
export const memberCreateGroup = (session: string, name: string) => http.post<TeamGroup>("/team/groups", { name }, config(session));
export const memberRenameGroup = (session: string, groupId: string, name: string) => http.patch(`/team/groups/${encodeURIComponent(groupId)}`, { name }, config(session));
export const memberDeleteGroup = (session: string, groupId: string) => http.delete(`/team/groups/${encodeURIComponent(groupId)}`, config(session));
export const memberSetGroup = (session: string, groupId: string, memberId: string, present: boolean) => http.put(`/team/groups/${encodeURIComponent(groupId)}/members/${encodeURIComponent(memberId)}`, { present }, config(session));
export const memberUpdate = (session: string, id: string, change: { role?: TeamRole; active?: boolean }) => http.patch(`/team/members/${encodeURIComponent(id)}`, change, config(session));

export async function uploadTeamMedia(session: string, file: File, operationId: string, signal?: AbortSignal) {
    const kind = file.type.startsWith("image/") ? "image" : file.type.startsWith("video/") ? "video" : file.type.startsWith("audio/") ? "audio" : "file";
    const metadata = await probeMediaMetadata(file);
    const data = new FormData();
    data.append("file", file);
    data.append("kind", kind);
    if (metadata?.width) data.append("width", String(metadata.width));
    if (metadata?.height) data.append("height", String(metadata.height));
    if (metadata?.durationMs) data.append("durationMs", String(metadata.durationMs));
    const options = config(session, signal);
    return http.post<TeamMedia>("/team/resources", data, { ...options, headers: { ...options.headers, "X-Idempotency-Key": operationId }, timeout: 180_000 });
}

export async function readTeamMedia(session: string, id: string, signal?: AbortSignal) {
    const response = await http.raw<Blob>({ method: "get", url: `/team/resources/${encodeURIComponent(id)}/file`, responseType: "blob", ...config(session, signal), timeout: 180_000 });
    return response.data;
}
