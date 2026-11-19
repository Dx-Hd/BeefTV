import { http } from "@/services/api/request";
import type { Skill } from "@/services/api/skills";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";

export type TeamSkillItem = {
    skillId: string;
    name: string;
    description: string;
    versionId: string;
    version: string;
    contentHash: string;
    revision?: number;
    active: boolean;
};

export type TeamSkillMutation = {
    memberId: string;
    skillId: string;
    versionId: string;
    contentHash: string;
    expectedRevision: number;
};

const options = (token: string, signal?: AbortSignal) => ({ headers: { Authorization: `Bearer ${token}` }, signal });

export const teamSkillApi = {
    catalog: (token: string, signal?: AbortSignal) => http.get<{ skills: TeamSkillItem[] }>("/team/skills/catalog", options(token, signal)),
    candidates: (token: string, signal?: AbortSignal) => http.get<{ skills: TeamSkillItem[] }>("/team/skills/candidates", options(token, signal)),
    memberGrants: (token: string, memberId: string, signal?: AbortSignal) => http.get<{ skills: TeamSkillItem[] }>(`/team/skills/members/${encodeURIComponent(memberId)}`, options(token, signal)),
    grant: (token: string, input: TeamSkillMutation, signal?: AbortSignal) => http.post<{ skill: TeamSkillItem }>("/team/skills/grants", input, options(token, signal)),
    revoke: (token: string, memberId: string, skillId: string, expectedRevision: number, signal?: AbortSignal) => http.post<{ revoked: boolean }>("/team/skills/grants/revoke", { memberId, skillId, expectedRevision }, options(token, signal)),
};

export async function teamCanvasSkillCatalog(session: TeamCanvasSession, signal?: AbortSignal): Promise<Skill[]> {
    requireCurrentTeamCanvasSession(session);
    signal?.throwIfAborted();
    const { skills } = await teamSkillApi.catalog(session.auth.session, signal);
    signal?.throwIfAborted();
    requireCurrentTeamCanvasSession(session);
    return skills.map((item) => ({
        skillId: item.skillId,
        skillName: item.name,
        description: item.description,
        versionId: item.versionId,
        version: item.version,
        contentHash: item.contentHash,
        fileCount: 0,
        totalBytes: 0,
        sourceType: "team",
        sourceUrl: "",
        sourceRef: "",
        sourceSubdir: "",
        sourceCommit: "",
        syncStatus: "synced",
        autoUpdate: false,
        status: 1,
        markdownUrl: "",
        createdAt: "",
        updatedAt: "",
        source: 0,
        tag: "",
        sortWeight: 0,
        isPrivate: true,
        likeCount: 0,
        isLike: false,
        ownerUid: "",
        effectiveUser: { name: "", avatarUrl: "", uid: "" },
        originalSkillId: null,
        showcaseMedia: [],
        addedCount: 0,
        isTest: false,
        extraInfo: "",
        isAdded: item.active,
        isOwner: false,
    }));
}
