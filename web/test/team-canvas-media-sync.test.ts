import { afterEach, beforeEach, expect, test } from "bun:test";
import axios, { type InternalAxiosRequestConfig } from "axios";
import type LocalForage from "localforage";

import { APP_STATE_STORE_NAME, installLocalForageStoreFactoryForTests } from "@/lib/localforage-storage";
import { scopedStorageKey, setActiveUserScope } from "@/lib/user-scope";
import { apiClient } from "@/services/api/request";
import { peekCanvasOperationJournal, resetCanvasOperationJournalMemory, setCanvasJournalStorageDelay, updateCanvasOperationJournal } from "@/services/canvas-operation-journal";
import { assertCanvasSaveOwner, captureCanvasSaveOwner } from "@/services/canvas-backend-save-owner";
import { canvasBackendSubmitPaused, clearCanvasBackendSaveProgress } from "@/services/canvas-revision-conflict";
import { flushLocalCanvasBackendSaves, hasUnconfirmedCanvasEdits, openLocalCanvasProjectFromBackend, refreshLocalCanvasProjectIfChanged, resetLocalCanvasBackendSaveState, scheduleLocalCanvasBackendSync, syncLocalCanvasProjectToBackend } from "@/services/local-workspace-repository";
import { syncLocalCanvasSnapshot } from "@/services/local-workspace-sync";
import { normalizeTeamCanvasProject } from "@/services/team-canvas-document";
import { ensureCanvasNodeAsset } from "@/services/project-asset-sync";
import { persistTeamCanvasAsset, prepareTeamCanvasImageAsset } from "@/services/team-canvas-asset";
import { endTeamCanvasSession, getTeamCanvasSession, startTeamCanvasSession } from "@/services/team-canvas-session";
import { canvasDocumentBase, clearCanvasExternalRevisionConflict, useCanvasStore, type CanvasProject } from "@/stores/canvas/use-canvas-store";
import { ASSET_STORE_DRAFTS_KEY, flushAssetStorePersistence, peekAssetStoreDraft, recordAssetStoreDraft, unloadAssetStoreDraftsForTests, useAssetStore, type Asset, type ImageAsset } from "@/stores/use-asset-store";
import { CanvasNodeType, type CanvasNodeData } from "@/types/canvas";
import { syncTeamGenerationCanvas } from "@/pages/canvas/team-canvas-generation-executor";

const previousAdapter = apiClient.defaults.adapter;
const stableUrl = "/api/team/resources/image-a/file";
let remote: CanvasProject;
let puts: CanvasProject[];
let current: ReturnType<typeof startTeamCanvasSession>;

function node(content: string): CanvasNodeData {
    return { id: "image", type: CanvasNodeType.Image, title: "Image", position: { x: 0, y: 0 }, width: 320, height: 240, metadata: { content, storageKey: "resource:image-a", assetId: "asset-a", status: "success" } };
}
function project(content: string, revision = 1): CanvasProject {
    return { id: "canvas-a", title: "Canvas", createdAt: "fixture", updatedAt: "fixture", revision, nodes: [node(content)], connections: [], chatSessions: [], activeChatId: null, backgroundMode: "grid", showImageInfo: false, viewport: { x: 0, y: 0, k: 1 }, directorScenes: [] };
}
function teamSession() {
    return startTeamCanvasSession({ session: "fixture-session", member: { id: "member", teamId: "team", login: "fixture", displayName: "Fixture", role: "editor", active: true } }, "canvas-a");
}
function imageAsset(storageKey = "resource:image-a"): ImageAsset {
    return { id: "asset-a", kind: "image", title: "Image", coverUrl: "blob:preview", tags: [], createdAt: "fixture", updatedAt: "fixture", data: { dataUrl: "blob:preview", storageKey, width: 1, height: 1, bytes: 1, mimeType: "image/png" } };
}
function imageResource(id = "image-a") {
    return { id, kind: "image", status: "ready", mimeType: "image/png", size: 1, width: 1, height: 1, durationMs: 0, createdAt: "fixture" };
}
function response(config: InternalAxiosRequestConfig, data: unknown) {
    return { config, status: 200, statusText: "OK", headers: {}, data: { code: 0, data, msg: "ok" } };
}
function fail(config: InternalAxiosRequestConfig, status: number, msg: string): never {
    throw new axios.AxiosError(msg, "ERR_BAD_REQUEST", config, undefined, { config, data: { code: status, msg }, status, statusText: "Error", headers: {} });
}

beforeEach(() => {
    resetLocalCanvasBackendSaveState();
    resetCanvasOperationJournalMemory();
    current = teamSession();
    setActiveUserScope(current.scope, { persist: false });
    unloadAssetStoreDraftsForTests();
    useAssetStore.setState({ assets: [] });
    useCanvasStore.setState({ projects: [] });
    remote = project("", 1);
    puts = [];
    apiClient.defaults.adapter = async (config) => {
        expect(config.headers.get("Authorization")).toBe("Bearer fixture-session");
        if (config.url !== "/team/canvases/canvas-a") throw new Error(`unexpected fixture request ${config.url}`);
        if (config.method === "get") return response(config, structuredClone(remote));
        if (config.method === "put") {
            const body = typeof config.data === "string" ? JSON.parse(config.data) : config.data;
            expect(body.revision).toBe(remote.revision);
            remote = { ...remote, ...body.document, id: "canvas-a", revision: (remote.revision || 0) + 1 };
            puts.push(structuredClone(remote));
            return response(config, { document: structuredClone(remote) });
        }
        throw new Error("unexpected fixture method");
    };
});

afterEach(() => {
    clearCanvasBackendSaveProgress("canvas-a", current.scope);
    clearCanvasExternalRevisionConflict(current.scope, "canvas-a");
    const active = getTeamCanvasSession();
    if (active) endTeamCanvasSession(active);
    apiClient.defaults.adapter = previousAdapter;
    resetLocalCanvasBackendSaveState();
    resetCanvasOperationJournalMemory();
    unloadAssetStoreDraftsForTests();
    setActiveUserScope("guest", { persist: false });
});

test("团队媒体保存、确认快照和刷新重开使用同一稳定地址", async () => {
    const opened = await openLocalCanvasProjectFromBackend("canvas-a");
    expect(opened?.nodes[0].metadata?.content).toBe(stableUrl);
    useCanvasStore.getState().updateProject("canvas-a", { nodes: [node("blob:fixture-display")], title: "Local edit" });
    await syncLocalCanvasProjectToBackend("canvas-a");
    expect(puts).toHaveLength(1);
    expect(puts[0].nodes[0].metadata).toMatchObject({ content: stableUrl, storageKey: "resource:image-a", assetId: "asset-a" });
    expect(JSON.stringify(puts[0])).not.toContain("blob:");
    expect(peekCanvasOperationJournal("canvas-a", current.scope)?.confirmedSnapshot?.nodes[0].metadata?.content).toBe(stableUrl);
    expect(canvasDocumentBase("canvas-a", current.scope)?.snapshot.nodes[0].metadata?.content).toBe(stableUrl);
    expect(hasUnconfirmedCanvasEdits("canvas-a")).toBe(false);
    await syncLocalCanvasProjectToBackend("canvas-a");
    expect(puts).toHaveLength(1);
    useCanvasStore.setState({ projects: [] });
    const reopened = await openLocalCanvasProjectFromBackend("canvas-a");
    expect(reopened?.nodes[0].metadata?.content).toBe(stableUrl);
    expect(reopened?.nodes[0].metadata?.storageKey).toBe("resource:image-a");
});

