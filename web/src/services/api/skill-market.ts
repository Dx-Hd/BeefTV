import { ApiError, http, type HttpRequestConfig } from "@/services/api/request";
import { ensureAgentUiSession, resetAgentUiSession } from "./agent-assistant";
import { invalidateAddedSkillsCache, type Skill, type SkillPackageFile } from "./skills";

export type SkillMetadata = { skillId?: string; name: string; description: string; versionLabel: string; license: string; sourceUrl: string; requirements: string[]; requirementNotes?: string; minClientVersion?: string; showcase: Array<{ url: string; type: string; caption: string }> };
export type SkillReviewSummary = { reviewedAt: string; revision: number; contentHash: string; archiveSha256: string; previewDigest: string; trials: Array<{ scenario: string; target: string; runtimeVersion: string; model: string; conclusion: string; testedAt: string }> };
export type MarketRelease = SkillMetadata & { skillId: string; releaseId: string; author: string; archiveBytes: number; contentHash: string; archiveSha256: string; files: SkillPackageFile[]; publishedAt: string; review?: SkillReviewSummary; compatibility?: { status: string; reasons: string[] } };
export type MarketItem = SkillMetadata & { skillId: string; releaseId: string; author: string; compatibility: { status: string; reasons: string[] }; verification: string };
export type PublicMarketSkill = { id: string; source: string; skillId: string; name: string; installs: number; isOfficial?: boolean; description?: string; sourceUrl: string };
export type PublicMarketSearchResult = { items: PublicMarketSkill[]; total: number; fallback?: boolean; notice?: string };
export type PublishPreview = { revision: number; previewDigest: string; author: string; metadata: SkillMetadata; files: SkillPackageFile[]; warnings: string[] };
export type PublicationTarget = { publicationTarget: "new" | "existing"; marketSkillId?: string };
export type PublishPlan = { planId: string; skillId: string; versionId: string; canvasId?: string; publicationTarget?: PublicationTarget["publicationTarget"]; marketSkillId?: string; archiveSha256: string; instruction: string; metadata: SkillMetadata; files: SkillPackageFile[]; status: string; submissionId?: string; revision?: number; preview?: PublishPreview; reviewReason?: string; createdAt: string };
export type MarketAuthorization = { connected?: boolean; pending?: boolean; userCode?: string; verificationUrl?: string; websiteUrl?: string; interval?: number; expiresIn?: number };
export type MarketSubmission = { submissionId: string; metadata: SkillMetadata; status: string; reviewReason?: string; files?: SkillPackageFile[]; createdAt?: string; updatedAt?: string };
export type InstalledVersion = { id: string; versionLabel: string; contentHash: string; createdAt: string };
const root = "/skills/market";
const id = encodeURIComponent;
const changed = <T>(promise: Promise<T>) => promise.finally(invalidateAddedSkillsCache);

const remote = { timeout: 55_000 };
const transfer = { timeout: 180_000 };

async function authorized<T>(send: (config: HttpRequestConfig) => Promise<T>): Promise<T> {
    const token = await ensureAgentUiSession();
    try {
        return await send({ ...transfer, headers: { "X-Beeftv-Ui-Session": token } });
    } catch (error) {
        // 确认操作不能在传输结果不确定时自动重放。过期票据在下一次用户操作时换新。
        if (error instanceof ApiError && error.reason === "assistant_ui_session_expired") resetAgentUiSession();
        throw error;
    }
}

const publish = (path: string, body?: unknown) => authorized(config => http.post<PublishPlan>(path, body, config));

export const searchSkillMarket = (q: string, page = 1) => http.get<{ items: MarketItem[]; total: number }>(`${root}/search`, { ...remote, params: { q, page, pageSize: 20 } });
export const searchPublicSkillMarket = (q = "") => http.get<PublicMarketSearchResult>(`${root}/public`, { ...remote, params: { q } });
export const getPublicSkillsAbout = (ids: string[]) => http.post<{ about: Record<string, string> }>(`${root}/public/about`, { ids }, transfer);
export const getMarketRelease = (skillId: string, releaseId: string) => http.get<MarketRelease>(`${root}/releases/${id(skillId)}/${id(releaseId)}`, remote);
export const getMarketFile = (skillId: string, releaseId: string, path: string, offset = 0) => http.get<{ content: string; encoding: string; eof: boolean; nextOffset: number }>(`${root}/releases/${id(skillId)}/${id(releaseId)}/file`, { ...transfer, params: { path, offset } });
export const installMarketRelease = (skillId: string, releaseId: string) => changed(http.post<{ skill: Skill }>(`${root}/install`, { skillId, releaseId }, transfer));
export const getInstalledVersions = (skillId: string) => http.get<{ versions: InstalledVersion[] }>(`${root}/versions/${id(skillId)}`);
export const rollbackSkill = (skillId: string, versionId: string) => changed(http.post<{ skill: Skill }>(`${root}/rollback`, { skillId, versionId }, remote));
export const forkSkill = (skillId: string) => changed(http.post<{ skill: Skill }>(`${root}/fork`, { skillId }, remote));
export const getMarketAuthorization = () => http.get<MarketAuthorization>(`${root}/authorization`, remote);
export const startMarketAuthorization = () => authorized(config => http.post<MarketAuthorization>(`${root}/authorization/start`, {}, config));
export const disconnectMarketAuthorization = () => authorized(config => http.delete<MarketAuthorization>(`${root}/authorization`, config));
export const listPublishPlans = () => http.get<{ items: PublishPlan[] }>(`${root}/publish-plans`);
export const listMarketSubmissions = () => http.get<{ items: MarketSubmission[] }>(`${root}/submissions`, remote);
export const preparePublication = (skillId: string, metadata: SkillMetadata, target: PublicationTarget, sourcePlanId?: string) => publish(`${root}/publish-plans`, { skillId, metadata, ...target, sourcePlanId });
export const refreshPublication = (planId: string) => publish(`${root}/publish-plans/${id(planId)}/refresh`);
// These two calls are used only by user confirmation controls, never by the model tool surface.
export const uploadPublication = (plan: PublishPlan) => publish(`${root}/publish-plans/${id(plan.planId)}/upload`, { confirmed: true, archiveSha256: plan.archiveSha256 });
export const submitPublication = (plan: PublishPlan) => {
    if (!plan.preview || plan.status !== "awaiting_submit_confirmation") return Promise.reject(new Error("请先刷新并检查公开预览"));
    return publish(`${root}/publish-plans/${id(plan.planId)}/submit`, { confirmed: true, revision: plan.preview.revision, previewDigest: plan.preview.previewDigest });
};
