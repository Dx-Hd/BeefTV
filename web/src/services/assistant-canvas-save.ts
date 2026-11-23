import { flushCanvasStorePersistence } from "@/stores/canvas/use-canvas-store";
import { hasUnconfirmedCanvasEdits, syncLocalCanvasProjectToBackend } from "@/services/local-workspace-repository";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";

export async function saveCanvasForAssistant(canvasId: string, team?: TeamCanvasSession) {
    if (team) requireCurrentTeamCanvasSession(team);
    await flushCanvasStorePersistence();
    if (team) requireCurrentTeamCanvasSession(team);
    await syncLocalCanvasProjectToBackend(canvasId);
    if (team) requireCurrentTeamCanvasSession(team);
    if (hasUnconfirmedCanvasEdits(canvasId)) throw new Error("画布还有未保存的修改，请保存成功后再发送消息。");
}