test("团队媒体快照遇到同节点并发冲突时保留草稿，不覆盖服务端", async () => {
    await openLocalCanvasProjectFromBackend("canvas-a");
    const local = { ...node(""), title: "本地媒体修改" };
    remote = { ...remote, revision: 2, nodes: [{ ...node(""), title: "其他成员修改" }] };
    let writes = 0;
    apiClient.defaults.adapter = async (config) => {
        expect(config.headers.get("Authorization")).toBe("Bearer fixture-session");
        if (config.url !== "/team/canvases/canvas-a") throw new Error(`unexpected fixture request ${config.url}`);
        if (config.method === "get") return response(config, structuredClone(remote));
        if (config.method === "put") {
            writes++;
            const body = typeof config.data === "string" ? JSON.parse(config.data) : config.data;
            expect(body.revision).toBe(1);
            return fail(config, 409, "画布版本冲突");
        }
        throw new Error("unexpected fixture method");
    };
    await expect(syncLocalCanvasSnapshot("canvas-a", { nodes: [local], connections: [] })).rejects.toThrow();
    expect(writes).toBe(1);
    expect(remote.nodes[0].title).toBe("其他成员修改");
    expect(useCanvasStore.getState().openProject("canvas-a")?.nodes[0].title).toBe("本地媒体修改");
});

function holdJournalWrite(at: number) {
    let started!: () => void;
    let release!: () => void;
    const entered = new Promise<void>((resolve) => { started = resolve; });
    const gate = new Promise<void>((resolve) => { release = resolve; });
    let writes = 0;
    setCanvasJournalStorageDelay({ beforeSet: async () => {
        writes++;
        if (writes === at) { started(); await gate; }
    } });
    return { entered, release: () => { setCanvasJournalStorageDelay(null); release(); } };
}

function switchFixtureOwner(mode: "member" | "relogin" | "scope-return") {
    const original = current;
    if (mode === "scope-return") {
        setActiveUserScope("fixture-other-scope", { persist: false });
        setActiveUserScope(original.scope, { persist: false });
        return;
    }
    endTeamCanvasSession(original);
    const member = mode === "member" ? { ...original.auth.member, id: "other-member" } : original.auth.member;
    current = startTeamCanvasSession({ session: "replacement-session", member }, "canvas-a");
    setActiveUserScope(current.scope, { persist: false });
}

for (const mode of ["member", "relogin", "scope-return"] as const) {
    test(`默认生成恢复读取期间 ${mode} 不投影旧会话`, async () => {
        await openLocalCanvasProjectFromBackend("canvas-a");
        remote = { ...remote, title: "其他成员修改", revision: 2 };
        let started!: () => void;
        let release!: () => void;
        const entered = new Promise<void>((resolve) => { started = resolve; });
        const gate = new Promise<void>((resolve) => { release = resolve; });
        apiClient.defaults.adapter = async (config) => {
            if (config.method !== "get") throw new Error("unexpected fixture request");
            started();
            await gate;
            return response(config, structuredClone(remote));
        };
        const pending = syncTeamGenerationCanvas(current, []).catch((error: unknown) => error);
        try {
            await entered;
            switchFixtureOwner(mode);
            useCanvasStore.setState({ projects: [{ ...project("", 99), title: "当前会话画布" }] });
            release();
            expect(await pending).toBeInstanceOf(Error);
            expect(useCanvasStore.getState().openProject("canvas-a")).toMatchObject({ title: "当前会话画布", revision: 99 });
        } finally {
            release();
        }
    });

    test(`画布刷新读取期间 ${mode} 不投影旧会话`, async () => {
        await openLocalCanvasProjectFromBackend("canvas-a");
        remote = { ...remote, title: "其他成员修改", revision: 2 };
        const owner = captureCanvasSaveOwner();
        let started!: () => void;
        let release!: () => void;
        const entered = new Promise<void>((resolve) => { started = resolve; });
        const gate = new Promise<void>((resolve) => { release = resolve; });
        apiClient.defaults.adapter = async (config) => {
            if (config.method !== "get") throw new Error("unexpected fixture request");
            started();
            await gate;
            return response(config, structuredClone(remote));
        };
        const pending = refreshLocalCanvasProjectIfChanged("canvas-a", () => assertCanvasSaveOwner(owner, "canvas-a")).catch((error: unknown) => error);
        try {
            await entered;
            switchFixtureOwner(mode);
            useCanvasStore.setState({ projects: [{ ...project("", 99), title: "当前会话画布" }] });
            release();
            expect(await pending).toMatchObject({ name: "AbortError" });
            expect(useCanvasStore.getState().openProject("canvas-a")).toMatchObject({ title: "当前会话画布", revision: 99 });
        } finally {
            release();
        }
    });

    test(`画布刷新记录回执期间 ${mode} 不投影旧会话`, async () => {
        await openLocalCanvasProjectFromBackend("canvas-a");
        remote = { ...remote, title: "其他成员修改", revision: 2 };
        const owner = captureCanvasSaveOwner();
        const gate = holdJournalWrite(1);
        const pending = refreshLocalCanvasProjectIfChanged("canvas-a", () => assertCanvasSaveOwner(owner, "canvas-a")).catch((error: unknown) => error);
        try {
            await gate.entered;
            switchFixtureOwner(mode);
            useCanvasStore.setState({ projects: [{ ...project("", 99), title: "当前会话画布" }] });
            gate.release();
            expect(await pending).toMatchObject({ name: "AbortError" });
            expect(useCanvasStore.getState().openProject("canvas-a")).toMatchObject({ title: "当前会话画布", revision: 99 });
        } finally {
            gate.release();
        }
    });

    test(`提交日记等待期间 ${mode} 不用新会话发送旧快照`, async () => {
        await openLocalCanvasProjectFromBackend("canvas-a");
        const originalScope = current.scope;
        const gate = holdJournalWrite(1);
        const requests: string[] = [];
        apiClient.defaults.adapter = async (config) => {
            requests.push(`${config.method} ${config.url}`);
            return response(config, remote);
        };
        const pending = syncLocalCanvasSnapshot("canvas-a", { nodes: [{ ...node(""), title: "原成员编辑" }], connections: [] }).catch((error: unknown) => error);
        try {
            await gate.entered;
            switchFixtureOwner(mode);
            useCanvasStore.setState({ projects: [{ ...project("", 99), title: "当前会话画布" }] });
            gate.release();
            expect(await pending).toMatchObject({ name: "AbortError" });
            expect(requests).toEqual([]);
            expect(useCanvasStore.getState().openProject("canvas-a")).toMatchObject({ title: "当前会话画布", revision: 99 });
            expect(peekCanvasOperationJournal("canvas-a", originalScope)?.inFlight?.payload.document.nodes[0].title).toBe("原成员编辑");
        } finally {
            gate.release();
        }
    });

    test(`服务端回执落日记期间 ${mode} 不写入当前会话画布`, async () => {
        await openLocalCanvasProjectFromBackend("canvas-a");
        const originalScope = current.scope;
        const gate = holdJournalWrite(2);
        const authorizations: unknown[] = [];
        apiClient.defaults.adapter = async (config) => {
            if (config.method !== "put") throw new Error("unexpected fixture request");
            authorizations.push(config.headers.get("Authorization"));
            const body = typeof config.data === "string" ? JSON.parse(config.data) : config.data;
            remote = { ...remote, ...body.document, id: "canvas-a", revision: 2 };
            return response(config, { document: structuredClone(remote) });
        };
        const pending = syncLocalCanvasSnapshot("canvas-a", { nodes: [{ ...node(""), title: "已确认编辑" }], connections: [] }).catch((error: unknown) => error);
        try {
            await gate.entered;
            switchFixtureOwner(mode);
            useCanvasStore.setState({ projects: [{ ...project("", 99), title: "当前会话画布" }] });
            gate.release();
            expect(await pending).toMatchObject({ name: "AbortError" });
            expect(authorizations).toEqual(["Bearer fixture-session"]);
            expect(useCanvasStore.getState().openProject("canvas-a")).toMatchObject({ title: "当前会话画布", revision: 99 });
            expect(peekCanvasOperationJournal("canvas-a", originalScope)?.confirmedRevision).toBe(2);
        } finally {
            gate.release();
        }
    });
}

