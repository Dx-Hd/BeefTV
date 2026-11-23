import type LocalForage from "localforage";

import { restoreCanvasArchive, type CanvasArchiveRestoreHost } from "@/lib/canvas/canvas-archive-restore";
import { acquireTeamDrawingExportGuard } from "@/lib/canvas/canvas-drawing-guard";
import { resolveCanvasDrawingReference } from "@/lib/canvas/canvas-drawing-reference";
import { loadCanvasDrawing, loadCanvasDrawingPreview, loadCanvasDrawingRender, saveCanvasDrawing } from "@/lib/canvas/canvas-drawing-storage";
import { installLocalForageStoreFactoryForTests } from "@/lib/localforage-storage";
import { setActiveUserScope } from "@/lib/user-scope";
import { exportTeamCanvasArchive } from "@/services/team-canvas-export";
import { endTeamCanvasSession, startTeamCanvasSession } from "@/services/team-canvas-session";
import { flushCanvasStorePersistence, recordCanvasDocumentBase, useCanvasStore, type CanvasProject } from "@/stores/canvas/use-canvas-store";

const config = (window as unknown as { exportFixture: { role: "editor" | "viewer"; scenario: string; projects: CanvasProject[] } }).exportFixture;
const memory = new Map<string, unknown>();
let corruptDrawingPersist = false;
let drawingSaved = false;
let corruptionApplied = false;
let importSequence = 0;
installLocalForageStoreFactoryForTests((name) => ({
    ready: async () => undefined,
    getItem: async (key: string) => memory.get(`${name}\0${key}`) ?? null,
    setItem: async (key: string, value: unknown) => {
        if (corruptDrawingPersist && drawingSaved && name === "app_state" && key.startsWith("infinite-canvas:canvas_store:user:fixture-isolated-import-") && typeof value === "string") {
            const document = JSON.parse(value);
            const node = document.state.projects.flatMap((project: CanvasProject) => project.nodes).find((item: CanvasProject["nodes"][number]) => item.type === "drawing");
            if (node?.metadata?.drawingRevision) {
                node.metadata.drawingRevision += 100;
                value = JSON.stringify(document);
                corruptDrawingPersist = false;
                corruptionApplied = true;
            }
        }
        memory.set(`${name}\0${key}`, value);
        return value;
    },
    removeItem: async (key: string) => { memory.delete(`${name}\0${key}`); },
    keys: async () => [], length: async () => 0, iterate: async () => undefined,
}) as unknown as LocalForage);

const session = startTeamCanvasSession({ session: "fixture-private-token", member: { id: "member", teamId: "team", login: "fixture", displayName: "Fixture", role: config.role, active: true } }, "current");
setActiveUserScope(session.scope, { persist: false });
const current = config.projects[0];
useCanvasStore.setState({ projects: [current] });
recordCanvasDocumentBase(current, session.scope);
const live = { nodes: current.nodes, connections: current.connections, chatSessions: current.chatSessions, activeChatId: current.activeChatId };

let saveAttempts = 0;
const originalCreateObjectURL = URL.createObjectURL.bind(URL);
URL.createObjectURL = (value: Blob | MediaSource) => {
    if (value instanceof Blob && value.type === "application/zip") saveAttempts++;
    return originalCreateObjectURL(value);
};
(window as unknown as { getSaveAttempts: () => number }).getSaveAttempts = () => saveAttempts;

