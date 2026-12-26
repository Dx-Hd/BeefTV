import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import axios, { type InternalAxiosRequestConfig } from "axios";
import type LocalForage from "localforage";

import { restoreCanvasArchive, type CanvasArchiveRestoreHost } from "@/lib/canvas/canvas-archive-restore";
import { openCanvasArchive } from "@/lib/canvas/canvas-export";
import { installLocalForageStoreFactoryForTests } from "@/lib/localforage-storage";
import { setActiveUserScope } from "@/lib/user-scope";
import { apiClient } from "@/services/api/request";
import { resetCanvasOperationJournalMemory } from "@/services/canvas-operation-journal";
import { resetLocalCanvasBackendSaveState } from "@/services/local-workspace-repository";
import { exportTeamCanvasArchive, type TeamCanvasExportAccess } from "@/services/team-canvas-export";
import { endTeamCanvasSession, startTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import { clearCanvasDocumentBase, recordCanvasDocumentBase, useCanvasStore, type CanvasProject } from "@/stores/canvas/use-canvas-store";
import { CanvasNodeType } from "@/types/canvas";

const previousAdapter = apiClient.defaults.adapter;
const previousWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
const previousNavigator = Object.getOwnPropertyDescriptor(globalThis, "navigator");
let session: TeamCanvasSession;
let projects: CanvasProject[];
let access: TeamCanvasExportAccess;
let live: ReturnType<TeamCanvasExportAccess["readLive"]>;
let data: Map<string, unknown>;
let blockedLock: string | undefined;
let saved: Blob[];
let calls: string[];
let listReads: number;
let currentReads: number;
let changeList: boolean;
let summaryOnly: boolean;
let abortOnDetail: AbortController | undefined;
let changeCurrent: boolean;
let mismatchCurrent: boolean;
let failMedia: boolean;
let switchDuringMedia: boolean;
let asset: Record<string, unknown>;
let assetReads: number;
let failAsset: boolean;
let changeAsset: boolean;
let rawNumber: string | undefined;
let drawingReads: number;
let memberReads: number;
let changedDrawing: boolean;
let changedMember: boolean;
let missingDrawing: boolean;
let missingDrawingResource: boolean;
let drawingRecord: Record<string, unknown>;

function canvas(id: string): CanvasProject {
    return {
        id, revision: 1, title: `画布 ${id}`, createdAt: "2026-01-01T00:00:00Z", updatedAt: "2026-01-01T00:00:00Z",
        nodes: [], connections: [], chatSessions: [], activeChatId: null, backgroundMode: "grid", showImageInfo: false,
        viewport: { x: 0, y: 0, k: 1 }, directorScenes: [],
    };
}

function reply(config: InternalAxiosRequestConfig, value: unknown) {
    return { config, status: 200, statusText: "OK", headers: {}, data: JSON.stringify({ code: 0, msg: "ok", data: value }) };
}

function fail(config: InternalAxiosRequestConfig, status = 404): never {
    throw new axios.AxiosError("fixture failure", "ERR_BAD_REQUEST", config, undefined, { config, status, statusText: "Error", headers: {}, data: { code: status, msg: "fixture failure" } });
}

function useRole(role: "editor" | "viewer") {
    if (session) endTeamCanvasSession(session);
    session = startTeamCanvasSession({ session: "fixture-private-token", member: { id: "member", teamId: "team", login: "fixture", displayName: "Fixture", role, active: true } }, "current");
    setActiveUserScope(session.scope, { persist: false });
    useCanvasStore.setState({ projects: [projects[0]] });
    recordCanvasDocumentBase(projects[0], session.scope);
    live = { nodes: projects[0].nodes, connections: projects[0].connections, chatSessions: projects[0].chatSessions, activeChatId: projects[0].activeChatId };
}

beforeEach(() => {
    data = new Map();
    saved = [];
    calls = [];
    listReads = 0;
    currentReads = 0;
    changeList = false;
    summaryOnly = false;
    abortOnDetail = undefined;
    changeCurrent = false;
    mismatchCurrent = false;
    failMedia = false;
    switchDuringMedia = false;
    blockedLock = undefined;
    assetReads = 0;
    failAsset = false;
    changeAsset = false;
    rawNumber = undefined;
    drawingReads = 0;
    memberReads = 0;
    changedDrawing = false;
    changedMember = false;
    missingDrawing = false;
    missingDrawingResource = false;
    drawingRecord = {
        drawingId: "sketch", engine: "excalidraw", revision: 3, shapeCount: 2, pageCount: 1,
        snapshot: { elements: [{ id: "shape", type: "rectangle" }, { id: "picture", type: "image", fileId: "embedded" }], files: { embedded: { id: "embedded", mimeType: "image/png", dataURL: "data:image/png;base64,YWJj" } } },
        previewResourceId: "preview", render: { resourceId: "render", pageId: "page", width: 8, height: 9, mimeType: "image/png", background: "white", storageKey: "resource:render" },
        createdAt: "2026-01-01T00:00:00Z", updatedAt: "2026-01-01T00:00:00Z",
    };
    const windowObject: Record<string, unknown> = { location: { href: "http://127.0.0.1:4318/team.html", origin: "http://127.0.0.1:4318", search: "" }, localStorage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined } };
    windowObject.parent = windowObject;
    Object.defineProperty(globalThis, "window", { configurable: true, writable: true, value: windowObject });
    Object.defineProperty(globalThis, "navigator", { configurable: true, writable: true, value: { locks: { request: async (name: string, _options: unknown, run: (lock: unknown) => Promise<unknown>) => run(name === blockedLock ? null : { name }) } } });
    installLocalForageStoreFactoryForTests((name) => ({
        ready: async () => undefined,
        getItem: async (key: string) => data.get(`${name}\0${key}`) ?? null,
        setItem: async (key: string, value: unknown) => { data.set(`${name}\0${key}`, value); return value; },
        removeItem: async (key: string) => { data.delete(`${name}\0${key}`); },
        keys: async () => [], length: async () => 0, iterate: async () => undefined,
    }) as unknown as LocalForage);
    resetLocalCanvasBackendSaveState();
    resetCanvasOperationJournalMemory();
    projects = [canvas("current"), ...Array.from({ length: 55 }, (_, index) => canvas(`other-${index}`))];
    projects[0].nodes = [{ id: "image", type: CanvasNodeType.Image, title: "图", position: { x: 0, y: 0 }, width: 100, height: 100, metadata: { storageKey: "resource:media", content: "/api/team/resources/media/file", assetId: "asset-1", status: "success" } }];
    asset = { id: "asset-1", kind: "image", title: "团队素材", teamRevision: "a".repeat(64), data: { storageKey: "resource:media", description: "素材文档" } };
    useRole("editor");
    access = { readLive: () => live, assertTransactionIdle: () => undefined };
    apiClient.defaults.adapter = async (config) => {
        calls.push(`${config.method} ${config.url}`);
        expect(config.headers.get("Authorization")).toBe("Bearer fixture-private-token");
        expect(config.method).toBe("get");
        if (config.url === "/team/canvases") {
            listReads++;
            const value = structuredClone(projects);
            if (changeList && listReads > 1) value[1].revision = 2;
            if (summaryOnly) return reply(config, value.map(({ id, title, revision }) => ({ id, title, revision, nodes: [] })));
            if (rawNumber) {
                (value[1] as unknown as Record<string, unknown>).numberProbe = "number-placeholder";
                return { ...reply(config, value), data: JSON.stringify({ code: 0, msg: "ok", data: value }).replace('"number-placeholder"', rawNumber) };
            }
            return reply(config, value);
        }
        if (config.url === "/team/canvases/current") {
            currentReads++;
            abortOnDetail?.abort();
            const value = structuredClone(projects[0]);
            if (changeCurrent && currentReads > 1) value.revision = 2;
            if (mismatchCurrent) value.id = "other-0";
            if (rawNumber) {
                (value as unknown as Record<string, unknown>).numberProbe = "number-placeholder";
                return { ...reply(config, value), data: JSON.stringify({ code: 0, msg: "ok", data: value }).replace('"number-placeholder"', rawNumber) };
            }
            return reply(config, value);
        }
        if (summaryOnly && config.url?.startsWith("/team/canvases/other-")) {
            const id = config.url.slice("/team/canvases/".length);
            return reply(config, projects.find((item) => item.id === id));
        }
        if (config.url === "/team/me") {
            memberReads++;
            return reply(config, { ...session.auth.member, active: !(changedMember && memberReads > 1) });
        }
        if (config.url === "/team/canvases/current/drawings/sketch") {
            drawingReads++;
            if (missingDrawing) return fail(config);
            const value = structuredClone(drawingRecord);
            if (changedDrawing && drawingReads > 1) value.revision = 4;
            return reply(config, { drawing: value });
        }
        if (config.url === "/team/resources/preview" || config.url === "/team/resources/render") {
            const id = config.url.endsWith("/preview") ? "preview" : "render";
            const size = id === "preview" ? 7 : 6;
            return reply(config, { id, kind: "image", status: "ready", mimeType: "image/png", size, width: 8, height: 9, durationMs: 0, createdAt: "fixture" });
        }
        if (config.url === "/team/resources/preview/file" || config.url === "/team/resources/render/file") {
            if (missingDrawingResource) return fail(config);
            return { config, status: 200, statusText: "OK", headers: {}, data: new Blob([config.url.includes("preview") ? "preview" : "render"], { type: "image/png" }) };
        }
        if (config.url === "/team/assets/asset-1") {
            assetReads++;
            if (failAsset) return fail(config);
            const value = structuredClone(asset);
            if (changeAsset && assetReads > 1) value.teamRevision = "b".repeat(64);
            return reply(config, value);
        }
        if (config.url === "/team/resources/media") return reply(config, { id: "media", kind: "image", status: "ready", mimeType: "image/png", size: 4, width: 1, height: 1, durationMs: 0, createdAt: "fixture" });
        if (config.url === "/team/resources/media/file") {
            if (failMedia) return fail(config);
            if (switchDuringMedia) setActiveUserScope("other", { persist: false });
            return { config, status: 200, statusText: "OK", headers: {}, data: new Blob(["data"], { type: "image/png" }) };
        }
        throw new Error(`unexpected request ${config.url}`);
    };
});