for (const mode of ["relogin", "scope-return"] as const) {
    test(`自动保存定时器记录排队时的会话：${mode}`, async () => {
        await openLocalCanvasProjectFromBackend("canvas-a");
        const requests: string[] = [];
        apiClient.defaults.adapter = async (config) => { requests.push(`${config.method} ${config.url}`); return response(config, remote); };
        scheduleLocalCanvasBackendSync("canvas-a");
        switchFixtureOwner(mode);
        await expect(flushLocalCanvasBackendSaves()).rejects.toMatchObject({ name: "AbortError" });
        expect(requests).toEqual([]);
    });
}

for (const mode of ["viewer", "inactive", "scope-mismatch"] as const) {
    test(`团队保存入口拒绝 ${mode}`, async () => {
        const original = current;
        if (mode !== "scope-mismatch") {
            endTeamCanvasSession(original);
            current = startTeamCanvasSession({ ...original.auth, member: { ...original.auth.member, role: mode === "viewer" ? "viewer" : "editor", active: mode !== "inactive" } }, "canvas-a");
            setActiveUserScope(current.scope, { persist: false });
        } else setActiveUserScope("fixture-other-scope", { persist: false });
        const requests: string[] = [];
        apiClient.defaults.adapter = async (config) => { requests.push(`${config.method} ${config.url}`); return response(config, remote); };
        await expect(syncLocalCanvasProjectToBackend("canvas-a")).rejects.toMatchObject({ name: "AbortError" });
        expect(requests).toEqual([]);
    });
}

test("排在旧请求之后的快照在重新登录后不会使用新会话发送", async () => {
    await openLocalCanvasProjectFromBackend("canvas-a");
    let started!: () => void;
    let release!: () => void;
    const entered = new Promise<void>((resolve) => { started = resolve; });
    const gate = new Promise<void>((resolve) => { release = resolve; });
    const authorizations: unknown[] = [];
    apiClient.defaults.adapter = async (config) => {
        if (config.method !== "put") throw new Error("unexpected fixture request");
        authorizations.push(config.headers.get("Authorization"));
        const body = typeof config.data === "string" ? JSON.parse(config.data) : config.data;
        started();
        await gate;
        return response(config, { document: { ...remote, ...body.document, id: "canvas-a", revision: 2 } });
    };
    const first = syncLocalCanvasSnapshot("canvas-a", { nodes: [{ ...node(""), title: "第一个编辑" }], connections: [] }).catch((error: unknown) => error);
    await entered;
    const second = syncLocalCanvasSnapshot("canvas-a", { nodes: [{ ...node(""), title: "排队的编辑" }], connections: [] }).catch((error: unknown) => error);
    switchFixtureOwner("relogin");
    useCanvasStore.setState({ projects: [{ ...project("", 99), title: "当前会话画布" }] });
    release();
    expect(await first).toMatchObject({ name: "AbortError" });
    expect(await second).toMatchObject({ name: "AbortError" });
    expect(authorizations).toEqual(["Bearer fixture-session"]);
    expect(useCanvasStore.getState().openProject("canvas-a")).toMatchObject({ title: "当前会话画布", revision: 99 });
});

test("冲突后回读期间切换成员不会把旧画布合并进新会话", async () => {
    await openLocalCanvasProjectFromBackend("canvas-a");
    remote = { ...remote, revision: 2, nodes: [{ ...node(""), title: "远端编辑" }] };
    let started!: () => void;
    let release!: () => void;
    const entered = new Promise<void>((resolve) => { started = resolve; });
    const gate = new Promise<void>((resolve) => { release = resolve; });
    const authorizations: unknown[] = [];
    apiClient.defaults.adapter = async (config) => {
        authorizations.push(config.headers.get("Authorization"));
        if (config.method === "put") return fail(config, 409, "画布版本冲突");
        if (config.method === "get") { started(); await gate; return response(config, structuredClone(remote)); }
        throw new Error("unexpected fixture request");
    };
    const pending = syncLocalCanvasSnapshot("canvas-a", { nodes: [{ ...node(""), title: "原成员编辑" }], connections: [] }).catch((error: unknown) => error);
    await entered;
    switchFixtureOwner("member");
    useCanvasStore.setState({ projects: [{ ...project("", 99), title: "当前会话画布" }] });
    release();
    expect(await pending).toMatchObject({ name: "AbortError" });
    expect(authorizations).toEqual(["Bearer fixture-session", "Bearer fixture-session"]);
    expect(useCanvasStore.getState().openProject("canvas-a")).toMatchObject({ title: "当前会话画布", revision: 99 });
});

for (const mode of ["relogin", "scope-return"] as const) {
    test(`${mode} 后不能把未确认的旧快照用当前会话自动重放`, async () => {
        await openLocalCanvasProjectFromBackend("canvas-a");
        const gate = holdJournalWrite(1);
        const calls: string[] = [];
        apiClient.defaults.adapter = async (config) => {
            calls.push(`${config.method} ${config.headers.get("Authorization")}`);
            if (config.method === "get") return response(config, structuredClone(remote));
            throw new Error("unexpected old snapshot write");
        };
        const pending = syncLocalCanvasSnapshot("canvas-a", { nodes: [{ ...node(""), title: "未确认旧编辑" }], connections: [] }).catch((error: unknown) => error);
        try {
            await gate.entered;
            switchFixtureOwner(mode);
            gate.release();
            expect(await pending).toMatchObject({ name: "AbortError" });
            const identity = peekCanvasOperationJournal("canvas-a", current.scope)?.inFlight?.operationId;
            expect(identity).toBeTruthy();
            await expect(syncLocalCanvasProjectToBackend("canvas-a")).rejects.toThrow("之前会话的画布提交结果尚未确认");
            expect(calls).toEqual([`get Bearer ${mode === "relogin" ? "replacement-session" : "fixture-session"}`]);
            expect(peekCanvasOperationJournal("canvas-a", current.scope)?.inFlight?.operationId).toBe(identity);
            expect(canvasBackendSubmitPaused("canvas-a", current.scope)).toBe(true);
        } finally {
            gate.release();
        }
    });
}

test("同一团队会话中的未知回执仍可使用原操作恢复", async () => {
    await openLocalCanvasProjectFromBackend("canvas-a");
    let writes = 0;
    apiClient.defaults.adapter = async (config) => {
        if (config.method !== "put") throw new Error("unexpected fixture request");
        expect(config.headers.get("Authorization")).toBe("Bearer fixture-session");
        writes++;
        if (writes === 1) throw new Error("fixture response lost");
        const body = typeof config.data === "string" ? JSON.parse(config.data) : config.data;
        remote = { ...remote, ...body.document, id: "canvas-a", revision: 2 };
        return response(config, { document: structuredClone(remote) });
    };
    await expect(syncLocalCanvasSnapshot("canvas-a", { nodes: [{ ...node(""), title: "同会话编辑" }], connections: [] })).rejects.toThrow("fixture response lost");
    const identity = peekCanvasOperationJournal("canvas-a", current.scope)?.inFlight?.operationId;
    expect(identity).toBeTruthy();
    await syncLocalCanvasProjectToBackend("canvas-a");
    expect(writes).toBe(2);
    expect(peekCanvasOperationJournal("canvas-a", current.scope)?.inFlight).toBeNull();
    expect(remote.nodes[0].title).toBe("同会话编辑");
});

