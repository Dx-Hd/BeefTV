import { normalizeCanvasProjectGraph } from "@/lib/canvas/canvas-content";
import { http } from "@/services/api/request";
import { getTeamCanvasSession } from "@/services/team-canvas-session";
import type { CanvasProject } from "@/stores/canvas/use-canvas-store";

export async function readLocalCanvasProjectFromBackend(id: string): Promise<CanvasProject> {
    const team = getTeamCanvasSession();
    if (team) return (await import("@/services/team-canvas-repository")).readTeamCanvasProject(team, id);
    const response = await http.get<{ project: CanvasProject }>(`/canvas-projects/${encodeURIComponent(id)}`);
    if (!response.project) throw new Error("画布读取失败，请重试");
    return normalizeCanvasProjectGraph(response.project);
}