afterEach(() => {
    endTeamCanvasSession(session);
    clearCanvasDocumentBase("current", session.scope);
    resetLocalCanvasBackendSaveState();
    resetCanvasOperationJournalMemory();
    apiClient.defaults.adapter = previousAdapter;
    setActiveUserScope("guest", { persist: false });
    installLocalForageStoreFactoryForTests();
    if (previousWindow) Object.defineProperty(globalThis, "window", previousWindow); else Reflect.deleteProperty(globalThis, "window");
    if (previousNavigator) Object.defineProperty(globalThis, "navigator", previousNavigator); else Reflect.deleteProperty(globalThis, "navigator");
});

function runExport(scope?: "all" | "current") {
    return exportTeamCanvasArchive(session, access, { scope, saveNewFile: async (_name, blob, check) => { check(); saved.push(blob); return "saved"; } });
}

function addDrawing() {
    projects[0].nodes.push({ id: "drawing", type: CanvasNodeType.Drawing, title: "手稿", position: { x: 0, y: 0 }, width: 100, height: 100, metadata: { drawingId: "sketch", drawingRevision: 3, drawingEngine: "excalidraw", drawingShapeCount: 2, drawingPageCount: 1 } });
}

describe("团队画板导出", () => {
    test("缺少可确认绘图空闲状态时仍阻断", async () => {
        addDrawing();
        await expect(runExport("current")).rejects.toThrow("无法确认绘图编辑状态");
        expect(calls.some((call) => call.includes("/drawings/"))).toBe(false);
        expect(saved).toHaveLength(0);
    });

    test("全部导出遇到其他画布的绘图时不会借用当前画布的锁", async () => {
        projects[1].nodes = [{ id: "other-drawing", type: CanvasNodeType.Drawing, title: "其他画板", position: { x: 0, y: 0 }, width: 100, height: 100, metadata: { drawingId: "other-sketch", drawingRevision: 1 } }];
        const guarded: string[] = [];
        access.assertDrawingIdle = (id) => { guarded.push(id); };
        await expect(runExport()).rejects.toThrow("其他画布的绘图状态无法确认");
        expect(guarded).toEqual([]);
        expect(calls.some((call) => call.includes("/drawings/"))).toBe(false);
        expect(saved).toHaveLength(0);
    });

    test("绘图锁在处理期间失效时不会保存", async () => {
        addDrawing();
        const guarded: string[] = [];
        access.assertDrawingIdle = (id) => { guarded.push(id); if (guarded.length > 4) throw new Error("绘图导出锁已释放"); };
        await expect(runExport("current")).rejects.toThrow("绘图导出锁已释放");
        expect(guarded.every((id) => id === "current")).toBe(true);
        expect(saved).toHaveLength(0);
    });

    test("保存 v4 绘图快照、预览和渲染，并复核成员及版本", async () => {
        addDrawing();
        let checks = 0;
        access.assertDrawingIdle = () => { checks++; };
        expect(await runExport("current")).toBe("saved");
        expect(memberReads).toBe(2);
        expect(drawingReads).toBe(2);
        expect(checks).toBeGreaterThan(1);
        const archive = await openCanvasArchive(saved[0]);
        const drawing = archive.data.projects[0].drawingDocuments?.[0];
        expect(drawing?.snapshot).toEqual(drawingRecord.snapshot);
        expect(drawing?.drawingId).toBe("sketch");
        expect(await archive.files.get(drawing!.previewPath!)?.text()).toBe("preview");
        expect(await archive.files.get(drawing!.generationRender!.path)?.text()).toBe("render");
        expect(drawing?.generationRender).toMatchObject({ pageId: "page", width: 8, height: 9, mimeType: "image/png", background: "white" });
        expect(calls.every((path) => path.startsWith("get /team/"))).toBe(true);
    });

    test("现有 v4 导入器能恢复画板快照、预览、渲染与画布媒体", async () => {
        addDrawing();
        access.assertDrawingIdle = () => undefined;
        const source = structuredClone(projects[0]);
        expect(await runExport("current")).toBe("saved");
        const restoredMedia: string[] = [];
        let restoredProject: Partial<CanvasProject> = {};
        let restoredDrawing: { snapshot: unknown; preview?: string; render?: string; pageId?: string; width?: number; height?: number } | undefined;
        const host: Partial<CanvasArchiveRestoreHost> = {
            usesCanonicalBackend: true,
            importProject: (project) => { restoredProject = project; return "imported-canvas"; },
            updateProject: (_id, patch) => { restoredProject = { ...restoredProject, ...patch }; },
            persistProject: async () => undefined,
            uploadMedia: async (blob) => { restoredMedia.push(await blob.text()); return { storageKey: "resource:restored", url: "/api/resources/restored/file", resourceId: "restored" }; },
            bindMediaAsset: async () => "restored-asset",
            saveDrawing: async (_projectId, drawingId, _engine, snapshot, _previous, preview, render) => {
                restoredDrawing = { snapshot, preview: await preview?.text(), render: await render?.blob.text(), pageId: render?.pageId, width: render?.width, height: render?.height };
                return { version: 2, engine: "excalidraw", snapshot, revision: 1, updatedAt: "fixture", shapeCount: 2, pageCount: 1 };
            },
            loadDrawing: async (_projectId, drawingId) => ({ drawingId, revision: 1, snapshot: restoredDrawing?.snapshot, previewResourceId: "restored-preview", renderResourceId: "restored-render" }),
        };
        expect((await restoreCanvasArchive(saved[0], host)).projectIds).toEqual(["imported-canvas"]);
        expect(restoredMedia).toEqual(["data"]);
        expect(restoredDrawing).toEqual({ snapshot: drawingRecord.snapshot, preview: "preview", render: "render", pageId: "page", width: 8, height: 9 });
        expect(restoredProject.nodes?.find((node) => node.type === CanvasNodeType.Drawing)?.metadata).toMatchObject({ drawingId: "sketch", drawingRevision: 1, drawingEngine: "excalidraw", drawingShapeCount: 2, drawingPageCount: 1 });
        expect(projects[0]).toEqual(source);
    });

    test("查看成员只读导出画板并检查原编辑者草稿", async () => {
        addDrawing();
        useRole("viewer");
        access.assertDrawingIdle = () => undefined;
        const editorScope = session.scope.replace(/:viewer$/, ":editor");
        const key = `drawing_documents\0${editorScope}:current:sketch`;
        data.set(key, { version: 3, draft: { generation: 1 } });
        await expect(runExport("current")).rejects.toThrow("未保存的本地草稿");
        data.delete(key);
        expect(await runExport("current")).toBe("saved");
        expect(calls.every((path) => path.startsWith("get /team/"))).toBe(true);
    });

    test("未决绘图草稿、旧版缓存和正在编辑均不保存", async () => {
        addDrawing();
        access.assertDrawingIdle = () => undefined;
        const key = `drawing_documents\0${session.scope}:current:sketch`;
        for (const value of [{ version: 3, draft: { generation: 1 } }, { version: 3, removedGeneration: 1 }, { version: 2, snapshot: {} }]) {
            data.set(key, value);
            await expect(runExport("current")).rejects.toThrow("画板");
        }
        data.delete(key);
        access.assertDrawingIdle = () => { throw new Error("绘图尚未保存"); };
        await expect(runExport("current")).rejects.toThrow("绘图尚未保存");
        expect(saved).toHaveLength(0);
    });

    test("第二成员修改画板、成员身份变化或画板和资源缺失均不保存", async () => {
        addDrawing();
        access.assertDrawingIdle = () => undefined;
        changedDrawing = true;
        await expect(runExport("current")).rejects.toThrow("画板版本已变化");
        changedDrawing = false;
        drawingReads = memberReads = 0;
        changedMember = true;
        await expect(runExport("current")).rejects.toThrow("成员身份已变化");
        changedMember = false;
        missingDrawing = true;
        await expect(runExport("current")).rejects.toThrow();
        missingDrawing = false;
        missingDrawingResource = true;
        await expect(runExport("current")).rejects.toThrow();
        expect(saved).toHaveLength(0);
    });

    test("画板嵌入图片缺失或无法恢复的渲染信息不保存", async () => {
        addDrawing();
        access.assertDrawingIdle = () => undefined;
        const snapshot = drawingRecord.snapshot;
        drawingRecord.snapshot = { elements: [{ id: "picture", type: "image", fileId: "missing" }], files: {} };
        await expect(runExport("current")).rejects.toThrow("缺少嵌入图片");
        drawingRecord.snapshot = snapshot;
        drawingRecord.render = { resourceId: "render", pageId: "", width: 8, height: 9, mimeType: "image/png", background: "white" };
        await expect(runExport("current")).rejects.toThrow("渲染信息不完整");
        expect(saved).toHaveLength(0);
    });

    test("非空画板缺少预览或生成图时不保存", async () => {
        addDrawing();
        access.assertDrawingIdle = () => undefined;
        const preview = drawingRecord.previewResourceId;
        const render = drawingRecord.render;
        drawingRecord.previewResourceId = undefined;
        await expect(runExport("current")).rejects.toThrow("画板缺少预览或生成图");
        drawingRecord.previewResourceId = preview;
        drawingRecord.render = undefined;
        await expect(runExport("current")).rejects.toThrow("画板缺少预览或生成图");
        drawingRecord.render = render;
        expect(saved).toHaveLength(0);
    });

    test("画板摘要不一致或嵌入图片未就绪时不保存", async () => {
        addDrawing();
        access.assertDrawingIdle = () => undefined;
        const metadata = projects[0].nodes.find((node) => node.type === CanvasNodeType.Drawing)!.metadata!;
        metadata.drawingShapeCount = 1;
        await expect(runExport("current")).rejects.toThrow("画板摘要与保存内容不一致");
        metadata.drawingShapeCount = 2;
        const original = drawingRecord.snapshot as { elements: Record<string, unknown>[]; files: Record<string, unknown> };
        drawingRecord.snapshot = { ...original, elements: [original.elements[0]] };
        await expect(runExport("current")).rejects.toThrow("画板摘要与快照不一致");
        for (const status of ["pending", "error"]) {
            drawingRecord.snapshot = { ...original, elements: [original.elements[0], { ...original.elements[1], status }] };
            await expect(runExport("current")).rejects.toThrow("画板图片尚未就绪");
        }
        expect(saved).toHaveLength(0);
    });
});