test("旧会话结果暂不可确认，稍后回读匹配时恢复而不重放", async () => {
    await openLocalCanvasProjectFromBackend("canvas-a");
    let submitted: CanvasProject | undefined;
    const calls: string[] = [];
    apiClient.defaults.adapter = async (config) => {
        calls.push(`${config.method} ${config.headers.get("Authorization")}`);
        if (config.method === "get") return response(config, structuredClone(remote));
        if (config.method !== "put") throw new Error("unexpected fixture request");
        submitted = (typeof config.data === "string" ? JSON.parse(config.data) : config.data).document;
        throw new Error("fixture response lost");
    };
    await expect(syncLocalCanvasSnapshot("canvas-a", { nodes: [{ ...node(""), title: "迟到的结果" }], connections: [] })).rejects.toThrow("fixture response lost");
    const identity = peekCanvasOperationJournal("canvas-a", current.scope)?.inFlight?.operationId;
    switchFixtureOwner("relogin");
    await expect(syncLocalCanvasProjectToBackend("canvas-a")).rejects.toThrow("之前会话的画布提交结果尚未确认");
    expect(peekCanvasOperationJournal("canvas-a", current.scope)?.inFlight?.operationId).toBe(identity);
    expect(canvasBackendSubmitPaused("canvas-a", current.scope)).toBe(true);
    remote = { ...remote, ...submitted!, id: "canvas-a", revision: 2 };
    await syncLocalCanvasProjectToBackend("canvas-a");
    expect(calls).toEqual(["put Bearer fixture-session", "get Bearer replacement-session", "get Bearer replacement-session"]);
    expect(peekCanvasOperationJournal("canvas-a", current.scope)?.inFlight).toBeNull();
    expect(canvasBackendSubmitPaused("canvas-a", current.scope)).toBe(false);
});

test("团队提交回执未知后用原日记恢复，不重复提交已接受的内容", async () => {
    await openLocalCanvasProjectFromBackend("canvas-a");
    let started!: () => void;
    let release!: () => void;
    const entered = new Promise<void>((resolve) => { started = resolve; });
    const gate = new Promise<void>((resolve) => { release = resolve; });
    const authorizations: string[] = [];
    apiClient.defaults.adapter = async (config) => {
        authorizations.push(`${config.method} ${config.headers.get("Authorization")}`);
        if (config.method === "get") return response(config, structuredClone(remote));
        if (config.method !== "put") throw new Error("unexpected fixture request");
        const body = typeof config.data === "string" ? JSON.parse(config.data) : config.data;
        remote = { ...remote, ...body.document, id: "canvas-a", revision: 2 };
        started();
        await gate;
        return response(config, { document: structuredClone(remote) });
    };
    const pending = syncLocalCanvasSnapshot("canvas-a", { nodes: [{ ...node(""), title: "已提交编辑" }], connections: [] }).catch((error: unknown) => error);
    await entered;
    switchFixtureOwner("relogin");
    release();
    expect(await pending).toMatchObject({ name: "AbortError" });
    const identity = peekCanvasOperationJournal("canvas-a", current.scope)?.inFlight?.operationId;
    expect(identity).toBeTruthy();
    await syncLocalCanvasProjectToBackend("canvas-a");
    expect(authorizations).toEqual(["put Bearer fixture-session", "get Bearer replacement-session"]);
    expect(remote.nodes[0].title).toBe("已提交编辑");
    expect(peekCanvasOperationJournal("canvas-a", current.scope)?.inFlight).toBeNull();
    expect(peekCanvasOperationJournal("canvas-a", current.scope)?.confirmedRevision).toBe(2);
});

test("同一资源的 Blob 地址不阻挡三路合并，真正的本地编辑仍保留", async () => {
    await openLocalCanvasProjectFromBackend("canvas-a");
    useCanvasStore.getState().updateProject("canvas-a", { nodes: [{ ...node("blob:other-display"), title: "Local title" }] });
    remote = { ...remote, revision: 2, nodes: [node(""), { ...node(""), id: "new-node", title: "Remote node" }] };
    const updated = await refreshLocalCanvasProjectIfChanged("canvas-a");
    expect(updated?.nodes.map((item) => item.id)).toEqual(["image", "new-node"]);
    expect(updated?.nodes[0].title).toBe("Local title");
    expect(updated?.nodes[0].metadata?.content).toBe(stableUrl);
    await syncLocalCanvasProjectToBackend("canvas-a");
    expect(puts.at(-1)?.nodes.map((item) => item.id)).toEqual(["image", "new-node"]);
    expect(hasUnconfirmedCanvasEdits("canvas-a")).toBe(false);
});

test("恢复旧在途提交时先归一化并回读已接受的内容", async () => {
    await openLocalCanvasProjectFromBackend("canvas-a");
    const old = project("blob:old-operation", 1);
    remote = project("", 2);
    useCanvasStore.setState({ projects: [old] });
    await updateCanvasOperationJournal("canvas-a", current.scope, (journal) => ({ ...journal, inFlight: { operationId: "fixture-op", expectedRevision: 1, payload: { canvasId: "canvas-a", expectedRevision: 1, document: old } } }));
    await syncLocalCanvasProjectToBackend("canvas-a");
    expect(puts).toHaveLength(0);
    expect(peekCanvasOperationJournal("canvas-a", current.scope)?.confirmedSnapshot?.nodes[0].metadata?.content).toBe(stableUrl);
    expect(hasUnconfirmedCanvasEdits("canvas-a")).toBe(false);
});

test("未保存的 Blob 不能写入团队画布，文本不被改写", () => {
    const unbacked = project("blob:unbacked");
    unbacked.nodes[0].metadata!.storageKey = undefined;
    expect(() => normalizeTeamCanvasProject(unbacked, true)).toThrow("尚未保存到团队");
    const text = { ...project("blob:display"), nodes: [{ ...node("blob:literal text"), type: CanvasNodeType.Text, metadata: { content: "blob:literal text", storageKey: "resource:document-a", mimeType: "text/plain" } }] };
    expect(normalizeTeamCanvasProject(text, true).nodes[0].metadata?.content).toBe("blob:literal text");
});

test("仅归一相同资源的可信地址，保留外部地址", () => {
    expect(normalizeTeamCanvasProject(project("http://127.0.0.1:43123/api/resources/image-a/file?account=fixture")).nodes[0].metadata?.content).toBe(stableUrl);
    expect(normalizeTeamCanvasProject(project("/api/team/resources/image-a/file?version=2")).nodes[0].metadata?.content).toBe(stableUrl);
    expect(normalizeTeamCanvasProject(project("/api/team/resources/other/file")).nodes[0].metadata?.content).toBe("/api/team/resources/other/file");
    for (const url of ["https://example.invalid/api/resources/image-a/file", "//example.invalid/api/resources/image-a/file"]) {
        const original = project(url);
        expect(normalizeTeamCanvasProject(original)).toBe(original);
    }
});

