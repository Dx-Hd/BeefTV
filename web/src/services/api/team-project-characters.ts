import type { ProjectCharacterDetail, VoiceProfile } from "@/services/api/projects";
import { http } from "@/services/api/request";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";

export type ProjectCharacterInput = { name: string; definition: Record<string, unknown> };
export type ProjectCharacterVoiceInput = { voiceProfileId: string } | { sampleResourceId: string; voiceName?: string };
export type ProjectCharacterRepresentationInput = { role: string; resourceId: string };

export function teamProjectCharacters(session: TeamCanvasSession, projectId: string) {
    const project = `/team/projects/${encodeURIComponent(projectId)}`;
    const characters = `${project}/characters`;
    const path = (assetId: string) => `${characters}/${encodeURIComponent(assetId)}`;
    const canvasId = session.canvasId;
    const config = { headers: { Authorization: `Bearer ${session.auth.session}` } };
    const current = async <T>(request: () => Promise<T>) => {
        requireCurrentTeamCanvasSession(session);
        const result = await request();
        requireCurrentTeamCanvasSession(session);
        return result;
    };
    return {
        list: (signal?: AbortSignal) => current(() => http.get<{ items: ProjectCharacterDetail[] }>(characters, { ...config, params: { canvasId }, signal })),
        get: (assetId: string, versionId?: string, signal?: AbortSignal) => current(() => http.get<ProjectCharacterDetail>(path(assetId), { ...config, params: { canvasId, versionId }, signal })),
        voices: (signal?: AbortSignal) => current(() => http.get<{ items: VoiceProfile[] }>(`${project}/voice-profiles`, { ...config, params: { canvasId }, signal })),
        create: (input: ProjectCharacterInput) => current(() => http.post<ProjectCharacterDetail>(characters, { canvasId, ...input }, config)),
        update: (assetId: string, versionId: string, input: ProjectCharacterInput) => current(() => http.patch<ProjectCharacterDetail>(path(assetId), { canvasId, versionId, ...input }, config)),
        replaceImages: (assetId: string, versionId: string, representations: ProjectCharacterRepresentationInput[]) => current(() => http.put<ProjectCharacterDetail>(`${path(assetId)}/representations`, { canvasId, versionId, representations }, config)),
        bindVoice: (assetId: string, versionId: string, input: ProjectCharacterVoiceInput) => current(() => http.put<ProjectCharacterDetail>(`${path(assetId)}/voice`, { canvasId, versionId, ...input }, config)),
        unbindVoice: (assetId: string, versionId: string) => current(() => http.delete<ProjectCharacterDetail>(`${path(assetId)}/voice`, { ...config, params: { canvasId, versionId } })),
    };
}
