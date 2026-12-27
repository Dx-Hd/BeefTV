import { DEFAULT_CANVAS_BACKGROUND_MODE } from "@/lib/canvas/canvas-appearance";
import { normalizeCanvasProjectGraph } from "@/lib/canvas/canvas-content";
import type { CanvasDocumentDelta } from "@/services/canvas-document-delta";
import { patchTeamCanvas, saveTeamCanvas, teamCanvas, type TeamCanvas } from "@/services/api/team-member";
import { normalizeTeamCanvasProject } from "@/services/team-canvas-document";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import type { CanvasProject } from "@/stores/canvas/use-canvas-store";

export async function readTeamCanvasProject(session: TeamCanvasSession, id: string): Promise<CanvasProject> {
    requireCurrentTeamCanvasSession(session);
    if (id !== session.canvasId) throw new Error("请从团队页面打开其他画布");
    const opening = session.openingDocument;
    delete session.openingDocument;
    const document = opening ?? await teamCanvas(session.auth.session, id);
    requireCurrentTeamCanvasSession(session);
    if (document.id !== id || !Number.isSafeInteger(document.revision) || (document.revision ?? 0) < 1) {
        throw new Error("团队画布数据不完整，请刷新后重试");
    }
    const project = document as TeamCanvas & Partial<CanvasProject>;
    return normalizeTeamCanvasProject(normalizeCanvasProjectGraph({
        ...project,
        id: document.id,
        title: document.title || "未命名画布",
        createdAt: project.createdAt || "",
        updatedAt: project.updatedAt || "",
        nodes: project.nodes || [],
        connections: project.connections || [],
        chatSessions: project.chatSessions || [],
        activeChatId: project.activeChatId || null,
        backgroundMode: project.backgroundMode || DEFAULT_CANVAS_BACKGROUND_MODE,
        showImageInfo: project.showImageInfo || false,
        viewport: project.viewport || { x: 0, y: 0, k: 1 },
        directorScenes: project.directorScenes || [],
    }));
}

export async function commitTeamCanvasProject(session: TeamCanvasSession, project: CanvasProject, revision: number,
    change?: { operationId: string; delta?: CanvasDocumentDelta }) {
    requireCurrentTeamCanvasSession(session);
    if (project.id !== session.canvasId || session.auth.member.role === "viewer") throw new Error("当前团队会话不能编辑此画布");
    if (change?.delta) {
        if (!change.operationId || !Number.isSafeInteger(revision) || revision < 1) throw new Error("团队画布提交标识或版本无效");
        const saved = await patchTeamCanvas(session.auth.session, project.id, revision, change.operationId, change.delta);
        requireCurrentTeamCanvasSession(session);
        if (saved.opId !== change.operationId || saved.result?.canvasId !== project.id ||
            saved.revision !== revision + 1 || saved.result.revision !== saved.revision) {
            throw new Error("团队画布增量回执不匹配，已保留本地编辑");
        }
        return { ...project, revision: saved.revision, updatedAt: saved.result.updatedAt ?? project.updatedAt };
    }
    const document: Record<string, unknown> = { ...normalizeTeamCanvasProject(project, true) };
    delete document.id;
    delete document.revision;
    delete document.projectId;
    delete document.createdAt;
    delete document.updatedAt;
    delete document.remoteContentHash;
    const result = await saveTeamCanvas(session.auth.session, project.id, revision, document as Pick<CanvasProject, "title" | "nodes" | "connections">);
    requireCurrentTeamCanvasSession(session);
    if (result.document.id !== project.id || !Number.isSafeInteger(result.document.revision) || (result.document.revision ?? 0) <= revision) {
        throw new Error("团队画布保存回执无效，请刷新后核对");
    }
    return result.document;
}
