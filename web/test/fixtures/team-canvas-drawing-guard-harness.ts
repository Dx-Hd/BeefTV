import { acquireTeamDrawingExportGuard, acquireTeamDrawingOperation, type TeamDrawingExportGuard } from "@/lib/canvas/canvas-drawing-guard";
import { setActiveUserScope } from "@/lib/user-scope";
import { endTeamCanvasSession, startTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";

let session: TeamCanvasSession;
let editor: (() => void) | undefined;
let exportGuard: TeamDrawingExportGuard | undefined;
let exportRead: (() => void) | undefined;

export function initialize(member: string) {
    session = startTeamCanvasSession({ session: `fixture-${member}`, member: { id: member, teamId: "shared-team", login: member, displayName: member, role: "editor", active: true } }, "shared-canvas");
    setActiveUserScope(session.scope, { persist: false });
}

export async function startEditor() {
    editor = await acquireTeamDrawingOperation("shared-canvas");
}

export function endEditor() {
    editor?.();
    editor = undefined;
}

export async function startExport(canvasId = "shared-canvas") {
    exportGuard = await acquireTeamDrawingExportGuard(canvasId);
}

export function assertExport() {
    if (!exportGuard) throw new Error("缺少导出锁");
    exportGuard.assertHeld();
}

export async function startExportRead() {
    if (!exportGuard) throw new Error("缺少导出锁");
    exportRead = await acquireTeamDrawingOperation("shared-canvas", exportGuard);
}

export function endExport() {
    exportGuard?.release();
}

export function endExportRead() {
    exportRead?.();
    exportRead = undefined;
}

export function endSession() {
    endTeamCanvasSession(session);
}