test("画布节点素材登记使用团队接口并等待确认", async () => {
    const previousAssets = useAssetStore.getState().assets;
    const requests: string[] = [];
    useAssetStore.setState({ assets: [] });
    apiClient.defaults.adapter = async (config) => {
        requests.push(`${config.method} ${config.url}`);
        expect(config.headers.get("Authorization")).toBe("Bearer fixture-session");
        const body = typeof config.data === "string" ? JSON.parse(config.data) : config.data;
        expect(body.document.data.storageKey).toBe("resource:image-a");
        expect(JSON.stringify(body.document)).not.toContain("blob:");
        return response(config, { id: body.document.id });
    };
    try {
        const result = await ensureCanvasNodeAsset({ canvasId: "canvas-a", domainProjectId: "project-a", node: node("blob:preview"), source: "canvas-upload" });
        expect(result.assetId).toBeTruthy();
        expect(result).toMatchObject({ created: true, confirmed: true, linkedToProject: false });
        expect(requests).toEqual(["post /team/assets"]);
    } finally {
        useAssetStore.setState({ assets: previousAssets });
    }
});

test("团队素材登记只接受可核对回执，冲突重试必须匹配资源", async () => {
    const asset: Asset = { id: "asset-a", kind: "image", title: "Image", coverUrl: "blob:preview", tags: [], createdAt: "fixture", updatedAt: "fixture", data: { dataUrl: "blob:preview", storageKey: "resource:image-a", width: 1, height: 1, bytes: 1, mimeType: "image/png" } };
    let posted: unknown;
    let existing: Asset = asset;
    let conflict = false;
    apiClient.defaults.adapter = async (config) => {
        expect(config.headers.get("Authorization")).toBe("Bearer fixture-session");
        if (config.url === "/team/assets" && config.method === "post") {
            posted = typeof config.data === "string" ? JSON.parse(config.data) : config.data;
            if (conflict) return fail(config, 409, "素材已存在");
            return response(config, { id: "asset-a" });
        }
        if (config.url === "/team/assets/asset-a" && config.method === "get") return response(config, existing);
        throw new Error(`unexpected fixture request ${config.url}`);
    };
    await persistTeamCanvasAsset(current, asset);
    expect(JSON.stringify(posted)).not.toContain("blob:");
    conflict = true;
    await persistTeamCanvasAsset(current, asset);
    existing = { ...asset, data: { ...asset.data, storageKey: "resource:other" } };
    await expect(persistTeamCanvasAsset(current, asset)).rejects.toThrow("素材已存在");
});

test("插入已有图片先核对团队素材和资源，再使用原素材 ID", async () => {
    const asset = imageAsset();
    const serverAsset = { ...asset, title: "服务端确认标题" };
    const paths: string[] = [];
    apiClient.defaults.adapter = async (config) => {
        paths.push(`${config.method} ${config.url}`);
        expect(config.headers.get("Authorization")).toBe("Bearer fixture-session");
        if (config.url === "/team/assets/asset-a") return response(config, serverAsset);
        if (config.url === "/team/resources/image-a") return response(config, imageResource());
        throw new Error(`unexpected fixture request ${config.url}`);
    };
    const assetId = await prepareTeamCanvasImageAsset(current, asset, "resource:image-a");
    expect(assetId).toBe("asset-a");
    const projected = useAssetStore.getState().assets.find((item) => item.id === assetId);
    expect(projected).toMatchObject({ id: "asset-a", kind: "image", title: "服务端确认标题", data: { storageKey: "resource:image-a", dataUrl: stableUrl } });
    expect(JSON.stringify(projected)).not.toContain("blob:");
    expect(JSON.stringify(projected)).not.toContain(current.auth.session);
    expect(peekAssetStoreDraft(current.scope, assetId)).toBeUndefined();
    expect(paths).toEqual(["get /team/assets/asset-a", "get /team/resources/image-a"]);
});

test("其他素材的本地草稿不会被团队素材投影覆盖", async () => {
    const asset = imageAsset();
    const other = { ...imageAsset("resource:other"), id: "other-asset" };
    useAssetStore.setState({ assets: [other] });
    useAssetStore.getState().updateAsset(other.id, { title: "其他素材的未提交修改" });
    const draft = peekAssetStoreDraft(current.scope, other.id);
    apiClient.defaults.adapter = async (config) => response(config, config.url === "/team/assets/asset-a" ? asset : imageResource());
    expect(await prepareTeamCanvasImageAsset(current, asset, "resource:image-a")).toBe(asset.id);
    expect(useAssetStore.getState().assets.find((item) => item.id === other.id)?.title).toBe("其他素材的未提交修改");
    expect(useAssetStore.getState().assets.find((item) => item.id === asset.id)?.id).toBe(asset.id);
    expect(peekAssetStoreDraft(current.scope, other.id)).toEqual(draft);
});

test("已有素材存在本地更新草稿时保留草稿并中止投影", async () => {
    const asset = imageAsset();
    useAssetStore.setState({ assets: [asset] });
    useAssetStore.getState().updateAsset(asset.id, { title: "未提交的本地标题" });
    const draft = peekAssetStoreDraft(current.scope, asset.id);
    let calls = 0;
    apiClient.defaults.adapter = async (config) => { calls += 1; return response(config, asset); };
    await expect(prepareTeamCanvasImageAsset(current, asset, "resource:image-a")).rejects.toThrow("本地草稿");
    expect(useAssetStore.getState().assets[0].title).toBe("未提交的本地标题");
    expect(peekAssetStoreDraft(current.scope, asset.id)).toEqual(draft);
    expect(calls).toBe(0);
});

test("先恢复持久草稿再决定是否投影团队素材", async () => {
    const asset = imageAsset();
    const local = { ...asset, title: "持久化的未提交修改" };
    const key = scopedStorageKey(ASSET_STORE_DRAFTS_KEY, current.scope);
    const raw = JSON.stringify({ drafts: { [asset.id]: { kind: "upsert", version: 7, asset: local } }, clocks: { [asset.id]: 7 } });
    const previousWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
    Object.defineProperty(globalThis, "window", { configurable: true, writable: true, value: { localStorage: { getItem: () => null } } });
    installLocalForageStoreFactoryForTests((name) => ({
        ready: async () => undefined,
        getItem: async (itemKey: string) => name === APP_STATE_STORE_NAME && itemKey === key ? raw : null,
        setItem: async (_itemKey: string, value: unknown) => value,
        removeItem: async () => undefined,
        keys: async () => [], length: async () => 0, iterate: async () => undefined,
    }) as unknown as LocalForage);
    let calls = 0;
    apiClient.defaults.adapter = async (config) => { calls += 1; return response(config, asset); };
    try {
        await expect(prepareTeamCanvasImageAsset(current, asset, "resource:image-a")).rejects.toThrow("本地草稿");
        expect(useAssetStore.getState().assets.find((item) => item.id === asset.id)?.title).toBe(local.title);
        expect(peekAssetStoreDraft(current.scope, asset.id)).toMatchObject({ kind: "upsert", version: 7 });
        expect(calls).toBe(0);
    } finally {
        installLocalForageStoreFactoryForTests();
        if (previousWindow) Object.defineProperty(globalThis, "window", previousWindow);
        else Reflect.deleteProperty(globalThis, "window");
    }
});