describe("团队当前画布导出", () => {
    test("只读取当前已保存画布并保留关联素材，不读取无关草稿", async () => {
        projects[1].nodes = [{ id: "drawing", type: CanvasNodeType.Drawing, title: "其他画板", position: { x: 0, y: 0 }, width: 100, height: 100, metadata: { drawingId: "other-drawing" } }];
        data.set(`app_state\0infinite-canvas:canvas_store:user:${session.scope}`, JSON.stringify({ state: { projects: [projects[0], projects[1]] } }));
        data.set(`app_state\0canvas-document-journal:other-0:user:${session.scope}`, JSON.stringify({ userScope: session.scope, canvasId: "other-0", inFlight: { operationId: "unrelated" } }));
        blockedLock = "team-canvas-draft:team:member:other-0";
        expect(await runExport("current")).toBe("saved");
        expect(currentReads).toBe(2);
        expect(listReads).toBe(0);
        expect(calls.every((path) => path.startsWith("get /team/"))).toBe(true);
        const archive = await openCanvasArchive(saved[0]);
        expect(archive.data.projects.map((item) => item.project.id)).toEqual(["current"]);
        const current = archive.data.projects[0];
        expect(current.project.nodes[0].metadata?.assetId).toBe("asset-1");
        expect(current.files[0].storageKey).toBe("resource:media");
        expect(await archive.files.get(current.files[0].path)?.text()).toBe("data");
        const sidecar = JSON.parse(await archive.files.get("team-assets.json")!.text());
        expect(sidecar.assets[0].document).toEqual(asset);
    });

    test("素材封面使用独立资源时一并导出", async () => {
        asset.coverUrl = "/api/team/resources/preview/file";
        expect(await runExport("current")).toBe("saved");
        const archive = await openCanvasArchive(saved[0]);
        const sidecar = JSON.parse(await archive.files.get("team-assets.json")!.text());
        const cover = sidecar.assets[0].files.find((file: { storageKey: string }) => file.storageKey === "resource:preview");
        expect(cover).toBeDefined();
        expect(await archive.files.get(cover.path)?.text()).toBe("preview");
        expect(sidecar.assets[0].document.coverUrl).toBe(asset.coverUrl);
        expect(calls).toContain("get /team/resources/preview/file");
    });

    test("查看成员也需获得当前画布草稿锁且不写入", async () => {
        useRole("viewer");
        blockedLock = "team-canvas-draft:team:member:current";
        await expect(runExport("current")).rejects.toThrow("其他标签页");
        expect(saved).toHaveLength(0);
        blockedLock = undefined;
        expect(await runExport("current")).toBe("saved");
        expect(calls.every((path) => path.startsWith("get /team/"))).toBe(true);
    });

    test("当前画布草稿、素材读取失败和不安全内容均不保存", async () => {
        live = { ...live, nodes: [{ ...live.nodes[0], title: "未保存" }] };
        await expect(runExport("current")).rejects.toThrow("未保存");
        live = { ...live, nodes: projects[0].nodes };
        data.set("app_state\0team-canvas-draft:team:member:current", { title: "draft" });
        await expect(runExport("current")).rejects.toThrow("旧版草稿");
        data.delete("app_state\0team-canvas-draft:team:member:current");
        failMedia = true;
        await expect(runExport("current")).rejects.toThrow();
        failMedia = false;
        (projects[0] as unknown as Record<string, unknown>).modelConfig = { apiKey: "secret" };
        await expect(runExport("current")).rejects.toThrow("私密配置");
        expect(saved).toHaveLength(0);
    });

    test("当前画布回执不匹配、版本改变或数字精度损失时不保存", async () => {
        mismatchCurrent = true;
        await expect(runExport("current")).rejects.toThrow("回执不匹配");
        mismatchCurrent = false;
        currentReads = 0;
        changeCurrent = true;
        await expect(runExport("current")).rejects.toThrow("已变化");
        changeCurrent = false;
        rawNumber = "9007199254740993";
        await expect(runExport("current")).rejects.toThrow("精确");
        expect(saved).toHaveLength(0);
    });

    test("当前画布关联素材变动或未知范围均不保存", async () => {
        changeAsset = true;
        await expect(runExport("current")).rejects.toThrow("团队素材已变化");
        calls = [];
        await expect(exportTeamCanvasArchive(session, access, { scope: "invalid" as "current" })).rejects.toThrow("导出范围无效");
        expect(calls).toHaveLength(0);
        expect(saved).toHaveLength(0);
    });

    test("当前画布保存前中断或切换事务均不保存", async () => {
        const controller = new AbortController();
        await expect(exportTeamCanvasArchive(session, access, { scope: "current", signal: controller.signal, onProgress: ({ phase }) => { if (phase === "saving") controller.abort(); }, saveNewFile: async (_name, blob) => { saved.push(blob); return "saved"; } })).rejects.toThrow();
        access.assertTransactionIdle = () => { throw new Error("正在切换画布"); };
        await expect(runExport("current")).rejects.toThrow("正在切换画布");
        expect(saved).toHaveLength(0);
    });
});

