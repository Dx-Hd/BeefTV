import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import axios, { type InternalAxiosRequestConfig } from "axios";
import { createHash } from "node:crypto";
import type LocalForage from "localforage";

import { DRAWING_DOCUMENTS_STORE_NAME, installLocalForageStoreFactoryForTests } from "@/lib/localforage-storage";
import { acquireTeamDrawingOperation } from "@/lib/canvas/canvas-drawing-guard";
import { normalizeCanvasNodeTimestamps, stampCanvasNodeChanges } from "@/lib/canvas/canvas-node-timestamps";
import { normalizeCanvasMediaNodeSemanticsList } from "@/lib/canvas/canvas-node-semantics";
import { setActiveUserScope } from "@/lib/user-scope";
import { createTeamCanvasRequest } from "@/pages/canvas/use-team-canvas-creation";
import { apiClient } from "@/services/api/request";
import { pauseCanvasBackendSubmit } from "@/services/canvas-revision-conflict";
import { resetCanvasOperationJournalMemory, updateCanvasOperationJournal } from "@/services/canvas-operation-journal";
import { resetLocalCanvasBackendSaveState, syncLocalCanvasProjectToBackend } from "@/services/local-workspace-repository";
import { acknowledgeTeamCanvasCopy, confirmTeamCanvasSaved, duplicateTeamCanvasProject, listTeamCanvasProjects, renameTeamCanvasProject, switchTeamCanvasProject, type TeamCanvasEditorAccess } from "@/services/team-canvas-management";
import { readTeamCanvasProject } from "@/services/team-canvas-repository";
import { endTeamCanvasSession, prepareTeamCanvasOpen, startTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import { clearCanvasDocumentBase, clearCanvasExternalRevisionConflict, recordCanvasDocumentBase, useCanvasStore, type CanvasProject } from "@/stores/canvas/use-canvas-store";
import { useSyncProgressStore } from "@/stores/use-sync-progress-store";
import { CanvasNodeType, type CanvasNodeData } from "@/types/canvas";

const previousAdapter = apiClient.defaults.adapter;
const previousWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
const previousNavigator = Object.getOwnPropertyDescriptor(globalThis, "navigator");
let session: TeamCanvasSession;
let source: CanvasProject;
let live: ReturnType<TeamCanvasEditorAccess["readLive"]>;
let access: TeamCanvasEditorAccess;
let saves: number;
let data: Map<string, unknown>;
let failIntentWrite: boolean;

function deferred<T = void>() {
    let resolve!: (value: T | PromiseLike<T>) => void;
    const promise = new Promise<T>((done) => { resolve = done; });
    return { promise, resolve };
}

function imageNode(): CanvasNodeData {
    return {
        id: "image-1", type: CanvasNodeType.Image, title: "测试图片", position: { x: 10, y: 20 }, width: 320, height: 240,
        metadata: { content: "/api/team/resources/resource-1/file", storageKey: "resource:resource-1", assetId: "asset-1", mimeType: "image/png", status: "success" },
    };
}

function canvas(id = "source"): CanvasProject {
    return {
        id, revision: 3, title: "团队画布", createdAt: "fixture", updatedAt: "fixture", nodes: [imageNode()], connections: [],
        chatSessions: [], activeChatId: null, backgroundMode: "grid", showImageInfo: false, viewport: { x: 20, y: 30, k: 1 }, directorScenes: [],
    };
}

function reply(config: InternalAxiosRequestConfig, value: unknown) {
    return { config, status: 200, statusText: "OK", headers: {}, data: { code: 0, msg: "", data: value } };
}

function fail(config: InternalAxiosRequestConfig, status: number): never {
    throw new axios.AxiosError("fixture failure", "ERR_BAD_REQUEST", config, undefined, {
        config, status, statusText: "Error", headers: {}, data: { code: status, msg: "fixture failure" },
    });
}

function newSession(role: "editor" | "viewer" = "editor", canvasId = "source") {
    return startTeamCanvasSession({ session: "fixture-token", member: { id: "member", teamId: "team", login: "fixture", displayName: "Fixture", role, active: true } }, canvasId);
}

function currentLive(project: CanvasProject) {
    return { nodes: project.nodes, connections: project.connections, chatSessions: project.chatSessions, activeChatId: project.activeChatId };
}

function setSource(project: CanvasProject) {
    source = project;
    live = currentLive(project);
    useCanvasStore.setState({ projects: [project] });
    recordCanvasDocumentBase(project, session.scope);
}

function createdDocument(config: InternalAxiosRequestConfig): Record<string, unknown> {
    const body = typeof config.data === "string" ? JSON.parse(config.data) : config.data;
    return structuredClone(body.document);
}

function serverCopy(document: Record<string, unknown>) {
    return { ...structuredClone(document), revision: 1, createdAt: "server-created", updatedAt: "server-updated", projectId: "", folderId: "", viewport: { x: 0, y: 0, k: 1 } };
}

beforeEach(() => {
    data = new Map();
    failIntentWrite = false;
    const fakeWindow: Record<string, unknown> = {
        location: { href: "http://127.0.0.1:4318/team.html", origin: "http://127.0.0.1:4318", search: "" },
        localStorage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    };
    fakeWindow.parent = fakeWindow;
    Object.defineProperty(globalThis, "window", { configurable: true, writable: true, value: fakeWindow });
    Object.defineProperty(globalThis, "navigator", { configurable: true, writable: true, value: { locks: { request: async (name: string, options: unknown, run?: (lock: { name: string }) => Promise<unknown>) => (run ?? options as (lock: { name: string }) => Promise<unknown>)({ name }) } } });
    installLocalForageStoreFactoryForTests((name) => ({
        ready: async () => undefined,
        getItem: async (key: string) => data.get(`${name}\0${key}`) ?? null,
        setItem: async (key: string, value: unknown) => {
            if (failIntentWrite && key.includes("team-canvas-copy-intent")) throw new Error("fixture storage failure");
            data.set(`${name}\0${key}`, value);
            return value;
        },
        removeItem: async (key: string) => { data.delete(`${name}\0${key}`); },
        keys: async () => [...data.keys()].filter((key) => key.startsWith(`${name}\0`)).map((key) => key.slice(name.length + 1)), length: async () => 0, iterate: async () => undefined,
    }) as unknown as LocalForage);
    resetLocalCanvasBackendSaveState();
    resetCanvasOperationJournalMemory();
    session = newSession();
    setActiveUserScope(session.scope, { persist: false });
    setSource(canvas());
    saves = 0;
    access = { save: async () => { saves += 1; return true; }, readLive: () => live };
    apiClient.defaults.adapter = async (config) => { throw new Error(`unexpected fixture request ${config.url}`); };
});

afterEach(() => {
    endTeamCanvasSession(session);
    clearCanvasDocumentBase("source", session.scope);
    clearCanvasDocumentBase("other", session.scope);
    clearCanvasExternalRevisionConflict(session.scope, "source");
    clearCanvasExternalRevisionConflict(session.scope, "other");
    resetLocalCanvasBackendSaveState();
    resetCanvasOperationJournalMemory();
    useSyncProgressStore.getState().clearAll();
    apiClient.defaults.adapter = previousAdapter;
    setActiveUserScope("guest", { persist: false });
    installLocalForageStoreFactoryForTests();
    if (previousWindow) Object.defineProperty(globalThis, "window", previousWindow);
    else Reflect.deleteProperty(globalThis, "window");
    if (previousNavigator) Object.defineProperty(globalThis, "navigator", previousNavigator);
    else Reflect.deleteProperty(globalThis, "navigator");
});

describe("团队画布列表与切换", () => {
    test("新建前拒绝未保存的实时编辑", async () => {
        live = { ...live, nodes: source.nodes.map((node) => ({ ...node, title: "尚未保存" })) };
        await expect(confirmTeamCanvasSaved(session, access)).rejects.toThrow("画布内容在保存期间发生变化");
        expect(saves).toBe(1);
    });

    test("新建回执丢失时按原编号查询已创建的画布", async () => {
        const calls: string[] = [];
        apiClient.defaults.adapter = async (config) => {
            calls.push(`${config.method} ${config.url}`);
            expect(config.headers.get("Authorization")).toBe("Bearer fixture-token");
            if (config.method === "post") {
                expect(createdDocument(config).id).toBe("new-canvas");
                throw new axios.AxiosError("fixture network failure", "ERR_NETWORK", config);
            }
            return reply(config, { ...canvas("new-canvas"), revision: 1 });
        };
        await createTeamCanvasRequest(session, "new-canvas", new AbortController().signal);
        expect(calls).toEqual(["post /team/canvases", "get /team/canvases/new-canvas"]);
    });

    test("新建回执和原画布都无法确认时提示核对", async () => {
        apiClient.defaults.adapter = async (config) => {
            if (config.method === "post") throw new axios.AxiosError("fixture network failure", "ERR_NETWORK", config);
            return fail(config, 404);
        };
        await expect(createTeamCanvasRequest(session, "new-canvas", new AbortController().signal)).rejects.toThrow("画布创建结果未确认");
    });

    test("列表使用团队 Bearer，返回真实团队画布并传播错误", async () => {
        const paths: string[] = [];
        apiClient.defaults.adapter = async (config) => {
            paths.push(`${config.method} ${config.url}`);
            expect(config.headers.get("Authorization")).toBe("Bearer fixture-token");
            if (paths.length === 1) return reply(config, [{ id: "source", title: "当前" }, { id: "other", title: "其他" }]);
            return fail(config, 403);
        };
        expect(await listTeamCanvasProjects(session)).toEqual([{ id: "source", title: "当前" }, { id: "other", title: "其他" }]);
        await expect(listTeamCanvasProjects(session)).rejects.toMatchObject({ status: 403 });
        expect(paths).toEqual(["get /team/canvases", "get /team/canvases"]);
    });

    test("重命名其他团队画布只提交标题和当前版本", async () => {
        const calls: string[] = [];
        apiClient.defaults.adapter = async (config) => {
            calls.push(`${config.method} ${config.url}`);
            expect(config.headers.get("Authorization")).toBe("Bearer fixture-token");
            if (config.method === "get") return reply(config, canvas("other"));
            const body = typeof config.data === "string" ? JSON.parse(config.data) : config.data;
            expect(body).toEqual({ revision: 3, document: { title: "新名称" } });
            return reply(config, { document: { ...canvas("other"), title: "新名称", revision: 4 } });
        };
        await renameTeamCanvasProject(session, "other", " 新名称 ", access);
        expect(saves).toBe(1);
        expect(calls).toEqual(["get /team/canvases/other", "put /team/canvases/other"]);
        expect(useCanvasStore.getState().openProject("source")?.title).toBe(source.title);
    });

    test("其他画布重命名遇到草稿、版本冲突或查看权限时不能覆盖", async () => {
        await updateCanvasOperationJournal("other", session.scope, (journal) => ({ ...journal, inFlight: { operationId: "pending", expectedRevision: 3, payload: { canvasId: "other", expectedRevision: 3, document: canvas("other") } } }));
        await expect(renameTeamCanvasProject(session, "other", "新名称", access)).rejects.toThrow("未处理的本地草稿");
        await updateCanvasOperationJournal("other", session.scope, (journal) => ({ ...journal, inFlight: null }));
        apiClient.defaults.adapter = async (config) => config.method === "get" ? reply(config, canvas("other")) : fail(config, 409);
        await expect(renameTeamCanvasProject(session, "other", "新名称", access)).rejects.toMatchObject({ status: 409 });
        endTeamCanvasSession(session);
        session = newSession("viewer");
        setActiveUserScope(session.scope, { persist: false });
        await expect(renameTeamCanvasProject(session, "other", "新名称", access)).rejects.toMatchObject({ status: 403 });
    });

    test("切换前保存并确认团队目标，再通知外层", async () => {
        const order: string[] = [];
        access.save = async () => { order.push("save"); return true; };
        apiClient.defaults.adapter = async (config) => {
            order.push(`${config.method} ${config.url}`);
            expect(config.headers.get("Authorization")).toBe("Bearer fixture-token");
            return reply(config, canvas("other"));
        };
        await switchTeamCanvasProject(session, "other", access, (id) => order.push(`open ${id}`));
        expect(order).toEqual(["save", "get /team/canvases/other", "open other"]);
    });

    test.each(["same", "role", "token", "member", "team", "target"])("切换时只有本次目标和相同授权可以使用刚读取的文档一次 (%s)", async (change) => {
        const auth = session.auth;
        const target = canvas("other");
        prepareTeamCanvasOpen(session, target);
        endTeamCanvasSession(session);
        const id = change === "target" ? "different" : target.id;
        session = startTeamCanvasSession({
            session: change === "token" ? "new-session" : auth.session,
            member: { ...auth.member, id: change === "member" ? "other-member" : auth.member.id,
                teamId: change === "team" ? "other-team" : auth.member.teamId,
                role: change === "role" ? "viewer" : auth.member.role },
        }, id);
        let reads = 0;
        apiClient.defaults.adapter = async config => {
            expect(config.url).toBe(`/team/canvases/${id}`);
            reads++;
            return { config, status: 200, statusText: "OK", headers: {}, data: { code: 0, data: { ...canvas(id), title: "新读取的标题" } } };
        };
        expect((await readTeamCanvasProject(session, id)).title).toBe(change === "same" ? target.title : "新读取的标题");
        expect(reads).toBe(change === "same" ? 0 : 1);
        expect((await readTeamCanvasProject(session, id)).title).toBe("新读取的标题");
        expect(reads).toBe(change === "same" ? 1 : 2);
    });

    test("实际保存链先用团队 CAS 提交编辑，再切换", async () => {
        let remote = structuredClone(source);
        const paths: string[] = [];
        const edited = { ...imageNode(), title: "尚未提交的标题" };
        useCanvasStore.getState().updateProject("source", { nodes: [edited] });
        live = { ...live, nodes: [edited] };
        access.save = async () => { await syncLocalCanvasProjectToBackend("source"); return true; };
        apiClient.defaults.adapter = async (config) => {
            paths.push(`${config.method} ${config.url}`);
            expect(config.headers.get("Authorization")).toBe("Bearer fixture-token");
            if (config.url === "/team/canvases/source" && config.method === "put") {
                const body = typeof config.data === "string" ? JSON.parse(config.data) : config.data;
                expect(body.revision).toBe(3);
                remote = { ...remote, ...body.document, id: "source", revision: 4 };
                return reply(config, { document: remote });
            }
            if (config.url === "/team/canvases/other") return reply(config, canvas("other"));
            throw new Error(`unexpected ${config.url}`);
        };
        const opened: string[] = [];
        await switchTeamCanvasProject(session, "other", access, (id) => opened.push(id));
        expect(remote.nodes[0].title).toBe("尚未提交的标题");
        expect(paths).toEqual(["put /team/canvases/source", "get /team/canvases/other"]);
        expect(opened).toEqual(["other"]);
    });

    test("编辑者画布打开时自动补齐时间与媒体语义不阻断切换", async () => {
        const project = canvas();
        project.createdAt = project.updatedAt = "2026-01-01T00:00:00.000Z";
        setSource(project);
        live = { ...live, nodes: normalizeCanvasMediaNodeSemanticsList(normalizeCanvasNodeTimestamps(project.nodes, { createdAt: project.createdAt, updatedAt: project.updatedAt })) };
        const opened: string[] = [];
        apiClient.defaults.adapter = async (config) => reply(config, canvas("other"));
        await switchTeamCanvasProject(session, "other", access, (id) => opened.push(id));
        expect(opened).toEqual(["other"]);
        expect(saves).toBe(1);
        expect(useCanvasStore.getState().openProject("source")?.nodes).toEqual(project.nodes);
    });

    test("保存标题后旧节点保留打开时的补齐时间，仍可切换", async () => {
        const project = canvas();
        project.createdAt = "2026-01-01T00:00:00.000Z";
        project.updatedAt = "2026-02-01T00:00:00.000Z";
        setSource({ ...project, title: "已保存的新标题", updatedAt: "2026-03-01T00:00:00.000Z" });
        const nodes = normalizeCanvasMediaNodeSemanticsList(normalizeCanvasNodeTimestamps(project.nodes, project));
        live = { ...live, nodes };
        apiClient.defaults.adapter = async config => reply(config, canvas("other"));
        const opened: string[] = [];
        await switchTeamCanvasProject(session, "other", access, id => opened.push(id));
        expect(opened).toEqual(["other"]);
        live = { ...live, nodes: nodes.map(node => ({ ...node, title: "另外编辑过的节点" })) };
        await expect(switchTeamCanvasProject(session, "other", access, id => opened.push(id))).rejects.toThrow("保存期间发生变化");
        expect(opened).toEqual(["other"]);
    });

    test("编辑者规范化后的真实节点修改仍阻断切换", async () => {
        const project = canvas();
        project.createdAt = project.updatedAt = "2026-01-01T00:00:00.000Z";
        setSource(project);
        const [openedNode] = normalizeCanvasMediaNodeSemanticsList(normalizeCanvasNodeTimestamps(project.nodes, { createdAt: project.createdAt, updatedAt: project.updatedAt }));
        const edits = [
            { ...openedNode, title: "未保存标题" },
            { ...openedNode, metadata: { ...openedNode.metadata, content: "未保存内容" } },
            { ...openedNode, width: openedNode.width + 1 },
        ];
        let calls = 0;
        apiClient.defaults.adapter = async (config) => { calls += 1; return reply(config, canvas("other")); };
        const opened: string[] = [];
        for (const edit of edits) {
            live = { ...live, nodes: [edit] };
            await expect(switchTeamCanvasProject(session, "other", access, (id) => opened.push(id))).rejects.toThrow("保存期间发生变化");
            expect(live.nodes[0]).toEqual(edit);
        }
        expect(calls).toBe(0);
        expect(opened).toEqual([]);
    });

    test("保存失败或存在冲突时不读取目标也不切换", async () => {
        const opened: string[] = [];
        let calls = 0;
        apiClient.defaults.adapter = async (config) => { calls += 1; return reply(config, canvas("other")); };
        access.save = async () => false;
        await expect(switchTeamCanvasProject(session, "other", access, (id) => opened.push(id))).rejects.toThrow("保存未完成");
        access.save = async () => true;
        pauseCanvasBackendSubmit("source", session.scope);
        await expect(switchTeamCanvasProject(session, "other", access, (id) => opened.push(id))).rejects.toThrow("未保存内容或冲突");
        expect(calls).toBe(0);
        expect(opened).toEqual([]);
    });

    test("团队 CAS 冲突保留本地编辑且不切换", async () => {
        await updateCanvasOperationJournal("source", session.scope, (journal) => ({ ...journal, confirmedRevision: 3, confirmedSnapshot: source }));
        const edited = { ...imageNode(), title: "本地标题" };
        useCanvasStore.getState().updateProject("source", { nodes: [edited] });
        live = { ...live, nodes: [edited] };
        access.save = async () => { await syncLocalCanvasProjectToBackend("source"); return true; };
        const paths: string[] = [];
        apiClient.defaults.adapter = async (config) => {
            paths.push(`${config.method} ${config.url}`);
            if (config.method === "put") return fail(config, 409);
            if (config.url === "/team/canvases/source") return reply(config, { ...source, revision: 4, nodes: [{ ...imageNode(), title: "远端标题" }] });
            throw new Error(`unexpected ${config.url}`);
        };
        const opened: string[] = [];
        await expect(switchTeamCanvasProject(session, "other", access, (id) => opened.push(id))).rejects.toThrow();
        expect(useCanvasStore.getState().openProject("source")?.nodes[0].title).toBe("本地标题");
        expect(paths).toEqual(["put /team/canvases/source", "get /team/canvases/source"]);
        expect(opened).toEqual([]);
    });

    test("目标读取期间编辑变化会阻断切换", async () => {
        const entered = deferred();
        const gate = deferred();
        const opened: string[] = [];
        apiClient.defaults.adapter = async (config) => { entered.resolve(); await gate.promise; return reply(config, canvas("other")); };
        const pending = switchTeamCanvasProject(session, "other", access, (id) => opened.push(id));
        await entered.promise;
        live = { ...live, nodes: [{ ...imageNode(), title: "尚未保存的编辑" }] };
        gate.resolve();
        await expect(pending).rejects.toThrow("保存期间发生变化");
        expect(opened).toEqual([]);
    });

    test("查看成员能切换但不能复制", async () => {
        endTeamCanvasSession(session);
        session = newSession("viewer");
        setActiveUserScope(session.scope, { persist: false });
        setSource(canvas());
        const opened: string[] = [];
        apiClient.defaults.adapter = async (config) => reply(config, canvas("other"));
        await switchTeamCanvasProject(session, "other", access, (id) => opened.push(id));
        await expect(duplicateTeamCanvasProject(session, "source", access)).rejects.toMatchObject({ status: 403 });
        expect(saves).toBe(0);
        expect(opened).toEqual(["other"]);
    });

    test("查看成员展开背板后仍可切换，且不提交浏览状态", async () => {
        endTeamCanvasSession(session);
        session = newSession("viewer");
        setActiveUserScope(session.scope, { persist: false });
        const project = canvas();
        project.createdAt = project.updatedAt = "2026-01-01T00:00:00.000Z";
        project.nodes = [{
            id: "frame", type: CanvasNodeType.Frame, title: "折叠背板", position: { x: 0, y: 0 }, width: 240, height: 144,
            createdAt: project.createdAt, updatedAt: project.updatedAt,
            metadata: { frame: { collapsed: true, expandedWidth: 500, expandedHeight: 300 } },
        }];
        setSource(project);
        const expanded = { ...project.nodes[0], width: 500, height: 300, metadata: { frame: { collapsed: false, expandedWidth: 500, expandedHeight: 300 } } };
        live = { ...live, nodes: stampCanvasNodeChanges(project.nodes, [expanded], "2026-01-02T00:00:00.000Z") };
        const calls: string[] = [];
        apiClient.defaults.adapter = async (config) => { calls.push(`${config.method} ${config.url}`); return reply(config, canvas("other")); };
        const opened: string[] = [];
        await switchTeamCanvasProject(session, "other", access, (id) => opened.push(id));
        expect(opened).toEqual(["other"]);
        expect(calls).toEqual(["get /team/canvases/other"]);
        expect(useCanvasStore.getState().openProject("source")?.nodes[0]).toEqual(project.nodes[0]);
        expect(saves).toBe(0);
    });

    test("查看成员折叠已展开背板并再次展开后可切换", async () => {
        endTeamCanvasSession(session);
        session = newSession("viewer");
        setActiveUserScope(session.scope, { persist: false });
        const project = canvas();
        project.createdAt = project.updatedAt = "2026-01-01T00:00:00.000Z";
        project.nodes = [{
            id: "frame", type: CanvasNodeType.Frame, title: "背板", position: { x: 0, y: 0 }, width: 500, height: 300,
            createdAt: project.createdAt, updatedAt: project.updatedAt,
            metadata: { frame: { collapsed: false, expandedWidth: 500, expandedHeight: 300 } },
        }];
        setSource(project);
        const collapsed = { ...project.nodes[0], width: 240, height: 144, metadata: { frame: { collapsed: true, expandedWidth: 500, expandedHeight: 300 } } };
        const collapsedNodes = stampCanvasNodeChanges(project.nodes, [collapsed], "2026-01-02T00:00:00.000Z");
        live = { ...live, nodes: collapsedNodes };
        apiClient.defaults.adapter = async (config) => reply(config, canvas("other"));
        const opened: string[] = [];
        await switchTeamCanvasProject(session, "other", access, (id) => opened.push(id));
        const expandedAgain = { ...collapsedNodes[0], width: 500, height: 300, metadata: { frame: { collapsed: false, expandedWidth: 500, expandedHeight: 300 } } };
        live = { ...live, nodes: stampCanvasNodeChanges(collapsedNodes, [expandedAgain], "2026-01-03T00:00:00.000Z") };
        await switchTeamCanvasProject(session, "other", access, (id) => opened.push(id));
        expect(opened).toEqual(["other", "other"]);
        expect(useCanvasStore.getState().openProject("source")?.nodes).toEqual(project.nodes);
    });

    test("查看成员的非浏览编辑或持久草稿仍阻断切换", async () => {
        endTeamCanvasSession(session);
        session = newSession("viewer");
        setActiveUserScope(session.scope, { persist: false });
        const project = canvas();
        project.nodes = [{ id: "frame", type: CanvasNodeType.Frame, title: "背板", position: { x: 0, y: 0 }, width: 240, height: 144, metadata: { frame: { collapsed: true, expandedWidth: 500, expandedHeight: 300 } } }];
        setSource(project);
        const expanded = { ...project.nodes[0], width: 500, height: 300, metadata: { frame: { collapsed: false, expandedWidth: 500, expandedHeight: 300 } } };
        let calls = 0;
        apiClient.defaults.adapter = async (config) => { calls += 1; return reply(config, canvas("other")); };
        const opened: string[] = [];
        live = { ...live, nodes: [{ ...expanded, title: "未保存标题" }] };
        await expect(switchTeamCanvasProject(session, "other", access, (id) => opened.push(id))).rejects.toThrow("保存期间发生变化");
        live = { ...live, nodes: [{ ...expanded, width: 501 }] };
        await expect(switchTeamCanvasProject(session, "other", access, (id) => opened.push(id))).rejects.toThrow("保存期间发生变化");
        useCanvasStore.getState().updateProject("source", { nodes: [{ ...project.nodes[0], title: "持久草稿标题" }] });
        live = { ...live, nodes: [expanded] };
        await expect(switchTeamCanvasProject(session, "other", access, (id) => opened.push(id))).rejects.toThrow("未保存内容或冲突");
        expect(useCanvasStore.getState().openProject("source")?.nodes[0].title).toBe("持久草稿标题");
        expect(calls).toBe(0);
        expect(opened).toEqual([]);
    });

    test("查看成员查询目标期间出现非浏览修改时不切换", async () => {
        endTeamCanvasSession(session);
        session = newSession("viewer");
        setActiveUserScope(session.scope, { persist: false });
        const project = canvas();
        project.nodes = [{ id: "frame", type: CanvasNodeType.Frame, title: "背板", position: { x: 0, y: 0 }, width: 240, height: 144, metadata: { frame: { collapsed: true, expandedWidth: 500, expandedHeight: 300 } } }];
        setSource(project);
        const expanded = { ...project.nodes[0], width: 500, height: 300, metadata: { frame: { collapsed: false, expandedWidth: 500, expandedHeight: 300 } } };
        live = { ...live, nodes: [expanded] };
        const entered = deferred();
        const gate = deferred();
        apiClient.defaults.adapter = async (config) => { entered.resolve(); await gate.promise; return reply(config, canvas("other")); };
        const opened: string[] = [];
        const pending = switchTeamCanvasProject(session, "other", access, (id) => opened.push(id));
        await entered.promise;
        live = { ...live, nodes: [{ ...expanded, title: "等待期间新增的草稿" }] };
        gate.resolve();
        await expect(pending).rejects.toThrow("保存期间发生变化");
        expect(opened).toEqual([]);
    });

    test("查看成员切换前恢复提交日记并保留未决草稿", async () => {
        endTeamCanvasSession(session);
        session = newSession("viewer");
        setActiveUserScope(session.scope, { persist: false });
        const project = canvas();
        project.nodes = [{ id: "frame", type: CanvasNodeType.Frame, title: "背板", position: { x: 0, y: 0 }, width: 240, height: 144, metadata: { frame: { collapsed: true, expandedWidth: 500, expandedHeight: 300 } } }];
        setSource(project);
        live = { ...live, nodes: [{ ...project.nodes[0], width: 500, height: 300, metadata: { frame: { collapsed: false, expandedWidth: 500, expandedHeight: 300 } } }] };
        await updateCanvasOperationJournal("source", session.scope, (journal) => ({
            ...journal, inFlight: { operationId: "viewer-fixture", expectedRevision: 3, payload: { canvasId: "source", expectedRevision: 3, document: project } },
        }));
        resetCanvasOperationJournalMemory();
        let calls = 0;
        apiClient.defaults.adapter = async (config) => { calls += 1; return reply(config, canvas("other")); };
        await expect(switchTeamCanvasProject(session, "other", access, () => {})).rejects.toThrow("未保存内容或冲突");
        expect(useCanvasStore.getState().openProject("source")?.nodes).toEqual(project.nodes);
        expect(calls).toBe(0);
    });

    test("编辑成员的背板更改仍必须保存", async () => {
        const project = canvas();
        project.nodes = [{ id: "frame", type: CanvasNodeType.Frame, title: "背板", position: { x: 0, y: 0 }, width: 240, height: 144, metadata: { frame: { collapsed: true, expandedWidth: 500, expandedHeight: 300 } } }];
        setSource(project);
        live = { ...live, nodes: [{ ...project.nodes[0], width: 500, height: 300, metadata: { frame: { collapsed: false, expandedWidth: 500, expandedHeight: 300 } } }] };
        let calls = 0;
        apiClient.defaults.adapter = async (config) => { calls += 1; return reply(config, canvas("other")); };
        await expect(switchTeamCanvasProject(session, "other", access, () => {})).rejects.toThrow("保存期间发生变化");
        expect(calls).toBe(0);
    });

    test("切出并切回团队作用域仍中止旧切换", async () => {
        const entered = deferred();
        const gate = deferred();
        const opened: string[] = [];
        apiClient.defaults.adapter = async (config) => { entered.resolve(); await gate.promise; return reply(config, canvas("other")); };
        const pending = switchTeamCanvasProject(session, "other", access, (id) => opened.push(id));
        await entered.promise;
        setActiveUserScope("other-scope", { persist: false });
        setActiveUserScope(session.scope, { persist: false });
        gate.resolve();
        await expect(pending).rejects.toThrow("作用域已切换");
        expect(opened).toEqual([]);
    });
});

describe("团队画布复制", () => {
    test("含绘图的当前画布只复制已确认版本并持久核对回执", async () => {
        const drawing = canvas();
        drawing.nodes = [{ id: "draw", type: CanvasNodeType.Drawing, title: "绘图", position: { x: 0, y: 0 }, width: 200, height: 200, metadata: { drawingId: "sketch", drawingRevision: 2, drawingShapeCount: 1, drawingPageCount: 1 } }];
        setSource(drawing);
        const paths: string[] = [];
        let receipt: unknown;
        apiClient.defaults.adapter = async (config) => {
            paths.push(`${config.method} ${config.url}`);
            expect(config.headers.get("Authorization")).toBe("Bearer fixture-token");
            if (config.url === "/team/canvases/source") return reply(config, source);
            if (config.url === "/team/canvases/source/drawings/sketch") return reply(config, { drawing: { drawingId: "sketch", engine: "excalidraw", revision: 2, snapshot: { elements: [{ id: "shape" }] }, shapeCount: 1, pageCount: 1, updatedAt: "fixture" } });
            if (config.method === "post" && config.url?.startsWith("/team/canvas-copies/")) {
                const body = String(config.data);
                expect(JSON.parse(body)).toEqual({ sourceCanvasId: "source", sourceRevision: 3, drawings: [{ drawingId: "sketch", revision: 2 }] });
                receipt = { operationId: config.url.split("/").pop(), requestHash: createHash("sha256").update(body).digest("hex"), sourceCanvasId: "source", sourceRevision: 3, canvasId: "team-copy-result", canvasRevision: 2, drawings: [{ sourceDrawingId: "sketch", sourceRevision: 2, drawingId: "independent-drawing", revision: 1, snapshotHash: "a".repeat(64) }] };
                return reply(config, receipt);
            }
            if (config.method === "get" && config.url?.startsWith("/team/canvas-copies/")) return reply(config, receipt);
            throw new Error(`unexpected ${config.url}`);
        };
        expect(await duplicateTeamCanvasProject(session, "source", access)).toBe("team-copy-result");
        expect(paths.filter((path) => path.startsWith("post ")).length).toBe(1);
        await acknowledgeTeamCanvasCopy(session, "source", "team-copy-result");
        expect(paths.filter((path) => path.startsWith("get /team/canvas-copies/")).length).toBe(1);
        expect(source.nodes[0].metadata?.drawingId).toBe("sketch");
    });

    test("绘图编辑、草稿和其他画布的绘图均阻断复制", async () => {
        const drawing = canvas();
        drawing.nodes = [{ id: "draw", type: CanvasNodeType.Drawing, title: "绘图", position: { x: 0, y: 0 }, width: 200, height: 200, metadata: { drawingId: "sketch", drawingRevision: 1, drawingShapeCount: 1, drawingPageCount: 1 } }];
        setSource(drawing);
        let posts = 0;
        apiClient.defaults.adapter = async (config) => { if (config.method === "post") posts++; return reply(config, source); };
        const release = await acquireTeamDrawingOperation("source");
        await expect(duplicateTeamCanvasProject(session, "source", access)).rejects.toThrow("绘图正在编辑");
        release();
        data.set(`${DRAWING_DOCUMENTS_STORE_NAME}\0${session.scope}:source:sketch`, { version: 3, draft: { document: { snapshot: { elements: [{ id: "draft" }] } } } });
        await expect(duplicateTeamCanvasProject(session, "source", access)).rejects.toThrow("未保存的绘图草稿");
        data.delete(`${DRAWING_DOCUMENTS_STORE_NAME}\0${session.scope}:source:sketch`);
        const other = { ...drawing, id: "other" };
        setSource(canvas());
        apiClient.defaults.adapter = async (config) => { if (config.method === "post") posts++; return reply(config, other); };
        await expect(duplicateTeamCanvasProject(session, "other", access)).rejects.toThrow("请先打开含绘图的画布");
        expect(posts).toBe(0);
    });

    test("明确的源版本冲突允许同步后重新复制，普通冲突保留原操作", async () => {
        const drawing = canvas();
        drawing.nodes = [{ id: "draw", type: CanvasNodeType.Drawing, title: "绘图", position: { x: 0, y: 0 }, width: 200, height: 200, metadata: { drawingId: "sketch", drawingRevision: 1, drawingShapeCount: 1, drawingPageCount: 1 } }];
        setSource(drawing);
        const operations: string[] = [];
        let reason = "team_canvas_copy_source_changed";
        apiClient.defaults.adapter = async (config) => {
            if (config.url === "/team/canvases/source") return reply(config, source);
            if (config.url === "/team/canvases/source/drawings/sketch") return reply(config, { drawing: { drawingId: "sketch", engine: "excalidraw", revision: 1, snapshot: { elements: [{ id: "shape" }] }, shapeCount: 1, pageCount: 1 } });
            if (config.url?.startsWith("/team/canvas-copies/")) {
                operations.push(`${config.method} ${config.url}`);
                if (config.method === "post") throw new axios.AxiosError("conflict", "ERR_BAD_REQUEST", config, undefined, { config, status: 409, statusText: "Conflict", headers: {}, data: { code: 409, msg: "源版本已变化", reason } });
                return fail(config, 404);
            }
            throw new Error(`unexpected ${config.url}`);
        };
        await expect(duplicateTeamCanvasProject(session, "source", access)).rejects.toThrow("源版本已变化");
        reason = "conflict";
        await expect(duplicateTeamCanvasProject(session, "source", access)).rejects.toThrow("结果未确认");
        await expect(duplicateTeamCanvasProject(session, "source", access)).rejects.toThrow("结果未确认");
        const posts = operations.filter((entry) => entry.startsWith("post "));
        expect(posts).toHaveLength(2);
        expect(posts[0]).not.toBe(posts[1]);
        expect(operations.at(-1)).toBe(posts[1].replace(/^post /, "get "));
    });

    test("绘图复制断线后只查询同一操作，不再次创建", async () => {
        const drawing = canvas();
        drawing.nodes = [{ id: "draw", type: CanvasNodeType.Drawing, title: "绘图", position: { x: 0, y: 0 }, width: 200, height: 200, metadata: { drawingId: "sketch", drawingRevision: 1, drawingShapeCount: 1, drawingPageCount: 1 } }];
        setSource(drawing);
        let receipt: unknown;
        let available = false;
        let posts = 0;
        const operations: string[] = [];
        apiClient.defaults.adapter = async (config) => {
            if (config.url === "/team/canvases/source") return reply(config, source);
            if (config.url === "/team/canvases/source/drawings/sketch") return reply(config, { drawing: { drawingId: "sketch", engine: "excalidraw", revision: 1, snapshot: { elements: [{ id: "shape" }] }, shapeCount: 1, pageCount: 1, updatedAt: "fixture" } });
            if (config.url?.startsWith("/team/canvas-copies/")) {
                const operationId = config.url.split("/").pop()!;
                operations.push(operationId);
                if (config.method === "post") {
                    posts++;
                    receipt = { operationId, requestHash: createHash("sha256").update(String(config.data)).digest("hex"), sourceCanvasId: "source", sourceRevision: 3, canvasId: "team-copy-result", canvasRevision: 2, drawings: [{ sourceDrawingId: "sketch", sourceRevision: 1, drawingId: "independent-drawing", revision: 1, snapshotHash: "b".repeat(64) }] };
                    throw new axios.AxiosError("connection lost", "ERR_NETWORK", config);
                }
                if (!available) return fail(config, 404);
                return reply(config, receipt);
            }
            throw new Error(`unexpected ${config.url}`);
        };
        await expect(duplicateTeamCanvasProject(session, "source", access)).rejects.toThrow("结果未确认");
        available = true;
        expect(await duplicateTeamCanvasProject(session, "source", access)).toBe("team-copy-result");
        expect(posts).toBe(1);
        expect(new Set(operations).size).toBe(1);
        await acknowledgeTeamCanvasCopy(session, "source", "team-copy-result");
    });

    test("保存后复制完整内容并隔离生成任务、批次与工作流运行态", async () => {
        const generated = imageNode();
        generated.metadata = {
            ...generated.metadata, status: "loading", taskId: "task-old", taskClientOperationId: "operation-old", taskStatus: "running",
            generationSubmissionState: "unknown", taskClientOperationInput: "frozen", taskClientOperationTerminal: false,
            agentGenerationContinuation: { id: "continuation", taskId: "task-old", status: "pending" },
            generationEffectKeys: ["old-effect"], generationBatches: [{ id: "batch", projectId: "source", sourceNodeId: generated.id, mode: "batch_image", status: "running", items: [{ id: "item", rowId: "row", nodeId: generated.id, taskId: "task-old", status: "running", retryCount: 0 }], createdAt: "fixture", updatedAt: "fixture" }],
            reusableWorkflow: { definition: { version: 1, nodes: [{ id: "step", title: "步骤", role: "operation", mediaType: "image", operationId: "static-operation" }], edges: [], outputNodeIds: [] }, intent: { clientOperationId: "workflow-old", inputs: {} } },
            workflowSlot: { instanceId: "workflow", nodeId: "step", role: "generation", mediaType: "image", status: "running" },
        };
        Object.assign(generated.metadata, { retryInputHash: "original-retry-hash", retryOutcome: { phase: "failed", regenerate: "confirm", reason: "original-retry-outcome" } });
        const project = canvas();
        project.nodes = [generated, { id: "text-1", type: CanvasNodeType.Text, title: "文本", position: { x: 0, y: 0 }, width: 100, height: 80, metadata: { content: "保留节点内容" } }];
        project.connections = [{ id: "edge-1", fromNodeId: "text-1", toNodeId: "image-1" }];
        project.chatSessions = [{ id: "old-chat", title: "对话", messages: [{ id: "old-message", role: "user", text: "保留对话内容" }], pendingBackendSession: { id: "pending", kind: "cinematic", messageId: "old-message", status: "pending", startedAt: "fixture" }, generationEffectKeys: ["effect"], createdAt: "fixture", updatedAt: "fixture" }];
        project.activeChatId = "old-chat";
        setSource(project);
        const paths: string[] = [];
        let submitted: Record<string, unknown> | undefined;
        apiClient.defaults.adapter = async (config) => {
            paths.push(`${config.method} ${config.url}`);
            expect(config.headers.get("Authorization")).toBe("Bearer fixture-token");
            if (config.method === "get" && config.url === "/team/canvases/source") return reply(config, source);
            if (config.method === "post" && config.url === "/team/canvases") {
                submitted = createdDocument(config);
                return reply(config, { id: submitted.id, revision: 1 });
            }
            if (submitted && config.url === `/team/canvases/${submitted.id}`) return reply(config, serverCopy(submitted));
            throw new Error(`unexpected ${config.url}`);
        };
        const id = await duplicateTeamCanvasProject(session, "source", access);
        expect(saves).toBe(1);
        expect(id).not.toBe("source");
        expect(paths).toEqual(["get /team/canvases/source", "post /team/canvases", `get /team/canvases/${id}`]);
        const copy = submitted as unknown as CanvasProject;
        expect(copy.title).toBe("团队画布 副本");
        expect(copy.connections).toEqual(source.connections);
        expect(copy.nodes[0].metadata).toMatchObject({ content: "/api/team/resources/resource-1/file", storageKey: "resource:resource-1", assetId: "asset-1", status: "success" });
        expect(copy.nodes[1].metadata?.content).toBe("保留节点内容");
        expect(JSON.stringify(copy)).not.toContain("task-old");
        expect(JSON.stringify(copy)).not.toContain("operation-old");
        expect(JSON.stringify(copy)).not.toContain("workflow-old");
        expect(JSON.stringify(copy)).not.toContain("original-retry-hash");
        expect(JSON.stringify(copy)).not.toContain("original-retry-outcome");
        expect(copy.nodes[0].metadata?.reusableWorkflow?.definition.nodes[0].operationId).toBe("static-operation");
        expect(copy.nodes[0].metadata?.workflowSlot?.status).toBeUndefined();
        expect(copy.chatSessions[0].messages[0].text).toBe("保留对话内容");
        expect(copy.chatSessions[0].id).not.toBe("old-chat");
        expect(copy.activeChatId).toBe(copy.chatSessions[0].id);
        expect(copy.chatSessions[0].pendingBackendSession).toBeUndefined();
        expect(source.nodes[0].metadata?.taskId).toBe("task-old");
    });

    test("结果不明先持久记录 ID，只核对同一副本且不得重复提交", async () => {
        let submitted: Record<string, unknown> | undefined;
        let posts = 0;
        let visible = false;
        apiClient.defaults.adapter = async (config) => {
            if (config.url === "/team/canvases/source") return reply(config, source);
            if (config.method === "post") {
                posts += 1;
                submitted = createdDocument(config);
                throw new axios.AxiosError("fixture network failure", "ERR_NETWORK", config);
            }
            if (submitted && config.url === `/team/canvases/${submitted.id}`) {
                if (!visible) return fail(config, 404);
                return reply(config, serverCopy(submitted));
            }
            throw new Error(`unexpected ${config.url}`);
        };
        await expect(duplicateTeamCanvasProject(session, "source", access)).rejects.toThrow("结果未确认");
        const original = submitted!.id;
        expect(posts).toBe(1);
        expect([...data.values()].some((value) => typeof value === "string" && value.includes("teamCanvasCopy") && value.includes(String(original)))).toBe(true);
        expect([...data.values()].some((value) => typeof value === "string" && value.includes("fixture-token"))).toBe(false);
        const previousScope = session.scope;
        endTeamCanvasSession(session);
        session = newSession();
        expect(session.scope).toBe(previousScope);
        visible = true;
        expect(await duplicateTeamCanvasProject(session, "source", access)).toBe(original as string);
        expect(posts).toBe(1);
    });

    test("同 ID 不同快照不能确认副本且不能创建新 ID", async () => {
        let submitted: Record<string, unknown> | undefined;
        let posts = 0;
        apiClient.defaults.adapter = async (config) => {
            if (config.url === "/team/canvases/source") return reply(config, source);
            if (config.method === "post") {
                posts += 1;
                submitted = createdDocument(config);
                throw new axios.AxiosError("fixture network failure", "ERR_NETWORK", config);
            }
            return reply(config, { ...serverCopy(submitted!), nodes: [] });
        };
        await expect(duplicateTeamCanvasProject(session, "source", access)).rejects.toThrow("快照不一致");
        await expect(duplicateTeamCanvasProject(session, "source", access)).rejects.toThrow("快照不一致");
        expect(posts).toBe(1);
    });

    test("成功回执返回错误 ID 不会被当作副本，重试只核对原 ID", async () => {
        let submitted: Record<string, unknown> | undefined;
        let posts = 0;
        apiClient.defaults.adapter = async (config) => {
            if (config.url === "/team/canvases/source") return reply(config, source);
            if (config.method === "post") {
                posts += 1;
                submitted = createdDocument(config);
                return reply(config, { id: "wrong-id", revision: 1 });
            }
            return reply(config, serverCopy(submitted!));
        };
        await expect(duplicateTeamCanvasProject(session, "source", access)).rejects.toThrow("回执无效");
        expect(await duplicateTeamCanvasProject(session, "source", access)).toBe(submitted!.id as string);
        expect(posts).toBe(1);
    });

    test("副本确认后保留恢复记录，交付确认后才允许新复制", async () => {
        const documents = new Map<string, Record<string, unknown>>();
        let posts = 0;
        apiClient.defaults.adapter = async (config) => {
            if (config.url === "/team/canvases/source") return reply(config, source);
            if (config.method === "post") {
                const document = createdDocument(config);
                posts += 1;
                documents.set(document.id as string, document);
                return reply(config, { id: document.id, revision: 1 });
            }
            const id = String(config.url).split("/").at(-1)!;
            return reply(config, serverCopy(documents.get(id)!));
        };
        const first = await duplicateTeamCanvasProject(session, "source", access);
        expect(await duplicateTeamCanvasProject(session, "source", access)).toBe(first);
        expect(posts).toBe(1);
        await expect(acknowledgeTeamCanvasCopy(session, "source", "wrong-id")).rejects.toThrow("不一致");
        await acknowledgeTeamCanvasCopy(session, "source", first);
        const second = await duplicateTeamCanvasProject(session, "source", access);
        expect(second).not.toBe(first);
        expect(posts).toBe(2);
    });

    test("本地意图写入失败不发送创建请求", async () => {
        failIntentWrite = true;
        const paths: string[] = [];
        apiClient.defaults.adapter = async (config) => { paths.push(`${config.method} ${config.url}`); return reply(config, source); };
        await expect(duplicateTeamCanvasProject(session, "source", access)).rejects.toThrow("storage failure");
        expect(paths).toEqual(["get /team/canvases/source"]);
    });

    test("不能安全复制的绘图和隐藏任务引用会阻断写入", async () => {
        let posts = 0;
        apiClient.defaults.adapter = async (config) => { if (config.method === "post") posts += 1; return reply(config, source); };
        const drawing = canvas();
        drawing.nodes[0] = { ...drawing.nodes[0], metadata: { ...drawing.nodes[0].metadata, drawingId: "drawing-old" } };
        setSource(drawing);
        await expect(duplicateTeamCanvasProject(session, "source", access)).rejects.toThrow("无法确认的绘图引用");
        const plugin = canvas();
        plugin.nodes[0] = { ...plugin.nodes[0], metadata: { ...plugin.nodes[0].metadata, pluginData: { job: { taskId: "unknown-task" } } } };
        setSource(plugin);
        await expect(duplicateTeamCanvasProject(session, "source", access)).rejects.toThrow("无法安全复制");
        expect(posts).toBe(0);
    });

    test("可复制已保存的其他团队画布，不读取个人接口", async () => {
        const other = { ...canvas("other"), title: "其他画布" };
        const paths: string[] = [];
        let submitted: Record<string, unknown> | undefined;
        apiClient.defaults.adapter = async (config) => {
            paths.push(`${config.method} ${config.url}`);
            expect(config.headers.get("Authorization")).toBe("Bearer fixture-token");
            if (config.url === "/team/canvases/other") return reply(config, other);
            if (config.method === "post") {
                submitted = createdDocument(config);
                return reply(config, { id: submitted.id, revision: 1 });
            }
            return reply(config, serverCopy(submitted!));
        };
        const id = await duplicateTeamCanvasProject(session, "other", access);
        expect(submitted?.title).toBe("其他画布 副本");
        expect(paths).toEqual(["get /team/canvases/other", "post /team/canvases", `get /team/canvases/${id}`]);
        expect(saves).toBe(1);
    });

    test("其他画布存在未处理的本地提交时不复制", async () => {
        await updateCanvasOperationJournal("other", session.scope, (journal) => ({
            ...journal, inFlight: { operationId: "fixture-operation", expectedRevision: 1, payload: { canvasId: "other", expectedRevision: 1, document: canvas("other") } },
        }));
        let calls = 0;
        apiClient.defaults.adapter = async (config) => { calls += 1; return reply(config, canvas("other")); };
        await expect(duplicateTeamCanvasProject(session, "other", access)).rejects.toThrow("未处理的本地草稿或冲突");
        expect(calls).toBe(0);
    });

    test("并发复制只提交一次并返回相同 ID", async () => {
        const entered = deferred();
        const gate = deferred();
        let submitted: Record<string, unknown> | undefined;
        let posts = 0;
        apiClient.defaults.adapter = async (config) => {
            if (config.url === "/team/canvases/source") return reply(config, source);
            if (config.method === "post") {
                posts += 1;
                submitted = createdDocument(config);
                entered.resolve();
                await gate.promise;
                return reply(config, { id: submitted.id, revision: 1 });
            }
            return reply(config, serverCopy(submitted!));
        };
        const first = duplicateTeamCanvasProject(session, "source", access);
        await entered.promise;
        const second = duplicateTeamCanvasProject(session, "source", access);
        gate.resolve();
        expect(await first).toBe(await second);
        expect(posts).toBe(1);
    });

    test("复制提交期间取消保留原意图并只核对原 ID", async () => {
        const entered = deferred();
        const gate = deferred();
        const controller = new AbortController();
        let submitted: Record<string, unknown> | undefined;
        let posts = 0;
        apiClient.defaults.adapter = async (config) => {
            if (config.url === "/team/canvases/source") return reply(config, source);
            if (config.method === "post") {
                posts += 1;
                submitted = createdDocument(config);
                entered.resolve();
                await gate.promise;
                return reply(config, { id: submitted.id, revision: 1 });
            }
            return reply(config, serverCopy(submitted!));
        };
        const pending = duplicateTeamCanvasProject(session, "source", access, controller.signal);
        await entered.promise;
        controller.abort();
        gate.resolve();
        await expect(pending).rejects.toMatchObject({ name: "AbortError" });
        expect(await duplicateTeamCanvasProject(session, "source", access)).toBe(submitted!.id as string);
        expect(posts).toBe(1);
    });

    test("请求期间切换作用域保留原意图，之后只核对原 ID", async () => {
        const entered = deferred();
        const gate = deferred();
        let submitted: Record<string, unknown> | undefined;
        let posts = 0;
        apiClient.defaults.adapter = async (config) => {
            if (config.url === "/team/canvases/source") return reply(config, source);
            if (config.method === "post") {
                posts += 1;
                submitted = createdDocument(config);
                entered.resolve();
                await gate.promise;
                return reply(config, { id: submitted.id, revision: 1 });
            }
            return reply(config, serverCopy(submitted!));
        };
        const pending = duplicateTeamCanvasProject(session, "source", access);
        await entered.promise;
        setActiveUserScope("other-scope", { persist: false });
        setActiveUserScope(session.scope, { persist: false });
        gate.resolve();
        await expect(pending).rejects.toThrow("作用域已切换");
        expect(await duplicateTeamCanvasProject(session, "source", access)).toBe(submitted!.id as string);
        expect(posts).toBe(1);
    });
});
