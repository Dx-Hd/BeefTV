import { createRef } from "react";
import { createRoot } from "react-dom/client";

import { CanvasNodeContent, InactiveVideoPreview } from "@/components/canvas/canvas-node-content";
import { canvasThemes } from "@/lib/canvas-theme";
import { setWorkspaceStorageScope } from "@/lib/user-scope";
import { clearTeamResourceCache } from "@/services/resource-blob-cache";
import { endTeamCanvasSession, getTeamCanvasSession, startTeamCanvasSession } from "@/services/team-canvas-session";
import { CanvasNodeType, type CanvasNodeData } from "@/types/canvas";

const container = document.createElement("div");
container.dataset.test = "drawing-preview";
container.style.cssText = "width:400px;height:300px";
document.body.append(container);
const root = createRoot(container);

export function start(memberId: string, token = memberId) {
    const auth = { session: `fixture-${token}`, member: { id: memberId, teamId: "preview-team", login: memberId, displayName: memberId, role: "editor" as const, active: true } };
    const session = startTeamCanvasSession(auth, "preview-canvas");
    setWorkspaceStorageScope(session.scope, { persist: false });
}

export function end() {
    const session = getTeamCanvasSession();
    if (!session) return;
    clearTeamResourceCache(session);
    endTeamCanvasSession(session);
}

export function show(source: string, drawingId?: string, storageKey?: string) {
    const node: CanvasNodeData = {
        id: "preview-node", type: CanvasNodeType.Drawing, title: "预览绘图",
        position: { x: 0, y: 0 }, width: 400, height: 300,
        metadata: { drawingId, drawingPreviewUrl: source, drawingPreviewStorageKey: storageKey, drawingRevision: 1 },
    };
    root.render(<CanvasNodeContent node={node} theme={canvasThemes.light} drawingProjectId="preview-canvas" isEditingContent={false} textareaRef={createRef()} isBatchRoot={false} batchCount={0} batchExpanded={false} batchOpening={false} batchRecovering={false} mentionReferences={[]} onContentChange={() => {}} onStopEditing={() => {}} />);
}

export function showVideo(personal = false) {
    const node: CanvasNodeData = {
        id: "preview-video", type: CanvasNodeType.Video, title: "视频",
        position: { x: 0, y: 0 }, width: 320, height: 180,
        metadata: personal ? { content: "/personal-video.mp4" } : { content: "/api/resources/video/file", storageKey: "resource:video" },
    };
    root.render(<InactiveVideoPreview node={node} theme={canvasThemes.light} onPlay={() => {}} hoverEnabled={false} />);
}
