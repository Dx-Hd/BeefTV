import { afterEach, beforeEach, expect, test } from "bun:test";
import type { InternalAxiosRequestConfig } from "axios";
import type LocalForage from "localforage";

import { installLocalForageStoreFactoryForTests } from "@/lib/localforage-storage";
import { setActiveUserScope } from "@/lib/user-scope";
import { createZip } from "@/lib/zip";
import { apiClient } from "@/services/api/request";
import { getTeamCanvasImportStatus, prepareAnotherTeamCanvasImport, prepareTeamCanvasImport, submitTeamCanvasImport } from "@/services/team-canvas-import";
import { endTeamCanvasSession, startTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";

const oldWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
const oldNavigator = Object.getOwnPropertyDescriptor(globalThis, "navigator");
const oldAdapter = apiClient.defaults.adapter;
let session: TeamCanvasSession;
let memory: Map<string, unknown>;
let requests: Array<{ method?: string; url?: string; authorization?: string }>;

beforeEach(() => {
    memory = new Map();
    requests = [];
    const windowObject: Record<string, unknown> = { location: { href: "http://127.0.0.1:4318/team.html", origin: "http://127.0.0.1:4318", search: "" }, localStorage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined } };
    windowObject.parent = windowObject;
    Object.defineProperty(globalThis, "window", { configurable: true, writable: true, value: windowObject });
    Object.defineProperty(globalThis, "navigator", { configurable: true, writable: true, value: { locks: { request: async (_name: string, fn: () => Promise<unknown>) => fn() } } });
    installLocalForageStoreFactoryForTests((name) => ({
        ready: async () => undefined,
        getItem: async (key: string) => memory.get(`${name}\0${key}`) ?? null,
        setItem: async (key: string, value: unknown) => { memory.set(`${name}\0${key}`, value); return value; },
        removeItem: async (key: string) => { memory.delete(`${name}\0${key}`); },
        keys: async () => [], length: async () => 0, iterate: async () => undefined,
    }) as unknown as LocalForage);
    session = startTeamCanvasSession({ session: "fixture-private-token", member: { id: "member", teamId: "team", login: "fixture", displayName: "Fixture", role: "editor", active: true } }, "current");
    setActiveUserScope(session.scope, { persist: false });
    apiClient.defaults.adapter = async (config: InternalAxiosRequestConfig) => {
        requests.push({ method: config.method, url: config.url, authorization: String(config.headers.Authorization || "") });
        return { config, status: 200, statusText: "OK", headers: {}, data: JSON.stringify({ code: 0, msg: "ok", data: { status: "committed", projectIds: ["new-canvas"], assetIds: ["new-asset"], resourceIds: [] } }) };
    };
});

afterEach(() => {
    endTeamCanvasSession(session);
    installLocalForageStoreFactoryForTests();
    apiClient.defaults.adapter = oldAdapter;
    setActiveUserScope("guest", { persist: false });
    if (oldWindow) Object.defineProperty(globalThis, "window", oldWindow); else Reflect.deleteProperty(globalThis, "window");
    if (oldNavigator) Object.defineProperty(globalThis, "navigator", oldNavigator); else Reflect.deleteProperty(globalThis, "navigator");
});

async function archive(options: { nodeType?: string; missingAssetFile?: boolean; roleAsset?: string } = {}) {
    const png = Uint8Array.from(atob("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aP9sAAAAASUVORK5CYII="), (char) => char.charCodeAt(0));
    const assetFile = { storageKey: "resource:media", path: "assets/media.png", mimeType: "image/png", bytes: png.byteLength };
    const projectFile = { ...assetFile, path: "projects/media.png" };
    const data = { app: "infinite-canvas", version: 4, exportedAt: "fixture", projects: [{
        project: { id: "source", title: "画布", nodes: [{ id: "node", type: options.nodeType || "image", title: "图片", position: { x: 0, y: 0 }, width: 100, height: 100, metadata: { assetId: "asset", storageKey: "resource:media", content: "/api/team/resources/media/file" } }], connections: [] },
        files: [projectFile],
    }] };
    const sidecar = { version: 1, assets: [{ document: { id: "asset", kind: options.roleAsset || "image", teamRevision: "a".repeat(64), data: { storageKey: "resource:media" } }, files: [assetFile] }] };
    return createZip([
        { name: "projects.json", data: JSON.stringify(data) }, { name: "team-assets.json", data: JSON.stringify(sidecar) },
        { name: "projects/media.png", data: png }, ...(options.missingAssetFile ? [] : [{ name: "assets/media.png", data: png }]),
    ]);
}

