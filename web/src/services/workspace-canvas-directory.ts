import { canvasCacheSummaries } from "@/lib/canvas/canvas-cache-partitions";
import { canvasSummary, summarizeCanvasGroups, type CachedCanvasSummary } from "@/lib/canvas/canvas-directory-summary";
import { canvasWorkspaceProjectId, listCanvasWorkspaceProjectCanvases } from "@/lib/canvas/canvas-workspace-project";
import { getActiveUserScope } from "@/lib/user-scope";
import { localForageStorageForScope } from "@/lib/localforage-storage";
import { listWorkspaceCanvasProjectsPage, type CanvasLibrarySummary } from "@/services/api/workspace-data";
import { getTransportFailureKind } from "@/services/api/request";
import { getTeamCanvasSession } from "@/services/team-canvas-session";
import { useCanvasStore, type CanvasProject } from "@/stores/canvas/use-canvas-store";

export type DirectoryFilters = { folderId?: string; projectId?: string; query?: string; sort?: string; recent?: boolean };
export type DirectoryPage = Awaited<ReturnType<typeof listWorkspaceCanvasProjectsPage>>;
const PAGE_SIZE = 50;
const FRESH_MS = 30_000;
let initial: { scope: string; recent: boolean; promise: Promise<DirectoryPage>; until: number } | undefined;
let generation = 0;
const listeners = new Set<() => void>();
const knownCounts = new Map<string, number>();
const MAX_GROUP_HINTS = 2048;

// 这里只缓存目录给出的数量，完整成员清单按工作区持久化。淘汰提示不能放宽离线导出检查。
function rememberCount(key: string, count: number) {
    knownCounts.delete(key);
    if (knownCounts.size >= MAX_GROUP_HINTS) knownCounts.delete(knownCounts.keys().next().value!);
    knownCounts.set(key, count);
}

function membershipKey(scope: string, id: string) {
    return `canvas-group:${encodeURIComponent(scope)}:${encodeURIComponent(id)}`;
}

export function invalidateCanvasDirectory() {
    initial = undefined;
    generation++;
    for (const notify of listeners) notify();
}

export const canvasDirectoryVersion = () => generation;
export function subscribeCanvasDirectory(notify: () => void) {
    listeners.add(notify);
    return () => { listeners.delete(notify); };
}

function requirePage(page: DirectoryPage, requested: number): DirectoryPage {
    if (!Array.isArray(page?.projects) || (page.hasMore && !page.projects.length)
        || !Number.isSafeInteger(page.total) || page.total < page.projects.length
        || typeof page.hasMore !== "boolean" || page.page !== requested
        || page.projects.some((project) => !project?.id)) throw new Error("画布目录不完整，请重试");
    return {
        ...page,
        projects: page.projects.map((p) => ({
            id: p.id, title: p.title, workspaceProjectId: p.workspaceProjectId, canvasTitle: p.canvasTitle,
            createdAt: p.createdAt, updatedAt: p.updatedAt, projectId: p.projectId, folderId: p.folderId,
            revision: p.revision, nodeCount: p.nodeCount ?? 0, canvasCount: p.canvasCount, previewNodes: p.previewNodes?.slice(0, 4) || [],
        })),
    };
}

export function readCanvasDirectoryPage(page: number, filters: DirectoryFilters = {}, signal?: AbortSignal) {
    const { folderId = "root", sort = "updated", query, projectId, recent = false } = filters;
    const scope = getActiveUserScope();
    const first = page === 1 && folderId === "root" && sort === "updated" && !query && !projectId;
    if (first && initial?.scope === scope && initial.recent === recent && initial.until > Date.now()) return initial.promise;
    // Only the initial page is shared with bootstrap. Cancelling a search may
    // abort that search, but must not abort another consumer's initial page.
    const promise = listWorkspaceCanvasProjectsPage({
        page, pageSize: recent ? 4 : PAGE_SIZE, groupBy: "workspace", folderId: recent ? undefined : folderId,
        projectId, sort, query, signal: first ? undefined : signal,
    }).then((result) => {
        if (getActiveUserScope() !== scope) throw new DOMException("Aborted", "AbortError");
        const checked = requirePage(result, page);
        for (const root of checked.projects) {
            if (root.canvasCount) rememberCount(membershipKey(scope, canvasWorkspaceProjectId(root)), root.canvasCount);
        }
        return checked;
    });
    if (first) {
        initial = { scope, recent, promise, until: Infinity };
        void promise.then(() => {
            if (initial?.promise === promise) initial.until = Date.now() + FRESH_MS;
        }, () => { if (initial?.promise === promise) initial = undefined; });
    }
    return promise;
}