test("已有素材存在删除草稿时不从服务端复活", async () => {
    const asset = imageAsset();
    useAssetStore.setState({ assets: [asset] });
    recordAssetStoreDraft(asset.id, "delete");
    const draft = peekAssetStoreDraft(current.scope, asset.id);
    let calls = 0;
    apiClient.defaults.adapter = async (config) => { calls += 1; return response(config, asset); };
    await expect(prepareTeamCanvasImageAsset(current, asset, "resource:image-a")).rejects.toThrow("本地草稿");
    expect(useAssetStore.getState().assets.some((item) => item.id === asset.id)).toBe(false);
    expect(peekAssetStoreDraft(current.scope, asset.id)).toEqual(draft);
    expect(calls).toBe(0);
});

test("本地同 ID 指向其他资源时不覆盖或确认", async () => {
    const asset = imageAsset();
    const local = imageAsset("resource:other");
    useAssetStore.setState({ assets: [local] });
    apiClient.defaults.adapter = async (config) => response(config, config.url === "/team/assets/asset-a" ? asset : imageResource());
    await expect(prepareTeamCanvasImageAsset(current, asset, "resource:image-a")).rejects.toThrow("本地记录不一致");
    expect(useAssetStore.getState().assets).toEqual([local]);
    expect(peekAssetStoreDraft(current.scope, asset.id)).toBeUndefined();
});

test("已有素材的 ID、类型或资源不一致时禁止插入", async () => {
    const asset = imageAsset();
    const paths: string[] = [];
    let existing: unknown;
    apiClient.defaults.adapter = async (config) => {
        paths.push(config.url || "");
        return response(config, existing);
    };
    for (const invalid of [null, { ...asset, id: "other" }, { ...asset, kind: "video" }, { ...asset, data: { ...asset.data, storageKey: "resource:other" } }, { ...asset, data: null }]) {
        existing = invalid;
        await expect(prepareTeamCanvasImageAsset(current, asset, "resource:image-a")).rejects.toThrow("不一致");
    }
    await expect(prepareTeamCanvasImageAsset(current, asset, "resource:other")).rejects.toThrow("不一致");
    expect(paths).toEqual(Array(5).fill("/team/assets/asset-a"));
});

test("已有素材的资源必须属于当前团队且是就绪图片", async () => {
    const asset = imageAsset();
    let resource: unknown = imageResource();
    let forbidden = false;
    const paths: string[] = [];
    apiClient.defaults.adapter = async (config) => {
        paths.push(config.url || "");
        if (config.url === "/team/assets/asset-a") return response(config, asset);
        if (forbidden) return fail(config, 403, "没有团队资源访问权限");
        return response(config, resource);
    };
    for (const invalid of [imageResource("other"), { ...imageResource(), kind: "video" }, { ...imageResource(), status: "pending" }, { ...imageResource(), size: 0 }]) {
        resource = invalid;
        await expect(prepareTeamCanvasImageAsset(current, asset, "resource:image-a")).rejects.toThrow();
    }
    forbidden = true;
    await expect(prepareTeamCanvasImageAsset(current, asset, "resource:image-a")).rejects.toThrow("没有团队资源访问权限");
    expect(paths.every((path) => path.startsWith("/team/"))).toBe(true);
});

test("服务端素材结构无效时不写入本地投影", async () => {
    const asset = imageAsset();
    const invalid = { ...asset, data: { ...asset.data, mimeType: "text/plain" } };
    apiClient.defaults.adapter = async (config) => response(config, config.url === "/team/assets/asset-a" ? invalid : imageResource());
    await expect(prepareTeamCanvasImageAsset(current, asset, "resource:image-a")).rejects.toThrow();
    expect(useAssetStore.getState().assets).toEqual([]);
});

test("旧图片提升后创建新团队素材，节点使用确认的素材 ID，重试保留身份", async () => {
    const legacy: ImageAsset = { ...imageAsset("image:legacy"), folderId: "foreign-folder", metadata: { resourceKey: "resource:foreign", prompt: "fixture" } };
    const paths: string[] = [];
    let saved: ImageAsset | undefined;
    const postedIds: string[] = [];
    apiClient.defaults.adapter = async (config) => {
        paths.push(`${config.method} ${config.url}`);
        expect(config.headers.get("Authorization")).toBe("Bearer fixture-session");
        if (config.url === "/team/resources/promoted") return response(config, imageResource("promoted"));
        if (config.url === "/team/assets" && config.method === "post") {
            const document = (typeof config.data === "string" ? JSON.parse(config.data) : config.data).document as ImageAsset;
            postedIds.push(document.id);
            if (saved) return fail(config, 409, "素材已存在");
            saved = document;
            return response(config, { id: document.id });
        }
        if (saved && config.url === `/team/assets/${encodeURIComponent(saved.id)}`) return response(config, saved);
        throw new Error(`unexpected fixture request ${config.url}`);
    };
    const id = await prepareTeamCanvasImageAsset(current, legacy, "resource:promoted");
    expect(id).not.toBe(legacy.id);
    expect(saved?.id).toBe(id);
    expect(saved?.data.storageKey).toBe("resource:promoted");
    expect(JSON.stringify(saved)).not.toContain("blob:");
    expect(JSON.stringify(saved)).not.toContain("foreign");
    const inserted = { ...node("/api/team/resources/promoted/file"), metadata: { content: "/api/team/resources/promoted/file", storageKey: "resource:promoted", assetId: id } };
    expect(inserted.metadata.assetId).toBe(saved?.id);
    expect(useAssetStore.getState().assets).toHaveLength(1);
    expect(useAssetStore.getState().assets[0]).toMatchObject({ id, kind: "image", data: { storageKey: "resource:promoted" } });
    expect(peekAssetStoreDraft(current.scope, id)).toBeUndefined();
    const registered = await ensureCanvasNodeAsset({ canvasId: "canvas-a", node: inserted, source: "canvas-upload" });
    expect(registered).toMatchObject({ assetId: id, created: false, confirmed: true });
    expect(useAssetStore.getState().assets).toHaveLength(1);
    expect(await prepareTeamCanvasImageAsset(current, legacy, "resource:promoted")).toBe(id);
    expect(postedIds).toEqual([id, id, id]);
    useAssetStore.getState().updateAsset(id, { title: "后续未保存编辑" });
    const draft = peekAssetStoreDraft(current.scope, id);
    await expect(prepareTeamCanvasImageAsset(current, legacy, "resource:promoted")).rejects.toThrow("本地草稿");
    expect(postedIds).toEqual([id, id, id]);
    expect(useAssetStore.getState().assets[0].title).toBe("后续未保存编辑");
    expect(peekAssetStoreDraft(current.scope, id)).toEqual(draft);
    expect(paths.every((path) => path.includes("/team/") && path !== "get /team/assets")).toBe(true);
});

test("提升素材的本地同 ID 来源不匹配时不覆盖或再次登记", async () => {
    const legacy = imageAsset("image:legacy");
    let saved: ImageAsset | undefined;
    let posts = 0;
    apiClient.defaults.adapter = async (config) => {
        if (config.url === "/team/resources/promoted") return response(config, imageResource("promoted"));
        if (config.url === "/team/assets") {
            posts += 1;
            saved = (typeof config.data === "string" ? JSON.parse(config.data) : config.data).document;
            return response(config, { id: saved!.id });
        }
        return response(config, saved);
    };
    const id = await prepareTeamCanvasImageAsset(current, legacy, "resource:promoted");
    const different = { ...saved!, metadata: { teamCanvasPromotionSourceAssetId: "another-asset" } };
    useAssetStore.setState({ assets: [different] });
    await expect(prepareTeamCanvasImageAsset(current, legacy, "resource:promoted")).rejects.toThrow("本地记录不一致");
    expect(useAssetStore.getState().assets).toEqual([different]);
    expect(posts).toBe(1);
    expect(useAssetStore.getState().assets[0].id).toBe(id);
});