test("同一团队成员和归档复用操作身份并通过团队接口提交和核对", async () => {
    const file = await archive();
    const first = await prepareTeamCanvasImport(session, file);
    const retry = await prepareTeamCanvasImport(session, file);
    expect(first.operationId).toBe(retry.operationId);
    expect(first.digest).toBe(retry.digest);
    expect([...memory.values()].some((value) => String(value).includes("fixture-private-token"))).toBe(false);
    expect((await submitTeamCanvasImport(session, first)).projectIds).toEqual(["new-canvas"]);
    expect((await getTeamCanvasImportStatus(session, retry)).status).toBe("committed");
    expect(requests.map((item) => item.method)).toEqual(["post", "get"]);
    expect(requests.every((item) => item.url?.startsWith("/team/canvas-imports/") && item.authorization === "Bearer fixture-private-token")).toBe(true);
    const copy = await prepareAnotherTeamCanvasImport(session, first);
    expect(copy.operationId).not.toBe(first.operationId);
    expect((await prepareTeamCanvasImport(session, file)).operationId).toBe(copy.operationId);
});

test("未完成的原操作不能被重建，其他团队成员使用不同操作身份", async () => {
    const file = await archive();
    const first = await prepareTeamCanvasImport(session, file);
    apiClient.defaults.adapter = async (config: InternalAxiosRequestConfig) => ({ config, status: 200, statusText: "OK", headers: {}, data: JSON.stringify({ code: 0, msg: "ok", data: { status: "staging" } }) });
    await expect(prepareAnotherTeamCanvasImport(session, first)).rejects.toThrow("原导入尚未完成");
    expect((await prepareTeamCanvasImport(session, file)).operationId).toBe(first.operationId);
    endTeamCanvasSession(session);
    session = startTeamCanvasSession({ session: "other-fixture-token", member: { id: "other-member", teamId: "other-team", login: "other", displayName: "Other", role: "editor", active: true } }, "current");
    setActiveUserScope(session.scope, { persist: false });
    expect((await prepareTeamCanvasImport(session, file)).operationId).not.toBe(first.operationId);
});

test("导入成功但暂存未清理时保留原操作编号", async () => {
    const file = await archive();
    const first = await prepareTeamCanvasImport(session, file);
    apiClient.defaults.adapter = async (config: InternalAxiosRequestConfig) => ({ config, status: 200, statusText: "OK", headers: {}, data: JSON.stringify({ code: 0, msg: "ok", data: { status: "committed", projectIds: ["new-canvas"], hasStaging: true } }) });
    await expect(prepareAnotherTeamCanvasImport(session, first)).rejects.toThrow("临时文件尚未确认清理");
    expect((await prepareTeamCanvasImport(session, file)).operationId).toBe(first.operationId);
});

test("查看成员、资源缺失或超出支持范围均不提交", async () => {
    await expect(prepareTeamCanvasImport(session, await archive({ missingAssetFile: true }))).rejects.toThrow("团队素材");
    await expect(prepareTeamCanvasImport(session, await archive({ nodeType: "unsupported" }))).rejects.toThrow("仅支持文字");
    await expect(prepareTeamCanvasImport(session, await archive({ roleAsset: "model" }))).rejects.toThrow("仅支持文字");
    endTeamCanvasSession(session);
    session = startTeamCanvasSession({ session: "fixture-private-token", member: { id: "member", teamId: "team", login: "fixture", displayName: "Fixture", role: "viewer", active: true } }, "current");
    setActiveUserScope(session.scope, { persist: false });
    await expect(prepareTeamCanvasImport(session, await archive())).rejects.toThrow("查看成员不能导入");
    expect(requests).toHaveLength(0);
});
