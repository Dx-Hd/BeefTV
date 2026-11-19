import { afterEach, expect, test } from "bun:test";
import type { InternalAxiosRequestConfig } from "axios";

import { acquireTeamDrawingExportGuard, acquireTeamDrawingOperation, assertTeamDrawingIdle } from "@/lib/canvas/canvas-drawing-guard";
import { loadCanvasDrawing, replaceCanvasDrawingStoresForTests, resetCanvasDrawingStorageForTests, saveCanvasDrawing } from "@/lib/canvas/canvas-drawing-storage";
import { getActiveUserScope, setActiveUserScope } from "@/lib/user-scope";
import { apiClient } from "@/services/api/request";
import { endTeamCanvasSession, startTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";

function store<T>() {
    const entries = new Map<string, T>();
    return {
        getItem: async (key: string) => entries.get(key) ?? null,
        setItem: async (key: string, value: T) => { entries.set(key, value); return value; },
        removeItem: async (key: string) => { entries.delete(key); },
    };
}

function deferred<T = void>() {
    let resolve!: (value: T | PromiseLike<T>) => void;
    const promise = new Promise<T>(done => { resolve = done; });
    return { promise, resolve };
}

function reply(config: InternalAxiosRequestConfig, drawing: unknown) {
    return { config, status: 200, statusText: "OK", headers: {}, data: { code: 0, msg: "", data: { drawing } } };
}

const previousAdapter = apiClient.defaults.adapter;
const previousScope = getActiveUserScope();
let session: TeamCanvasSession | undefined;

function enter(id = "member") {
    if (session) endTeamCanvasSession(session);
    session = startTeamCanvasSession({ session: `fixture-${id}`, member: { id, teamId: "team", login: id, displayName: id, role: "editor", active: true } }, "canvas");
    setActiveUserScope(session.scope, { persist: false });
}

afterEach(() => {
    if (session) endTeamCanvasSession(session);
    session = undefined;
    apiClient.defaults.adapter = previousAdapter;
    setActiveUserScope(previousScope, { persist: false });
    resetCanvasDrawingStorageForTests();
});

test("绘图编辑和保存期间不能导出，导出锁会阻止新写入", async () => {
    enter();
    replaceCanvasDrawingStoresForTests({ documents: store(), previews: store(), renders: store() });
    const editor = acquireTeamDrawingOperation("canvas");
    expect(() => assertTeamDrawingIdle("canvas")).toThrow("正在编辑");
    expect(() => acquireTeamDrawingExportGuard("canvas")).toThrow("正在编辑");
    const releaseEditor = await editor;
    releaseEditor();
    const started = deferred();
    const finish = deferred();
    let writes = 0;
    apiClient.defaults.adapter = async (config) => {
        writes += 1;
        const body = typeof config.data === "string" ? JSON.parse(config.data) : config.data;
        started.resolve();
        await finish.promise;
        return reply(config, { ...body.drawing, revision: 1, createdAt: "fixture", updatedAt: "fixture" });
    };
    const saving = saveCanvasDrawing("canvas", "drawing", "excalidraw", { elements: [{ id: "shape" }] }, null);
    expect(() => acquireTeamDrawingExportGuard("canvas")).toThrow("正在编辑");
    await started.promise;
    expect(() => acquireTeamDrawingExportGuard("canvas")).toThrow("正在编辑");
    finish.resolve();
    await saving;
    const guard = await acquireTeamDrawingExportGuard("canvas");
    try {
        guard.assertHeld();
        expect(() => assertTeamDrawingIdle("canvas")).toThrow("正在编辑");
        await expect(saveCanvasDrawing("canvas", "drawing", "excalidraw", { elements: [] }, null)).rejects.toThrow("正在导出");
        expect(writes).toBe(1);
        expect(() => acquireTeamDrawingOperation("canvas")).toThrow("正在导出");
        expect(() => acquireTeamDrawingExportGuard("other")).toThrow("画布已切换");
    } finally {
        guard.release();
    }
    expect(() => guard.assertHeld()).toThrow("导出锁无效或已释放");
    assertTeamDrawingIdle("canvas");
});

test("导出读取持有凭据，提前释放也会等待在途读取结束", async () => {
    enter();
    replaceCanvasDrawingStoresForTests({ documents: store(), previews: store(), renders: store() });
    const started = deferred();
    const finish = deferred();
    apiClient.defaults.adapter = async (config) => {
        started.resolve();
        await finish.promise;
        return reply(config, { drawingId: "drawing", engine: "excalidraw", revision: 1, snapshot: { elements: [{ id: "remote" }] }, shapeCount: 1, pageCount: 1, createdAt: "fixture", updatedAt: "fixture" });
    };
    const guard = await acquireTeamDrawingExportGuard("canvas");
    const reading = loadCanvasDrawing("canvas", "drawing", guard);
    await started.promise;
    guard.release();
    expect(() => guard.assertHeld()).toThrow("导出锁无效或已释放");
    expect(() => acquireTeamDrawingOperation("canvas")).toThrow("正在导出");
    finish.resolve();
    expect((await reading)?.snapshot).toEqual({ elements: [{ id: "remote" }] });
    const release = await acquireTeamDrawingOperation("canvas");
    release();
});

test("导出锁不能跨会话或跨画布使用", async () => {
    enter("first");
    const guard = await acquireTeamDrawingExportGuard("canvas");
    try {
        expect(() => acquireTeamDrawingOperation("other", guard)).toThrow("画布已切换");
        enter("second");
        expect(() => guard.assertHeld()).toThrow("团队已切换");
        expect(() => acquireTeamDrawingOperation("canvas", guard)).toThrow("导出锁无效或已释放");
    } finally {
        guard.release();
    }
});