test("团队素材提交期间出现同 ID 本地草稿时不覆盖或确认", async () => {
    const legacy = imageAsset("image:legacy");
    let submitted: ImageAsset | undefined;
    let draft: ReturnType<typeof peekAssetStoreDraft>;
    apiClient.defaults.adapter = async (config) => {
        if (config.url === "/team/resources/promoted") return response(config, imageResource("promoted"));
        if (config.url === "/team/assets") {
            submitted = (typeof config.data === "string" ? JSON.parse(config.data) : config.data).document;
            useAssetStore.setState({ assets: [submitted!] });
            useAssetStore.getState().updateAsset(submitted!.id, { title: "等待期间的新编辑" });
            draft = peekAssetStoreDraft(current.scope, submitted!.id);
            return response(config, { id: submitted!.id });
        }
        return response(config, submitted);
    };
    await expect(prepareTeamCanvasImageAsset(current, legacy, "resource:promoted")).rejects.toThrow("本地草稿");
    expect(useAssetStore.getState().assets[0].title).toBe("等待期间的新编辑");
    expect(peekAssetStoreDraft(current.scope, submitted!.id)).toEqual(draft);
});

test("素材 ID 冲突不能复用其他来源的图片记录", async () => {
    const legacy = imageAsset("image:legacy");
    let conflictingId = "";
    apiClient.defaults.adapter = async (config) => {
        if (config.url === "/team/resources/promoted") return response(config, imageResource("promoted"));
        if (config.url === "/team/assets" && config.method === "post") {
            conflictingId = (typeof config.data === "string" ? JSON.parse(config.data) : config.data).document.id;
            return fail(config, 409, "素材已存在");
        }
        return response(config, { ...legacy, id: conflictingId, data: { ...legacy.data, storageKey: "resource:promoted" }, metadata: { teamCanvasPromotionSourceAssetId: "another-asset" } });
    };
    await expect(prepareTeamCanvasImageAsset(current, legacy, "resource:promoted")).rejects.toThrow("登记回执不匹配");
});

test("素材创建返回错误 ID 时不以其他回执伪报成功", async () => {
    const legacy = imageAsset("image:legacy");
    const paths: string[] = [];
    apiClient.defaults.adapter = async (config) => {
        paths.push(config.url || "");
        if (config.url === "/team/resources/promoted") return response(config, imageResource("promoted"));
        if (config.url === "/team/assets") return response(config, { id: "wrong" });
        throw new Error("不能用读取替代无效回执");
    };
    await expect(prepareTeamCanvasImageAsset(current, legacy, "resource:promoted")).rejects.toThrow("回执无效");
    expect(paths).toEqual(["/team/resources/promoted", "/team/assets"]);
});

test("素材创建成功后回读不匹配时不确认插入", async () => {
    const legacy = imageAsset("image:legacy");
    let submitted: ImageAsset | undefined;
    apiClient.defaults.adapter = async (config) => {
        if (config.url === "/team/resources/promoted") return response(config, imageResource("promoted"));
        if (config.url === "/team/assets") {
            submitted = (typeof config.data === "string" ? JSON.parse(config.data) : config.data).document;
            return response(config, { id: submitted!.id });
        }
        return response(config, { ...submitted!, data: { ...submitted!.data, storageKey: "resource:other" } });
    };
    await expect(prepareTeamCanvasImageAsset(current, legacy, "resource:promoted")).rejects.toThrow("登记回执不匹配");
});

test("结果未知的素材登记重读同一 ID，匹配后才确认", async () => {
    const legacy = imageAsset("image:legacy");
    let saved: ImageAsset | undefined;
    apiClient.defaults.adapter = async (config) => {
        if (config.url === "/team/resources/promoted") return response(config, imageResource("promoted"));
        if (config.url === "/team/assets") {
            saved = (typeof config.data === "string" ? JSON.parse(config.data) : config.data).document;
            throw new Error("fixture connection lost");
        }
        return response(config, saved);
    };
    const id = await prepareTeamCanvasImageAsset(current, legacy, "resource:promoted");
    expect(id).toBe(saved?.id);
    expect(id).not.toBe(legacy.id);
});

test("资源读取期间切换团队不会继续登记或返回旧素材", async () => {
    const legacy = imageAsset("image:legacy");
    let release!: () => void;
    let started!: () => void;
    const began = new Promise<void>((resolve) => { started = resolve; });
    const gate = new Promise<void>((resolve) => { release = resolve; });
    const paths: string[] = [];
    apiClient.defaults.adapter = async (config) => {
        paths.push(`${config.method} ${config.url}`);
        started();
        await gate;
        return response(config, imageResource("promoted"));
    };
    const pending = prepareTeamCanvasImageAsset(current, legacy, "resource:promoted");
    await began;
    endTeamCanvasSession(current);
    current = startTeamCanvasSession({ session: "other-fixture", member: { id: "other", teamId: "other-team", login: "fixture", displayName: "Fixture", role: "editor", active: true } }, "canvas-a");
    release();
    await expect(pending).rejects.toThrow("团队已切换");
    expect(paths).toEqual(["get /team/resources/promoted"]);
    expect(useAssetStore.getState().assets).toEqual([]);
});

test("同一成员重新登录后旧请求不得投影到同名作用域", async () => {
    const legacy = imageAsset("image:legacy");
    let release!: () => void;
    let started!: () => void;
    const began = new Promise<void>((resolve) => { started = resolve; });
    const gate = new Promise<void>((resolve) => { release = resolve; });
    apiClient.defaults.adapter = async (config) => {
        started();
        await gate;
        return response(config, imageResource("promoted"));
    };
    const old = current;
    const pending = prepareTeamCanvasImageAsset(old, legacy, "resource:promoted");
    await began;
    endTeamCanvasSession(old);
    current = teamSession();
    expect(current.scope).toBe(old.scope);
    release();
    await expect(pending).rejects.toThrow("团队已切换");
    expect(useAssetStore.getState().assets).toEqual([]);
});

test("素材创建期间切换会话后不再读取或返回旧回执", async () => {
    const legacy = imageAsset("image:legacy");
    let release!: () => void;
    let started!: () => void;
    const began = new Promise<void>((resolve) => { started = resolve; });
    const gate = new Promise<void>((resolve) => { release = resolve; });
    const paths: string[] = [];
    apiClient.defaults.adapter = async (config) => {
        paths.push(`${config.method} ${config.url}`);
        if (config.url === "/team/resources/promoted") return response(config, imageResource("promoted"));
        const id = (typeof config.data === "string" ? JSON.parse(config.data) : config.data).document.id;
        started();
        await gate;
        return response(config, { id });
    };
    const pending = prepareTeamCanvasImageAsset(current, legacy, "resource:promoted");
    await began;
    endTeamCanvasSession(current);
    current = startTeamCanvasSession({ session: "other-fixture", member: { id: "other", teamId: "other-team", login: "fixture", displayName: "Fixture", role: "editor", active: true } }, "canvas-a");
    release();
    await expect(pending).rejects.toThrow("团队已切换");
    expect(paths).toEqual(["get /team/resources/promoted", "post /team/assets"]);
    expect(useAssetStore.getState().assets).toEqual([]);
});

