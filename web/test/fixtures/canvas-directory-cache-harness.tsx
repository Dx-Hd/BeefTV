import { AxiosError } from "axios";
import { App } from "antd";
import { createRoot } from "react-dom/client";
import { MemoryRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { localForageStorageForScope } from "@/lib/localforage-storage";
import { getActiveUserScope, setActiveUserScope } from "@/lib/user-scope";
import { http, ApiError } from "@/services/api/request";
import { useCanvasStore, CANVAS_STORE_KEY, flushCanvasStorePersistence } from "@/stores/canvas/use-canvas-store";
import { canvasCacheSummaries, readCanvasCache } from "@/lib/canvas/canvas-cache-partitions";
import { deleteLocalCanvasProjects, hydrateLocalCanvasProjectsFromBackend, openLocalCanvasProjectFromBackend } from "@/services/local-workspace-repository";
import { projectExportIds, rememberCompleteCanvasGroup, readCanvasDirectoryPage, readCanvasGroup, canvasGroupIds } from "@/services/workspace-canvas-directory";
import { useUserStore } from "@/stores/use-user-store";
import CanvasPage from "@/pages/canvas";

const { getState } = useCanvasStore;
const state = { calls: [] as string[], online: false, total: 1000, error: "", linked: false, copies: [] as Array<{id: string; title: string; workspaceProjectId?: string; projectId?: string; source: string}> };
const fixtureProject = (id: string) => ({
    id, title: "画布" + id, revision: 1, createdAt: "2026-01-01", updatedAt: "2026-01-02",
    nodes: [{ id: "n", title: "镜头", type: "video", width: 200, height: 120, position: { x: 0, y: 0 },
        metadata: { content: "blob:local", storageKey: "resource:original", taskId: "task-9", generationEffectKeys: ["proof"] } }],
    connections: [], chatSessions: [{ id: "session", messages: [{ id: "m", content: "原始对话" }] }], activeChatId: "session",
    viewport: { x: 1, y: 2, k: 1 }, backgroundMode: "grid", directorScenes: [], showImageInfo: true,
});

http.get = (async (path: string, opts?: any) => {
    if (!state.online) throw new AxiosError("offline", "ERR_NETWORK");
    if (state.error === "denied") throw new ApiError("用户无权访问", { status: 403 });
    if (path === "/canvas-folders") return { folders: [] };
    if (path === "/canvas-projects") {
        const { page, pageSize, q, workspaceProjectId, folderId, groupBy, sort } = opts.params;
        state.calls.push(JSON.stringify({ page, pageSize, q, workspaceProjectId, folderId, groupBy, sort }));
        if (state.linked) {
            const projects = ["root", "second"].slice(0, workspaceProjectId ? 2 : 1).map((id) => ({
                id, title: "外部关联项目", projectId:"domain", workspaceProjectId:"domain",
                revision: 3, updatedAt:"2026-03-03",createdAt:"2026-01-01",canvasCount: workspaceProjectId ? 1 : 2,nodeCount:1,previewNodes:[],
            }));
            return {projects, page, pageSize, hasMore: false, total: projects.length};
        }
        const id = workspaceProjectId || "root";
        let projects = Array.from({ length: workspaceProjectId ? 101 : state.total }, (_, i) => ({
            id: i ? id + "-" + i : id, title: "模拟项目 #" + i, updatedAt: "2026-03-03", createdAt: "2026-01-01",
            canvasCount: workspaceProjectId || i ? 1 : 101, workspaceProjectId: workspaceProjectId || undefined,
            revision: 3, nodeCount: 3, previewNodes: [],
        }));
        if (q) projects = projects.filter((item) => item.title.includes(q));
        if (state.error === "incomplete") return { projects: projects.slice(0, 1), page, pageSize, hasMore: false };
        if (state.error === "repeat") return { projects: [projects[0]], page, pageSize, total: 2, hasMore: page === 1 };
        const start = (page - 1) * pageSize;
        return { projects: projects.slice(start, start + pageSize), page, pageSize, hasMore: start + pageSize < projects.length, total: projects.length };
    }
    if (path.startsWith("/canvas-projects/")) {
        state.calls.push(path);
        const id = path.split("/").at(-1)!;
        if (state.error === "second" && id === "second") throw new ApiError("副图暂时无法读取", { status: 503 });
        const source = fixtureProject(id);
        if (state.linked) source.nodes[0].title = id;
        return { project: { ...source, revision: 3, ...(state.linked ? {projectId:"domain",workspaceProjectId:"domain"} : {}) } };
    }
    throw new Error("unexpected request " + path);
}) as typeof http.get;

http.put = (async (path: string, payload: {project: ReturnType<typeof fixtureProject> & { workspaceProjectId?: string; projectId?: string }}) => {
    const document = payload.project;
    if (!state.linked || !document.id || path !== "/canvas-projects/" + document.id || document.revision) throw new Error("复制作业不能改动既有版本");
    state.copies.push({id: document.id, title:document.title, workspaceProjectId:document.workspaceProjectId, projectId:document.projectId, source:document.nodes[0].title});
    return {project:{...document,revision:1}};
}) as typeof http.put;

http.delete = (async (path: string, opts?: any) => {
    state.calls.push(JSON.stringify({ path, ...opts?.params }));
    if (opts?.params?.expectedRevision !== 2) throw new ApiError("画布已有新版本", { status: 409, reason: "stale_revision" });
    return { deleted: true };
}) as typeof http.delete;

async function run() {
    const scope = new URL(location.href).searchParams.get("scope") || "account-a";
    setActiveUserScope(scope, { persist: false });
    const storage = localForageStorageForScope(scope);
    await useCanvasStore.persist.rehydrate();
    await flushCanvasStorePersistence();
    const flush = async () => { await flushCanvasStorePersistence(); };
    const read = async (id: string) => readCanvasCache(scope, [id]);
    const open = async (id: string) => openLocalCanvasProjectFromBackend(id);
    return {
        state, open, read, scope, flush,
        list: () => [...canvasCacheSummaries(scope).keys()],
        current: () => getState().projects.map((p) => p.id),
        raw: async () => storage.getItem(CANVAS_STORE_KEY),
        other: async () => storage.getItem("untouched"),
        exportIds: projectExportIds,
        async manifest(partial = false) {
            const projects = [fixtureProject("c0"), fixtureProject("c1")].map((item) => ({
                ...item, workspaceProjectId: "c0", nodeCount: 1, previewNodes: [],
            }));
            await rememberCompleteCanvasGroup(scope, "c0", projects.slice(0, partial ? 1 : 2).map((item, index) => ({
                projects: [item], total: 2, page: index + 1, pageSize: 1, hasMore: index === 0,
            })));
        },
        async seed(group?: "server" | "local" | "incomplete") {
            const legacy = { state: { projects: Array.from({ length: group === "incomplete" ? 1 : group ? 2 : 50 }, (_, i) => ({
                ...fixtureProject("c" + i), workspaceProjectId: group ? "c0" : undefined, revision: group === "local" ? undefined : 1,
            })) },
                version: 0, storageRevision: 13, tombstones: { projects: { removed: 11 }, connections: {}, nodes: { c2: { old: 9 } }, sessions: {}, messages: {} } };
            await storage.setItem("untouched", "asset/history/drafts");
            await storage.setItem(CANVAS_STORE_KEY, JSON.stringify(legacy));
        },
        async edit(id: string, title: string, nodeTitle?: string) {
            const current = getState().openProject(id)!;
            getState().updateProject(id, nodeTitle ? { nodes: current.nodes.map((n) => ({ ...n, title: nodeTitle })) } : { title });
            await flush();
        },
        deleteConfirmed: deleteLocalCanvasProjects,
        async remove(id: string) { getState().deleteProjects([id]); await flush(); },
        async bootstrap(total: number) {
            state.online = true;
            state.total = total;
            await Promise.all([hydrateLocalCanvasProjectsFromBackend(), hydrateLocalCanvasProjectsFromBackend()]);
            return readCanvasDirectoryPage(1);
        },
        async members() {
            const root = (await readCanvasDirectoryPage(1)).projects[0];
            return { ids: await canvasGroupIds([root]), first: (await readCanvasGroup(root))[0]?.id };
        },
        async render() {
            useUserStore.getState().setHydrated(true);
            createRoot(document.querySelector("#root")!).render(<MemoryRouter initialEntries={["/canvas"]}><App><QueryClientProvider client={new QueryClient()}>
                <CanvasPage />
            </QueryClientProvider></App></MemoryRouter>);
        },
        page: readCanvasDirectoryPage,
    };
}
run().then((value) => Object.assign(window, { fixture: value })).catch((err) => { document.body.textContent = String(err); throw err; });