export function localCanvasIndex(projects: CanvasProject[], scope = getActiveUserScope()) {
    const byId = new Map(canvasCacheSummaries(scope));
    for (const project of projects) {
        const cached = byId.get(project.id);
        byId.set(project.id, { ...canvasSummary(project), draft: cached?.draft || !project.revision || cached?.updatedAt !== project.updatedAt });
    }
    return byId;
}

export function mergeCanvasDirectory(
    remote: CanvasLibrarySummary[], local: ReadonlyMap<string, CachedCanvasSummary>,
    filters: DirectoryFilters, offline: boolean,
) {
    const byGroup = new Map(remote.map((p) => [canvasWorkspaceProjectId(p), p]));
    const drafts = summarizeCanvasGroups(local.values(), filters.query?.trim().toLowerCase() || "");
    const added: CanvasLibrarySummary[] = [];
    for (const draft of drafts) {
        if (!offline && !draft.draft) continue;
        const id = canvasWorkspaceProjectId(draft);
        const server = byGroup.get(id);
        if (server && (server.revision || 0) > (draft.revision || 0)) continue;
        if ((!filters.recent && (filters.folderId === "root" ? Boolean(draft.folderId) : filters.folderId !== draft.folderId))
            || (filters.projectId === "independent" ? Boolean(draft.projectId) : filters.projectId && draft.projectId !== filters.projectId)) {
            if (server?.id === draft.id) byGroup.delete(id);
            continue;
        }
        if (!server) added.push(draft);
        else if (server.id === draft.id) byGroup.set(id, {
            ...draft, canvasCount: Math.max(draft.canvasCount || 1, server.canvasCount || 1),
            nodeCount: (draft.canvasCount || 1) < (server.canvasCount || 1) ? server.nodeCount : draft.nodeCount,
        });
    }
    const projects = [...added, ...byGroup.values()];
    if (offline || added.length) projects.sort((a, b) => filters.sort === "name" ? a.title.localeCompare(b.title, "zh-CN")
        : filters.sort === "nodes" ? b.nodeCount - a.nodeCount : b.updatedAt.localeCompare(a.updatedAt));
    return projects;
}

// Bulk actions explicitly enumerate every *summary* in the requested group.
// Never treat a short page, a failed request or the currently mounted cards
// as the complete membership of a project to be exported or deleted.
async function readMembers(filter: { workspaceProjectId?: string; folderId?: string }, signal?: AbortSignal) {
    const scope = getActiveUserScope();
    const members = new Map<string, CanvasLibrarySummary>();
    const matches = (item: CanvasLibrarySummary) => filter.workspaceProjectId
        ? canvasWorkspaceProjectId(item) === filter.workspaceProjectId : item.folderId === filter.folderId;
    if (!getTeamCanvasSession()) {
        let total: number | undefined;
        for (let page = 1; ; page++) {
            signal?.throwIfAborted();
            const result = requirePage(await listWorkspaceCanvasProjectsPage({ ...filter, page, pageSize: PAGE_SIZE, sort: "updated", signal }), page);
            if (getActiveUserScope() !== scope) throw new DOMException("Aborted", "AbortError");
            total ??= result.total;
            if (result.total !== total) throw new Error("画布目录已变化，请重试");
            for (const summary of result.projects) {
                if (!matches(summary) || members.has(summary.id)) throw new Error("画布目录已变化，请重试");
                members.set(summary.id, summary);
            }
            if (result.hasMore ? members.size >= total : members.size !== total) throw new Error("画布目录不完整，请重试");
            if (!result.hasMore) break;
        }
    }
    for (const item of localCanvasIndex(useCanvasStore.getState().projects, scope).values()) {
        if (!matches(item)) continue;
        const server = members.get(item.id);
        if (item.draft && (!server || (item.revision || 0) >= (server.revision || 0)) || getTeamCanvasSession()) members.set(item.id, item);
    }
    return [...members.values()].filter(matches);
}

export async function readCanvasFolder(folderId: string, signal?: AbortSignal) {
    const scope = getActiveUserScope();
    const groups = new Map<string, CanvasLibrarySummary>();
    for (let page = 1; ; page++) {
        const result = await readCanvasDirectoryPage(page, { folderId }, signal);
        if (scope !== getActiveUserScope()) throw new DOMException("Aborted", "AbortError");
        for (const item of result.projects) {
            if (groups.has(item.id)) throw new Error("文件夹内容已变化，请重试");
            groups.set(item.id, item);
        }
        if (!result.hasMore) {
            if (groups.size < result.total) throw new Error("文件夹目录未完整返回");
            break;
        }
    }
    const roots = mergeCanvasDirectory([...groups.values()], localCanvasIndex(useCanvasStore.getState().projects, scope), { folderId }, false);
    const members = [];
    for (const root of roots) members.push(...await readCanvasGroup(root, signal));
    return members;
}

