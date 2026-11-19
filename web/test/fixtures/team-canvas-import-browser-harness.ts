import type LocalForage from "localforage";

import { acquireTeamDrawingExportGuard } from "@/lib/canvas/canvas-drawing-guard";
import { resolveCanvasDrawingReference } from "@/lib/canvas/canvas-drawing-reference";
import { installLocalForageStoreFactoryForTests } from "@/lib/localforage-storage";
import { setActiveUserScope } from "@/lib/user-scope";
import { exportTeamCanvasArchive } from "@/services/team-canvas-export";
import { getTeamCanvasImportStatus, prepareTeamCanvasImport, submitTeamCanvasImport, type TeamCanvasImportIntent } from "@/services/team-canvas-import";
import { endTeamCanvasSession, startTeamCanvasSession } from "@/services/team-canvas-session";
import { recordCanvasDocumentBase, useCanvasStore, type CanvasProject } from "@/stores/canvas/use-canvas-store";

const fixture = (window as unknown as { importFixture: { token: string; teamId: string; memberId: string; role: "editor" | "viewer"; project: CanvasProject } }).importFixture;
const memory = new Map<string, unknown>();
installLocalForageStoreFactoryForTests((name) => ({
    ready: async () => undefined,
    getItem: async (key: string) => memory.get(`${name}\0${key}`) ?? null,
    setItem: async (key: string, value: unknown) => { memory.set(`${name}\0${key}`, value); return value; },
    removeItem: async (key: string) => { memory.delete(`${name}\0${key}`); },
    keys: async () => [], length: async () => 0, iterate: async () => undefined,
}) as unknown as LocalForage);
const auth = { session: fixture.token, member: { id: fixture.memberId, teamId: fixture.teamId, login: "fixture", displayName: "Fixture", role: fixture.role, active: true } };
let session = startTeamCanvasSession(auth, fixture.project.id);
setActiveUserScope(session.scope, { persist: false });
useCanvasStore.setState({ projects: [fixture.project] });
recordCanvasDocumentBase(fixture.project, session.scope);
(window as unknown as { resolveRestoredDrawing: (projectId: string, drawingId: string, revision: number, shapeCount: number) => Promise<unknown> }).resolveRestoredDrawing = async (projectId, drawingId, revision, shapeCount) => {
    endTeamCanvasSession(session);
    session = startTeamCanvasSession(auth, projectId);
    setActiveUserScope(session.scope, { persist: false });
    return resolveCanvasDrawingReference(projectId, { id: "reference", name: "导入绘图", type: "image/png", dataUrl: "", source: { kind: "drawing", drawingId, revision, shapeCount } });
};
let intent: TeamCanvasImportIntent | undefined;
let selectedArchive: Blob | undefined;
(window as unknown as { selectDownloadedArchive: (bytes: number[]) => void }).selectDownloadedArchive = (bytes) => { selectedArchive = new Blob([new Uint8Array(bytes)], { type: "application/zip" }); };
const status = document.getElementById("status")!;

function showError(error: unknown) {
    status.textContent = `error:${error instanceof Error ? error.message : "unknown"}`;
}

document.getElementById("export")!.addEventListener("click", () => {
    void (async () => {
        status.textContent = "working";
        const guard = await acquireTeamDrawingExportGuard(session.canvasId);
        try {
            const project = fixture.project;
            const result = await exportTeamCanvasArchive(session, {
                readLive: () => ({ nodes: project.nodes, connections: project.connections, chatSessions: project.chatSessions, activeChatId: project.activeChatId }),
                assertTransactionIdle: () => undefined,
                assertDrawingIdle: (canvasId) => { if (canvasId !== guard.canvasId) throw new Error("画布锁不匹配"); guard.assertHeld(); },
            }, { scope: "current" });
            status.textContent = result;
        } finally { guard.release(); }
    })().catch(showError);
});

document.getElementById("import")!.addEventListener("click", () => {
    void (async () => {
        status.textContent = "working";
        const response = selectedArchive ? undefined : await fetch("/fixture.zip");
        if (response && !response.ok) throw new Error("fixture missing");
        intent = await prepareTeamCanvasImport(session, selectedArchive || await response!.blob());
        const result = await submitTeamCanvasImport(session, intent);
        (window as unknown as { importResult: unknown }).importResult = result;
        status.textContent = "committed";
    })().catch(showError);
});

document.getElementById("check")!.addEventListener("click", () => {
    void (async () => {
        if (!intent) throw new Error("没有导入操作");
        const result = await getTeamCanvasImportStatus(session, intent);
        (window as unknown as { importResult: unknown }).importResult = result;
        status.textContent = result.status;
    })().catch(showError);
});
status.textContent = "ready";