(window as unknown as { restoreDownloaded: (bytes: number[], corrupt?: boolean) => Promise<unknown> }).restoreDownloaded = async (bytes, corrupt = false) => {
    endTeamCanvasSession(session);
    window.history.replaceState(null, "", "/frame");
    setActiveUserScope(`fixture-isolated-import-${++importSequence}`, { persist: false });
    useCanvasStore.setState({ projects: [], folders: [] });
    await flushCanvasStorePersistence();
    corruptDrawingPersist = corrupt;
    drawingSaved = false;
    corruptionApplied = false;
    const media: string[] = [];
    const drawings = new Map<string, { snapshot: unknown; preview?: string; render?: string; pageId?: string; width?: number; height?: number; revision: number }>();
    const host: Partial<CanvasArchiveRestoreHost> = {
        usesCanonicalBackend: false,
        uploadMedia: async (blob) => {
            media.push(await blob.text());
            const id = `restored-${media.length}`;
            return { storageKey: `resource:${id}`, url: `/api/resources/${id}/file`, resourceId: id };
        },
        bindMediaAsset: async () => "restored-asset",
        saveDrawing: async (projectId, drawingId, engine, snapshot, previous, preview, render) => {
            const saved = await saveCanvasDrawing(projectId, drawingId, engine, snapshot, previous, preview, render);
            const storedPreview = await loadCanvasDrawingPreview(projectId, drawingId);
            const storedRender = await loadCanvasDrawingRender(projectId, drawingId);
            drawings.set(`${projectId}:${drawingId}`, { snapshot: saved.snapshot, preview: await storedPreview?.text(), render: await storedRender?.blob.text(), pageId: storedRender?.pageId, width: storedRender?.width, height: storedRender?.height, revision: saved.revision });
            drawingSaved = true;
            return saved;
        },
        loadDrawing: async (projectId, drawingId) => {
            const saved = await loadCanvasDrawing(projectId, drawingId);
            return saved ? { drawingId, revision: saved.revision, snapshot: saved.snapshot } : null;
        },
    };
    let result;
    try {
        result = await restoreCanvasArchive(new Blob([new Uint8Array(bytes)], { type: "application/zip" }), host);
    } catch (error) {
        if (!corrupt) throw error;
        const raw = memory.get(`app_state\0infinite-canvas:canvas_store:user:fixture-isolated-import-${importSequence}`);
        const durableProjects = typeof raw === "string" ? JSON.parse(raw).state.projects.length : -1;
        return { error: error instanceof Error ? error.message : "unknown", corruptionApplied, remainingProjects: useCanvasStore.getState().projects.length, durableProjects };
    }
    if (corrupt) throw new Error("损坏的绘图节点没有被持久化读回发现");
    const projects = result.projectIds.map((id) => useCanvasStore.getState().openProject(id)).filter((project): project is CanvasProject => Boolean(project));
    const importedProject = projects.find((project) => project.nodes?.some((node) => node.type === "drawing"));
    const node = importedProject?.nodes?.find((item) => item.type === "drawing");
    const metadata = node?.metadata;
    if (!importedProject?.id || !metadata?.drawingId || !metadata.drawingRevision || !metadata.drawingShapeCount) throw new Error("恢复后的绘图节点不完整");
    const image = {
        id: "fixture-reference", name: "恢复绘图", type: "image/png", dataUrl: "",
        source: { kind: "drawing" as const, drawingId: metadata.drawingId, revision: metadata.drawingRevision, shapeCount: metadata.drawingShapeCount },
    };
    const sourceRevision = config.projects[0].nodes.find((item) => item.type === "drawing")?.metadata?.drawingRevision;
    let staleRevisionRejected = false;
    try {
        await resolveCanvasDrawingReference(importedProject.id, { ...image, source: { ...image.source, revision: sourceRevision ?? 0 } });
    } catch {
        staleRevisionRejected = true;
    }
    const reference = await resolveCanvasDrawingReference(importedProject.id, image);
    const publishedRender = await loadCanvasDrawingRender(importedProject.id, metadata.drawingId);
    return { result, projects, media, drawings: [...drawings.values()], reference, renderRevision: publishedRender?.revision, publishedStorageKey: publishedRender?.storageKey, staleRevisionRejected };
};

function runExport(scope?: "current") {
    const status = document.getElementById("result")!;
    status.textContent = "running";
    const controller = new AbortController();
    void (async () => {
        const drawingGuard = config.scenario === "unguarded" ? undefined : await acquireTeamDrawingExportGuard(session.canvasId);
        try {
            return await exportTeamCanvasArchive(session, {
                readLive: () => live,
                assertTransactionIdle: () => undefined,
                ...(drawingGuard ? { assertDrawingIdle: (canvasId: string) => {
                    if (drawingGuard.canvasId !== canvasId) throw new Error("画板锁与画布不匹配");
                    drawingGuard.assertHeld();
                } } : {}),
            }, {
                scope,
                signal: controller.signal,
                onProgress: ({ phase }) => {
                    if (phase !== "saving") return;
                    if (config.scenario === "cancel") controller.abort();
                    if (config.scenario === "switch") setActiveUserScope("other-team", { persist: false });
                },
            });
        } finally {
            drawingGuard?.release();
        }
    })().then((result) => { status.textContent = result; }, (error: unknown) => {
        status.textContent = controller.signal.aborted || config.scenario === "switch" ? "interrupted" : `error:${error instanceof Error ? error.message : "unknown"}`;
    });
}

document.getElementById("export-current")!.addEventListener("click", () => runExport("current"));
document.getElementById("export-all")!.addEventListener("click", () => runExport());
document.getElementById("result")!.textContent = "ready";