describe("团队完整画布导出", () => {
    test("摘要列表在导出和保存复核时分别读取每份完整文档", async () => {
        summaryOnly = true;
        projects.length = 2;
        expect(await runExport()).toBe("saved");
        expect(currentReads).toBe(2);
        expect(calls.filter((call) => call === "get /team/canvases/other-0")).toHaveLength(2);
        const archive = await openCanvasArchive(saved[0]);
        expect(archive.data.projects[0].project.nodes[0].metadata?.assetId).toBe("asset-1");
    });

    test("摘要和详情身份或版本不一致时终止导出", async () => {
        summaryOnly = true;
        projects.length = 2;
        mismatchCurrent = true;
        await expect(runExport()).rejects.toThrow("团队画布已变化");
        mismatchCurrent = false;
        changeList = true;
        await expect(runExport()).rejects.toThrow("团队画布已变化");
        expect(saved).toHaveLength(0);
    });

    test("读取详情时取消会停止后续画布请求", async () => {
        summaryOnly = true;
        abortOnDetail = new AbortController();
        await expect(exportTeamCanvasArchive(session, access, { signal: abortOnDetail.signal })).rejects.toThrow();
        expect(currentReads).toBe(1);
        expect(calls).not.toContain("get /team/canvases/other-0");
    });

    test("读取全部真实列表，保留 v4 画布、团队资源身份和素材文档", async () => {
        expect(await runExport()).toBe("saved");
        expect(listReads).toBe(2);
        expect(currentReads).toBe(0);
        expect(calls.every((path) => path.startsWith("get /team/"))).toBe(true);
        const archive = await openCanvasArchive(saved[0]);
        expect(archive.data.projects).toHaveLength(56);
        const current = archive.data.projects.find((item) => item.project.id === "current")!;
        expect(current.project.nodes[0].metadata?.assetId).toBe("asset-1");
        expect(current.files[0].storageKey).toBe("resource:media");
        expect(await archive.files.get(current.files[0].path)?.text()).toBe("data");
        const sidecar = JSON.parse(await archive.files.get("team-assets.json")!.text());
        expect(sidecar.assets[0].document).toEqual(asset);
        expect(sidecar.assets[0].files[0].storageKey).toBe("resource:media");
        expect(await archive.files.get(sidecar.assets[0].files[0].path)?.text()).toBe("data");
        const contents = await archive.files.get("projects.json")!.text() + await archive.files.get("team-assets.json")!.text();
        expect(contents).not.toContain("fixture-private-token");
    });

    test("viewer 只读取团队数据且允许导出", async () => {
        useRole("viewer");
        expect(await runExport()).toBe("saved");
        expect(saved).toHaveLength(1);
        expect(calls.every((path) => path.startsWith("get /team/"))).toBe(true);
    });

    test("媒体缺失、画板、敏感配置和超出精度的数字都不保存", async () => {
        failMedia = true;
        await expect(runExport()).rejects.toThrow();
        failMedia = false;
        projects[1].nodes = [{ id: "drawing", type: CanvasNodeType.Drawing, title: "画板", position: { x: 0, y: 0 }, width: 100, height: 100, metadata: { drawingId: "local-drawing" } }];
        await expect(runExport()).rejects.toThrow("其他画布的绘图状态无法确认");
        projects[1].nodes = [];
        (projects[1] as unknown as Record<string, unknown>).modelConfig = { apiKey: "secret" };
        await expect(runExport()).rejects.toThrow("私密配置");
        delete (projects[1] as unknown as Record<string, unknown>).modelConfig;
        (projects[1] as unknown as Record<string, unknown>).privateUrl = "/api/team/resources/media/file?token=hidden";
        await expect(runExport()).rejects.toThrow("私密凭据");
        delete (projects[1] as unknown as Record<string, unknown>).privateUrl;
        (projects[1] as unknown as Record<string, unknown>).large = 9007199254740992;
        await expect(runExport()).rejects.toThrow("精确");
        expect(saved).toHaveLength(0);
    });

    test("列表变化、切换和并发标签编辑都不保存", async () => {
        changeList = true;
        await expect(runExport()).rejects.toThrow("已变化");
        changeList = false;
        blockedLock = "team-canvas-draft:team:member:other-2";
        await expect(runExport()).rejects.toThrow("其他标签页");
        blockedLock = undefined;
        switchDuringMedia = true;
        await expect(runExport()).rejects.toThrow();
        expect(saved).toHaveLength(0);
    });

    test("未保存的实时编辑、旧草稿和持久提交日志都阻止导出", async () => {
        live = { ...live, nodes: [{ ...live.nodes[0], title: "未保存" }] };
        await expect(runExport()).rejects.toThrow("未保存");
        live = { ...live, nodes: projects[0].nodes };
        data.set("app_state\0team-canvas-draft:team:member:other-3", { title: "draft" });
        await expect(runExport()).rejects.toThrow("旧版草稿");
        data.delete("app_state\0team-canvas-draft:team:member:other-3");
        const journal = { userScope: session.scope, canvasId: "other-4", confirmedRevision: 1, confirmedSnapshot: null, inFlight: { operationId: "pending" }, pendingProjection: null };
        data.set(`app_state\0canvas-document-journal:other-4:user:${session.scope}`, JSON.stringify(journal));
        await expect(runExport()).rejects.toThrow("未决提交");
        expect(saved).toHaveLength(0);
    });

    test("团队素材缺失或修改不会生成备份", async () => {
        failAsset = true;
        await expect(runExport()).rejects.toThrow();
        failAsset = false;
        changeAsset = true;
        assetReads = 0;
        await expect(runExport()).rejects.toThrow("团队素材已变化");
        expect(saved).toHaveLength(0);
    });

    test("读取原始 JSON 时拒绝会被舍入的大整数和高精度小数", async () => {
        rawNumber = "9007199254740993";
        await expect(runExport()).rejects.toThrow("精确");
        rawNumber = "9007199254740991.1";
        await expect(runExport()).rejects.toThrow("精确");
        rawNumber = "0.123456789012345678901";
        await expect(runExport()).rejects.toThrow("精确");
        expect(saved).toHaveLength(0);
    });

    test("查看者也会检查同一成员的旧编辑草稿", async () => {
        useRole("viewer");
        const editorScope = session.scope.replace(/:viewer$/, ":editor");
        const journal = { userScope: editorScope, canvasId: "other-4", confirmedRevision: 1, confirmedSnapshot: null, inFlight: { operationId: "pending" }, pendingProjection: null };
        data.set(`app_state\0canvas-document-journal:other-4:user:${editorScope}`, JSON.stringify(journal));
        await expect(runExport()).rejects.toThrow("未决提交");
        expect(saved).toHaveLength(0);
    });

    test("保存前切换团队或中断不会调用保存", async () => {
        await expect(exportTeamCanvasArchive(session, access, { onProgress: ({ phase }) => { if (phase === "saving") setActiveUserScope("other", { persist: false }); }, saveNewFile: async (_name, blob) => { saved.push(blob); return "saved"; } })).rejects.toThrow();
        expect(saved).toHaveLength(0);
        setActiveUserScope(session.scope, { persist: false });
        const controller = new AbortController();
        await expect(exportTeamCanvasArchive(session, access, { signal: controller.signal, onProgress: ({ phase }) => { if (phase === "saving") controller.abort(); }, saveNewFile: async (_name, blob) => { saved.push(blob); return "saved"; } })).rejects.toThrow();
        expect(saved).toHaveLength(0);
    });

    test("桌面使用现有保存入口并正确传递取消", async () => {
        const bridge: Array<[string, string]> = [];
        Object.assign(window.location, { protocol: "wails:" });
        Object.assign(window, { go: { main: { DesktopApp: { SaveOwnedArtifact: async (name: string, bytes: string) => { bridge.push([name, bytes]); return false; } } } } });
        expect(await exportTeamCanvasArchive(session, access)).toBe("cancelled");
        expect(bridge).toHaveLength(1);
        expect(bridge[0][0]).toMatch(/\.zip$/);
        expect(atob(bridge[0][1]).slice(0, 4)).toBe("PK\x03\x04");
    });

    test("桌面准备字节期间中断不会调用保存入口", async () => {
        let reached!: () => void;
        const started = new Promise<void>((resolve) => { reached = resolve; });
        let resume!: () => void;
        const waiting = new Promise<void>((resolve) => { resume = resolve; });
        let bridgeCalls = 0;
        Object.assign(window.location, { protocol: "wails:" });
        Object.assign(window, { go: { main: { DesktopApp: { SaveOwnedArtifact: async () => { bridgeCalls++; return true; } } } } });
        const original = Blob.prototype.arrayBuffer;
        Blob.prototype.arrayBuffer = async function () {
            if (this.type === "application/zip") { reached(); await waiting; }
            return original.call(this);
        };
        try {
            const controller = new AbortController();
            const result = exportTeamCanvasArchive(session, access, { signal: controller.signal });
            await started;
            controller.abort();
            resume();
            await expect(result).rejects.toThrow();
            expect(bridgeCalls).toBe(0);
        } finally {
            Blob.prototype.arrayBuffer = original;
        }
    });

    test("切换事务处于进行中时不发起读取", async () => {
        access.assertTransactionIdle = () => { throw new Error("正在切换画布"); };
        await expect(runExport()).rejects.toThrow("正在切换画布");
        expect(calls).toHaveLength(0);
        expect(saved).toHaveLength(0);
    });
});
