import { sameCanvasDocument } from "@/lib/canvas/canvas-content";
import { rebaseCanvasDocumentThreeWay, settleInFlightGenerationOverlay } from "@/lib/canvas/canvas-document-rebase";
import { getActiveUserScope } from "@/lib/user-scope";
import { normalizeTeamCanvasProject } from "@/services/team-canvas-document";
import { getTeamCanvasSession } from "@/services/team-canvas-session";
import { canvasDocumentBase, type CanvasProject } from "@/stores/canvas/use-canvas-store";

export function selectPreferredCanvasProject(local: CanvasProject | null | undefined, backend: CanvasProject, scope = getActiveUserScope()) {
    if (!local) return backend;
    const recorded = canvasDocumentBase(local.id, scope);
    const team = getTeamCanvasSession();
    const comparableLocal = team ? normalizeTeamCanvasProject(local) : local;
    const comparableBackend = team ? normalizeTeamCanvasProject(backend) : backend;
    const comparableBase = team && recorded ? normalizeTeamCanvasProject(recorded.snapshot) : recorded?.snapshot;
    if (recorded) {
        if ((local.revision ?? 0) <= recorded.revision || sameCanvasDocument(comparableLocal, comparableBase) || sameCanvasDocument(comparableLocal, comparableBackend)) return backend;
        return local;
    }
    if ((local.revision ?? 0) < (backend.revision ?? 0) || sameCanvasDocument(comparableLocal, comparableBackend)) return backend;
    return local;
}

export function remoteRebaseConflicts(base: CanvasProject | null, live: CanvasProject, remote: CanvasProject) {
    if (getTeamCanvasSession()) {
        base = base && normalizeTeamCanvasProject(base);
        live = normalizeTeamCanvasProject(live);
        remote = normalizeTeamCanvasProject(remote);
    }
    if (sameCanvasDocument(live, remote)) return false;
    if (!base) return true;
    if (sameCanvasDocument(live, base)) return false;
    const settled = settleInFlightGenerationOverlay({ base, local: live, remote });
    return rebaseCanvasDocumentThreeWay({ base, local: settled, remote }).conflict;
}
