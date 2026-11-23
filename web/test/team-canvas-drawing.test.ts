import { afterEach, describe, expect, test } from "bun:test";
import axios, { type InternalAxiosRequestConfig } from "axios";

import { getActiveUserScope, setActiveUserScope } from "@/lib/user-scope";
import { loadCanvasDrawing, loadCanvasDrawingPreview, loadCanvasDrawingRender, peekCanvasDrawingCacheForTests, removeCanvasDrawing, replaceCanvasDrawingStoresForTests, resetCanvasDrawingStorageForTests, saveCanvasDrawing, type CanvasDrawingSnapshot } from "@/lib/canvas/canvas-drawing-storage";
import { apiClient } from "@/services/api/request";
import { deleteCanvasDrawing, getCanvasDrawing, type CanvasDrawingRecord } from "@/services/api/workspace-data";
import { endTeamCanvasSession, startTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";

function memoryStore<T>(items: Map<string, T>) {
    return {
        getItem: async (key: string) => items.get(key) ?? null,
        setItem: async (key: string, value: T) => { items.set(key, value); return value; },
        removeItem: async (key: string) => { items.delete(key); },
    };
}

function envelope(config: InternalAxiosRequestConfig, data: unknown) {
    return { config, status: 200, statusText: "OK", headers: {}, data: { code: 0, msg: "", data } };
}

function failure(config: InternalAxiosRequestConfig, status: number, message: string): never {
    throw new axios.AxiosError(message, "ERR_BAD_REQUEST", config, undefined, { config, status, statusText: "Error", headers: {}, data: { code: status, msg: message } });
}

function snapshot(id: string) {
    return { elements: [{ id, isDeleted: false }] };
}

const originalAdapter = apiClient.defaults.adapter;
const originalScope = getActiveUserScope();
let current: TeamCanvasSession | undefined;

function enter(member: string, role: "editor" | "viewer" = "editor") {
    if (current) endTeamCanvasSession(current);
    current = startTeamCanvasSession({ session: `fixture-${member}`, member: { id: member, teamId: "drawing-team", login: member, displayName: member, role, active: true } }, "canvas");
    setActiveUserScope(current.scope, { persist: false });
    return current;
}

afterEach(() => {
    if (current) endTeamCanvasSession(current);
    current = undefined;
    apiClient.defaults.adapter = originalAdapter;
    setActiveUserScope(originalScope, { persist: false });
    resetCanvasDrawingStorageForTests();
});

describe("团队画布绘图", () => {
    test("共享绘图、认证资源、并发草稿和禁止删除", async () => {
        const documents = new Map<string, unknown>();
        const previews = new Map<string, Blob>();
        const renders = new Map<string, never>();
        replaceCanvasDrawingStoresForTests({ documents: memoryStore(documents), previews: memoryStore(previews), renders: memoryStore(renders) });
        const resources = new Map<string, Blob>();
        const requests: string[] = [];
        let remote: CanvasDrawingRecord | undefined;
        apiClient.defaults.adapter = async (config) => {
            const method = String(config.method).toLowerCase();
            const path = String(config.url);
            requests.push(`${method} ${path}`);
            expect(config.headers.get("Authorization")).toBe(`Bearer ${current?.auth.session}`);
            if (path === "/team/resources" && method === "post") {
                const file = (config.data as FormData).get("file") as File;
                const id = file.name.includes("preview") ? "preview" : "render";
                resources.set(id, file);
                expect(String(config.headers.get("X-Idempotency-Key"))).toMatch(/^canvas-drawing-(preview|render):sha256:/);
                return envelope(config, { id, kind: "image", status: "ready", mimeType: "image/png", size: file.size, width: 8, height: 8, durationMs: 0, createdAt: "fixture" });
            }
            const resource = path.match(/^\/team\/resources\/([^/]+)\/file$/);
            if (resource && method === "get") {
                const blob = resources.get(resource[1]);
                if (!blob) return failure(config, 404, "资源不存在");
                return { config, status: 200, statusText: "OK", headers: {}, data: blob };
            }
            if (path !== "/team/canvases/canvas/drawings/sketch") throw new Error(`unexpected ${method} ${path}`);
            if (method === "get") return remote ? envelope(config, { drawing: structuredClone(remote) }) : failure(config, 404, "画板不存在");
            if (method === "delete") return failure(config, 409, "团队绘图暂不能删除");
            if (method === "put") {
                const body = typeof config.data === "string" ? JSON.parse(config.data) : config.data;
                const drawing = body.drawing as CanvasDrawingRecord;
                if (drawing.revision !== (remote?.revision ?? 0)) return failure(config, 409, "绘图已被其他成员修改");
                remote = { ...drawing, revision: drawing.revision + 1, createdAt: "fixture", updatedAt: "fixture" };
                return envelope(config, { drawing: structuredClone(remote) });
            }
            throw new Error(`unexpected ${method} ${path}`);
        };

        const first = enter("first");
        expect(await loadCanvasDrawing("canvas", "sketch")).toBeNull();
        const created = await saveCanvasDrawing("canvas", "sketch", "excalidraw", snapshot("original"), null, new Blob(["preview"], { type: "image/png" }), { blob: new Blob(["render"], { type: "image/png" }), pageId: "page", width: 8, height: 8, mimeType: "image/png", background: "white" });
        expect(created.revision).toBe(1);
        expect(remote?.render?.storageKey).toBe("resource:render");

        const second = enter("second");
        const secondVersion = await loadCanvasDrawing("canvas", "sketch");
        expect(secondVersion?.snapshot).toEqual(snapshot("original"));
        expect(await (await loadCanvasDrawingPreview("canvas", "sketch"))?.text()).toBe("preview");
        expect(await (await loadCanvasDrawingRender("canvas", "sketch"))?.blob.text()).toBe("render");
        expect(requests).toContain("get /team/resources/preview/file");
        expect(requests).toContain("get /team/resources/render/file");

        enter("first");
        const firstVersion = await loadCanvasDrawing("canvas", "sketch");
        const updated = await saveCanvasDrawing("canvas", "sketch", "excalidraw", snapshot("first-update"), firstVersion);
        expect(updated.revision).toBe(2);
        enter("second");
        await expect(saveCanvasDrawing("canvas", "sketch", "excalidraw", snapshot("second-draft"), secondVersion)).rejects.toMatchObject({ status: 409 });
        const reloaded = await loadCanvasDrawing("canvas", "sketch");
        expect(reloaded?.snapshot).toEqual(snapshot("second-draft"));
        expect(reloaded?.revision).toBe(1);
        const beforeRetry = requests.filter(item => item.startsWith("put ")).length;
        await expect(saveCanvasDrawing("canvas", "sketch", "excalidraw", snapshot("second-draft-edited"), reloaded)).rejects.toMatchObject({ status: 409 });
        expect(requests.filter(item => item.startsWith("put ")).length).toBe(beforeRetry);
        expect(remote?.snapshot).toEqual(snapshot("first-update"));
        const beforeDelete = structuredClone(await peekCanvasDrawingCacheForTests("canvas", "sketch", second.scope));
        await expect(removeCanvasDrawing("canvas", "sketch")).rejects.toThrow("暂不能删除");
        expect(await peekCanvasDrawingCacheForTests("canvas", "sketch", second.scope)).toEqual(beforeDelete);
        await expect(deleteCanvasDrawing("canvas", "sketch")).rejects.toMatchObject({ status: 409 });
        const draft = await peekCanvasDrawingCacheForTests("canvas", "sketch", second.scope) as { draft: { document: CanvasDrawingSnapshot } };
        expect(draft.draft.document.snapshot).toEqual(snapshot("second-draft-edited"));

        enter("viewer", "viewer");
        const view = await loadCanvasDrawing("canvas", "sketch");
        expect(view?.snapshot).toEqual(snapshot("first-update"));
        expect(await (await loadCanvasDrawingPreview("canvas", "sketch"))?.text()).toBe("preview");
        await expect(saveCanvasDrawing("canvas", "sketch", "excalidraw", snapshot("viewer"), view)).rejects.toMatchObject({ status: 403 });
        await expect(deleteCanvasDrawing("canvas", "sketch")).rejects.toThrow("查看成员");
        await expect(getCanvasDrawing("other-canvas", "sketch")).rejects.toThrow("画布已切换");
        expect(requests.every(item => item.includes(" /team/"))).toBe(true);
        expect(first.scope).not.toBe(second.scope);
    });

    test("团队会话切换期间的保存不误报成功且保留原草稿", async () => {
        const documents = new Map<string, unknown>();
        replaceCanvasDrawingStoresForTests({ documents: memoryStore(documents), previews: memoryStore(new Map()), renders: memoryStore(new Map()) });
        const first = enter("first");
        let started!: () => void;
        let release!: () => void;
        const entered = new Promise<void>(resolve => { started = resolve; });
        const gate = new Promise<void>(resolve => { release = resolve; });
        apiClient.defaults.adapter = async (config) => {
            const body = typeof config.data === "string" ? JSON.parse(config.data) : config.data;
            started();
            await gate;
            return envelope(config, { drawing: { ...body.drawing, revision: 1, createdAt: "fixture", updatedAt: "fixture" } });
        };
        const pending = saveCanvasDrawing("canvas", "sketch", "excalidraw", snapshot("keep-on-switch"), null);
        await entered;
        enter("second");
        release();
        await expect(pending).rejects.toThrow("团队已切换");
        const cache = await peekCanvasDrawingCacheForTests("canvas", "sketch", first.scope) as { draft: { document: CanvasDrawingSnapshot } };
        expect(cache.draft.document.snapshot).toEqual(snapshot("keep-on-switch"));
    });

    test("团队绘图回执必须对应请求的绘图和版本", async () => {
        enter("first");
        apiClient.defaults.adapter = async (config) => envelope(config, { drawing: { drawingId: "wrong", engine: "excalidraw", revision: 1 } });
        await expect(getCanvasDrawing("canvas", "sketch")).rejects.toThrow("团队绘图回执无效");
    });
});