test("资源查询取消后不继续登记素材", async () => {
    const legacy = imageAsset("image:legacy");
    const controller = new AbortController();
    let release!: () => void;
    let started!: () => void;
    const began = new Promise<void>((resolve) => { started = resolve; });
    const gate = new Promise<void>((resolve) => { release = resolve; });
    const paths: string[] = [];
    apiClient.defaults.adapter = async (config) => {
        paths.push(`${config.method} ${config.url}`);
        started();
        await gate;
        return response(config, imageResource("promoted"));
    };
    const pending = prepareTeamCanvasImageAsset(current, legacy, "resource:promoted", controller.signal);
    await began;
    controller.abort();
    release();
    await expect(pending).rejects.toMatchObject({ name: "AbortError" });
    expect(paths).toEqual(["get /team/resources/promoted"]);
    expect(useAssetStore.getState().assets).toEqual([]);
});

test("活动作用域不属于团队时不发请求或投影", async () => {
    let calls = 0;
    setActiveUserScope("personal-fixture", { persist: false });
    apiClient.defaults.adapter = async (config) => { calls += 1; return response(config, {}); };
    await expect(prepareTeamCanvasImageAsset(current, imageAsset(), "resource:image-a")).rejects.toThrow("作用域不匹配");
    expect(calls).toBe(0);
    expect(useAssetStore.getState().assets).toEqual([]);
});

test("嵌入环境使用团队专属嵌入作用域投影", async () => {
    const asset = imageAsset();
    const previousWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
    const values = new Map<string, unknown>();
    Object.defineProperty(globalThis, "window", { configurable: true, writable: true, value: {
        __BEEFTV_HARNESS__: { embedded: true },
        location: { href: "http://fixture.invalid/", origin: "http://fixture.invalid" },
        localStorage: { getItem: () => null },
    } });
    installLocalForageStoreFactoryForTests((name) => ({
        ready: async () => undefined,
        getItem: async (key: string) => values.get(`${name}\0${key}`) ?? null,
        setItem: async (key: string, value: unknown) => { values.set(`${name}\0${key}`, value); return value; },
        removeItem: async (key: string) => { values.delete(`${name}\0${key}`); },
        keys: async () => [], length: async () => 0, iterate: async () => undefined,
    }) as unknown as LocalForage);
    setActiveUserScope(`embedded-workspace-v1:${current.scope}`, { persist: false });
    apiClient.defaults.adapter = async (config) => response(config, config.url === "/team/assets/asset-a" ? asset : imageResource());
    try {
        expect(await prepareTeamCanvasImageAsset(current, asset, "resource:image-a")).toBe(asset.id);
        expect(useAssetStore.getState().assets[0]).toMatchObject({ id: asset.id, data: { storageKey: "resource:image-a" } });
        await flushAssetStorePersistence();
    } finally {
        installLocalForageStoreFactoryForTests();
        if (previousWindow) Object.defineProperty(globalThis, "window", previousWindow);
        else Reflect.deleteProperty(globalThis, "window");
    }
});

test("资源查询期间切换作用域后不登记或投影到新作用域", async () => {
    const legacy = imageAsset("image:legacy");
    let release!: () => void;
    let started!: () => void;
    const began = new Promise<void>((resolve) => { started = resolve; });
    const gate = new Promise<void>((resolve) => { release = resolve; });
    const paths: string[] = [];
    apiClient.defaults.adapter = async (config) => {
        paths.push(`${config.method} ${config.url}`);
        started();
        await gate;
        return response(config, imageResource("promoted"));
    };
    const pending = prepareTeamCanvasImageAsset(current, legacy, "resource:promoted");
    await began;
    setActiveUserScope("personal-fixture", { persist: false });
    release();
    await expect(pending).rejects.toThrow("作用域已切换");
    expect(paths).toEqual(["get /team/resources/promoted"]);
    expect(useAssetStore.getState().assets).toEqual([]);
});

test("资源查询期间切出并切回团队作用域仍会取消旧请求", async () => {
    const legacy = imageAsset("image:legacy");
    let release!: () => void;
    let started!: () => void;
    const began = new Promise<void>((resolve) => { started = resolve; });
    const gate = new Promise<void>((resolve) => { release = resolve; });
    const paths: string[] = [];
    let requestSignal: AbortSignal | undefined;
    apiClient.defaults.adapter = async (config) => {
        paths.push(`${config.method} ${config.url}`);
        requestSignal = config.signal as AbortSignal | undefined;
        started();
        await gate;
        return response(config, imageResource("promoted"));
    };
    const pending = prepareTeamCanvasImageAsset(current, legacy, "resource:promoted");
    await began;
    setActiveUserScope("personal-fixture", { persist: false });
    setActiveUserScope(current.scope, { persist: false });
    expect(requestSignal?.aborted).toBe(true);
    release();
    await expect(pending).rejects.toThrow("作用域已切换");
    expect(paths).toEqual(["get /team/resources/promoted"]);
    expect(useAssetStore.getState().assets).toEqual([]);
});

test("素材登记途中切换作用域后不读取回执或写入新作用域", async () => {
    const legacy = imageAsset("image:legacy");
    let release!: () => void;
    let started!: () => void;
    const began = new Promise<void>((resolve) => { started = resolve; });
    const gate = new Promise<void>((resolve) => { release = resolve; });
    const paths: string[] = [];
    apiClient.defaults.adapter = async (config) => {
        paths.push(`${config.method} ${config.url}`);
        if (config.url === "/team/resources/promoted") return response(config, imageResource("promoted"));
        const id = (typeof config.data === "string" ? JSON.parse(config.data) : config.data).document.id;
        started();
        await gate;
        return response(config, { id });
    };
    const pending = prepareTeamCanvasImageAsset(current, legacy, "resource:promoted");
    await began;
    setActiveUserScope("personal-fixture", { persist: false });
    release();
    await expect(pending).rejects.toThrow("作用域已切换");
    expect(paths).toEqual(["get /team/resources/promoted", "post /team/assets"]);
    expect(useAssetStore.getState().assets).toEqual([]);
});

test("团队素材回读期间取消时不写入本地投影", async () => {
    const legacy = imageAsset("image:legacy");
    const controller = new AbortController();
    let release!: () => void;
    let started!: () => void;
    const began = new Promise<void>((resolve) => { started = resolve; });
    const gate = new Promise<void>((resolve) => { release = resolve; });
    let saved: ImageAsset | undefined;
    apiClient.defaults.adapter = async (config) => {
        if (config.url === "/team/resources/promoted") return response(config, imageResource("promoted"));
        if (config.url === "/team/assets") {
            saved = (typeof config.data === "string" ? JSON.parse(config.data) : config.data).document;
            return response(config, { id: saved!.id });
        }
        started();
        await gate;
        return response(config, saved);
    };
    const pending = prepareTeamCanvasImageAsset(current, legacy, "resource:promoted", controller.signal);
    await began;
    controller.abort();
    release();
    await expect(pending).rejects.toMatchObject({ name: "AbortError" });
    expect(useAssetStore.getState().assets).toEqual([]);
});

test("查看成员或已取消的插入不发起团队请求", async () => {
    let calls = 0;
    apiClient.defaults.adapter = async (config) => { calls += 1; return response(config, {}); };
    current.auth.member.role = "viewer";
    await expect(prepareTeamCanvasImageAsset(current, imageAsset(), "resource:image-a")).rejects.toThrow("不能编辑");
    current.auth.member.role = "editor";
    const controller = new AbortController();
    controller.abort();
    await expect(prepareTeamCanvasImageAsset(current, imageAsset(), "resource:image-a", controller.signal)).rejects.toThrow();
    expect(calls).toBe(0);
});