export async function readCanvasGroupPage(workspaceProjectId: string, page: number, signal: AbortSignal) {
    const scope = getActiveUserScope();
    const result = await listWorkspaceCanvasProjectsPage({ workspaceProjectId, page, pageSize: PAGE_SIZE, signal });
    if (getActiveUserScope() !== scope) throw new DOMException("Aborted", "AbortError");
    return requirePage(result, page);
}

async function rememberMembers(scope: string, group: string, members: readonly CanvasLibrarySummary[]) {
    const key = membershipKey(scope, group);
    rememberCount(key, members.length);
    try { await localForageStorageForScope(scope).setItem(key, JSON.stringify(members.map((item) => item.id))); }
    catch { console.warn("离线项目清单未能更新"); }
}

export async function rememberCompleteCanvasGroup(scope: string, group: string, pages: readonly DirectoryPage[]) {
    if (!pages.length || pages.at(-1)?.hasMore || !group || getTeamCanvasSession() || getActiveUserScope() !== scope) return;
    const total = pages[0].total;
    if (pages.some((p, i) => p.page !== i + 1 || p.total !== total)) return;
    const items = pages.flatMap((p) => p.projects);
    if (items.length !== total || new Set(items.map((p) => p.id)).size !== total
        || items.some((p) => canvasWorkspaceProjectId(p) !== group)) return;
    await rememberMembers(scope, group, items);
}

export async function projectExportIds(id: string, singleCanvasOnly = false) {
    if (singleCanvasOnly || getTeamCanvasSession()) return [id];
    const current = useCanvasStore.getState().openProject(id) || canvasCacheSummaries(getActiveUserScope()).get(id);
    if (!current) throw new Error("未找到当前画布，请重新打开后导出");
    return canvasGroupIds([current], undefined, true);
}

export async function readCanvasGroup(current: CanvasLibrarySummary | CanvasProject, signal?: AbortSignal, allowOffline = false) {
    const workspaceProjectId = canvasWorkspaceProjectId(current);
    const scope = getActiveUserScope();
    const key = membershipKey(scope, workspaceProjectId);
    const root = "nodes" in current ? canvasSummary(current) : current;
    let group: CanvasLibrarySummary[];
    try {
        group = await readMembers({ workspaceProjectId }, signal);
    } catch (error) {
        if (!allowOffline || !getTransportFailureKind(error) || signal?.aborted || getActiveUserScope() !== scope || getTeamCanvasSession()) throw error;
        const local = localCanvasIndex(useCanvasStore.getState().projects, scope);
        const saved = await localForageStorageForScope(scope).getItem(key);
        const known = saved ? JSON.parse(saved) as string[] : [];
        group = [...local.values()].filter((c) => canvasWorkspaceProjectId(c) === workspaceProjectId);
        const cached = new Set(group.map((c) => c.id));
        const count = Math.max(knownCounts.get(key) ?? 0, root.canvasCount ?? 0);
        const missing = known.filter((id) => !cached.has(id)).length;
        if (!cached.has(current.id) || cached.size < count || missing) {
            const gap = Math.max(1, count - cached.size, missing);
            throw new Error(`项目中至少有 ${gap} 张画布未缓存，请联网后重试或只导出当前画布`);
        }
        // 本地草稿仍可来自已同步的多画布项目。仅凭草稿标记、数量或当前挂载项无法确认成员。
        const locallyCreated = cached.has(workspaceProjectId) && group.every((item) => !item.revision);
        const verified = new Set(known);
        if (!locallyCreated && (!known.length || group.some((c) => c.revision && !verified.has(c.id)))) {
            throw new Error("离线时无法核对整个项目，请联网后重试或只导出当前画布");
        }
        return listCanvasWorkspaceProjectCanvases(group, current.id);
    }
    if (!group.some((p) => p.id === current.id)) group.push(root);
    if (root.canvasCount && group.length < root.canvasCount) throw new Error("项目画布清单不完整，请刷新后重试");
    if (!getTeamCanvasSession()) await rememberMembers(scope, workspaceProjectId, group);
    return listCanvasWorkspaceProjectCanvases(group, current.id);
}

export async function canvasGroupIds(roots: readonly (CanvasLibrarySummary | CanvasProject)[], signal?: AbortSignal, allowOffline = false) {
    const ids = new Set<string>();
    for (const root of roots) {
        for (const member of await readCanvasGroup(root, signal, allowOffline)) ids.add(member.id);
    }
    return [...ids];
}
