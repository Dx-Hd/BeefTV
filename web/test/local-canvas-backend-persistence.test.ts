import "./helpers/localforage-bun-memory";
import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { createCanvasBackendSaveQueue } from "../src/services/canvas-backend-save-queue";
import { getActiveUserScope } from "../src/lib/user-scope";

const repository = readFileSync(resolve(import.meta.dir, "../src/services/local-workspace-repository.ts"), "utf8");
const lifecycle = readFileSync(resolve(import.meta.dir, "../src/pages/canvas/use-canvas-project-lifecycle.ts"), "utf8");

test("desktop local canvas creation starts durable sync without waiting for cache flush", () => {
    const begin = repository.indexOf("export function beginLocalCanvasProject(");
    const sync = repository.indexOf("const saved = syncLocalCanvasProject(id);", begin);
    const returned = repository.indexOf("return { id, saved };", sync);
    expect(begin).toBeGreaterThan(-1);
    expect(sync).toBeGreaterThan(begin);
    expect(returned).toBeGreaterThan(sync);
    expect(repository.slice(begin, sync)).not.toContain("await flushCanvasStorePersistence();");
    expect(repository).toContain("const { id, saved } = beginLocalCanvasProject(title, projectId, initialContent, workspaceProjectId);");
    expect(repository).toContain("await saved;");
});

test("local canvas edits schedule and explicit saves await backend persistence", () => {
    expect(lifecycle).toContain("if (localMode) scheduleLocalCanvasBackendSync(projectId);");
    expect(lifecycle).toContain("if (localMode) await syncLocalCanvasProjectToBackend(projectId);");
    expect(repository).toContain("commitCanvasDocument");
});

test("explicit backend saves drain a scheduled write and serialize commits for the canvas", async () => {
    const id = "queue-serial-save";
    const firstStarted = Promise.withResolvers<void>();
    const firstRelease = Promise.withResolvers<void>();
    const commits: string[] = [];
    const queue = createCanvasBackendSaveQueue({
        isDeleting: () => false,
        async commit(canvasId) {
            commits.push(canvasId);
            if (commits.length === 1) {
                firstStarted.resolve();
                await firstRelease.promise;
            }
        },
    });
    const scope = getActiveUserScope();
    queue.schedule(id);
    const first = queue.sync(id);
    const second = queue.sync(id);
    try {
        await firstStarted.promise;
        expect(commits).toEqual([id]);
        expect(queue.pending(id, scope)).toBe(true);
        firstRelease.resolve();
        await Promise.all([first, second]);
        expect(commits).toEqual([id, id]);
        expect(queue.pending(id, scope)).toBe(false);
    } finally {
        firstRelease.resolve();
        queue.reset();
    }
});

test("canvas save summary never replaces the full node document", () => {
    expect(repository).toContain("type CanvasSaveSummary = Pick<CanvasProject");
    expect(repository).not.toContain("current.updatedAt === project.updatedAt ? saved");
    expect(repository).toContain("revision: saved.revision");
});

test("删除只发送一次带版本的请求，收到确认前保留原件，回收站保留完整快照", async () => {
    const { apiClient } = await import("@/services/api/request");
    const { deleteLocalCanvasProjects } = await import("@/services/local-workspace-repository");
    const { useCanvasStore } = await import("@/stores/canvas/use-canvas-store");
    const { useCanvasHistoryStore } = await import("@/stores/canvas/use-canvas-history-store");
    await useCanvasStore.persist.rehydrate();
    const id = useCanvasStore.getState().createProject("删除回执");
    useCanvasStore.setState(s => ({ projects: s.projects.map(p => p.id === id ? { ...p, revision: 4 } : p) }));
    const snapshot = useCanvasStore.getState().openProject(id)!;
    const adapter = apiClient.defaults.adapter;
    const calls: unknown[] = [];
    apiClient.defaults.adapter = async config => {
        calls.push([config.method, config.url, config.params]);
        expect(useCanvasStore.getState().openProject(id)).toEqual(snapshot);
        expect(useCanvasHistoryStore.getState().deletedProjects.some(p => p.id === id)).toBe(false);
        return { status: 200, statusText: "OK", headers: {}, config, data: { code: 0, data: { id, deleted: true } } };
    };
    try {
        const removed = await deleteLocalCanvasProjects([id, id]);
        expect(calls).toEqual([["delete", "/canvas-projects/" + id, { expectedRevision: 4 }]]);
        expect(removed).toEqual([snapshot]);
        expect(useCanvasStore.getState().openProject(id)).toBeFalsy();
        expect(useCanvasHistoryStore.getState().deletedProjects.find(p => p.id === id)?.project).toEqual(snapshot);
    } finally {
        apiClient.defaults.adapter = adapter;
        useCanvasHistoryStore.getState().removeDeletedHistoryItem(id);
    }
});
