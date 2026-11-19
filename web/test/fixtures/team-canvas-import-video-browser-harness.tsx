import { createElement, createRef } from "react";
import { createRoot } from "react-dom/client";
import { CanvasNodeContent } from "@/components/canvas/canvas-node-content";
import { CanvasProjectWorldLayers } from "@/pages/canvas/canvas-project-world-layers";
import { exportCanvasProjects, openCanvasArchive } from "@/lib/canvas/canvas-export";
import { setMediaBlob } from "@/services/file-storage";
import { setImageBlob } from "@/services/image-storage";
import { NestedInteractionHarness } from "./team-canvas-nested-interaction-harness";
import { canvasThemes } from "@/lib/canvas-theme";
import { setActiveUserScope } from "@/lib/user-scope";
import { getTeamCanvasImportStatus, prepareTeamCanvasImport, submitTeamCanvasImport, type TeamCanvasImportIntent } from "@/services/team-canvas-import";
import { exportTeamCanvasArchive } from "@/services/team-canvas-export";
import { commitTeamCanvasProject, readTeamCanvasProject } from "@/services/team-canvas-repository";
import { endTeamCanvasSession, startTeamCanvasSession } from "@/services/team-canvas-session";
import { recordCanvasDocumentBase, useCanvasStore } from "@/stores/canvas/use-canvas-store";

const fixture = (window as any).importFixture;
const auth = { session: fixture.token, member: { id: fixture.memberId, teamId: fixture.teamId, login: "fixture", displayName: "Fixture", role: fixture.role, active: true } };
let session = startTeamCanvasSession(auth, "fixture");
setActiveUserScope(session.scope, { persist: false });
let intent: TeamCanvasImportIntent | undefined;
let result: any;
let selectedArchive: Blob | undefined;
let importedCanvas: any;
const personalProject = { id: "personal-canvas", title: "嵌套分组", nodes: [
    { id: "outer", type: "frame", title: "外层", position: { x: 50, y: 50 }, width: 600, height: 500, metadata: {} },
    { id: "group", type: "frame", title: "内层", parentId: "outer", position: { x: 130, y: 130 }, width: 300, height: 200, metadata: {} },
    { id: "text", type: "text", title: "文本", parentId: "group", position: { x: 150, y: 180 }, width: 100, height: 100, metadata: { content: "个人归档" } },
], connections: [], viewport: { x: 0, y: 0, k: 1 }, chatSessions: [], directorScenes: [] };
(window as any).selectPersonalArchive = (bytes: number[]) => { selectedArchive = new Blob([new Uint8Array(bytes)], { type: "application/zip" }); };
let personalMediaProject: any;
(window as any).preparePersonalMedia = async () => {
    const response = await fetch("/fixture.zip?format=personal-media");
    const archive = await openCanvasArchive(await response.blob());
    const item = archive.data.projects[0];
    personalMediaProject = item.project;
    for (const entry of item.files) {
        const blob = archive.files.get(entry.path);
        if (!blob) throw new Error("fixture media missing");
        const typed = blob.slice(0, blob.size, entry.mimeType);
        if (entry.storageKey.startsWith("image:")) await setImageBlob(entry.storageKey, typed);
        else await setMediaBlob(entry.storageKey, typed);
    }
};
document.getElementById("export-personal-media")!.addEventListener("click", () => {
    void exportCanvasProjects([personalMediaProject], "个人媒体", { includeLocalDrawings: false }).catch(showError);
});
const status = document.getElementById("status")!;
const root = createRoot(document.getElementById("canvas-node")!);
const showError = (error: unknown) => { status.textContent = `error:${error instanceof Error ? error.message : String(error)}`; };
document.getElementById("export-team-media")!.addEventListener("click", () => { void (async () => {
    if (!importedCanvas) throw new Error("missing imported canvas");
    status.textContent = "working";
    const document = importedCanvas;
    if (session.canvasId !== document.id) {
        endTeamCanvasSession(session);
        session = startTeamCanvasSession(auth, document.id);
        setActiveUserScope(session.scope, { persist: false });
    }
    useCanvasStore.setState({ projects: [document] });
    recordCanvasDocumentBase(document, session.scope);
    const saved = await exportTeamCanvasArchive(session, {
        readLive: () => ({ nodes: document.nodes, connections: document.connections, chatSessions: document.chatSessions, activeChatId: document.activeChatId }),
        assertTransactionIdle: () => {},
    }, { scope: "current" });
    status.textContent = saved;
})().catch(showError); });
for (const [id, project] of [["export-personal", () => personalProject], ["export-imported", () => importedCanvas]] as const) {
    document.getElementById(id)!.addEventListener("click", () => {
        void exportCanvasProjects([project() as any], "分组画布", { includeLocalDrawings: false }).catch(showError);
    });
}

(document.getElementById("import")!).addEventListener("click", () => { void (async () => {
    status.textContent = "working";
    const response = selectedArchive ? undefined : await fetch(`/fixture.zip${window.location.search}`);
    if (response && !response.ok) throw new Error("fixture missing");
    intent = await prepareTeamCanvasImport(session, selectedArchive || await response!.blob());
    result = await submitTeamCanvasImport(session, intent);
    (window as any).importResult = result;
    status.textContent = "committed";
})().catch(showError); });
(document.getElementById("check")!).addEventListener("click", () => { void (async () => {
    if (!intent) throw new Error("missing operation");
    result = await getTeamCanvasImportStatus(session, intent);
    (window as any).importResult = result;
    status.textContent = result.status;
})().catch(showError); });
(window as any).renderImportedVideo = async () => {
    if (!result?.projectIds?.length) throw new Error("missing result");
    const response = await fetch(`/api/team/canvases/${encodeURIComponent(result.projectIds[0])}`);
    if (!response.ok) throw new Error(`canvas status ${response.status}`);
    const document = (await response.json()).data;
    const node = document.nodes.find((item: any) => item.type === "video");
    if (!node) throw new Error("video node missing");
    endTeamCanvasSession(session);
    session = startTeamCanvasSession(auth, result.projectIds[0]);
    setActiveUserScope(session.scope, { persist: false });
    importedCanvas = document;
    root.render(createElement(CanvasNodeContent, { node, theme: canvasThemes.dark, mediaActive: true, isEditingContent: false, textareaRef: createRef<HTMLTextAreaElement>(), isBatchRoot: false, batchCount: 0, batchExpanded: false, batchOpening: false, batchRecovering: false, onContentChange: () => {}, onStopEditing: () => {}, mentionReferences: [] }));
    return node;
};
(window as any).renderImportedMedia = async (type: "image" | "audio") => {
    if (!result?.projectIds?.length) throw new Error("missing result");
    const response = await fetch(`/api/team/canvases/${encodeURIComponent(result.projectIds[0])}`);
    if (!response.ok) throw new Error(`canvas status ${response.status}`);
    const document = (await response.json()).data;
    const node = document.nodes.find((item: any) => item.type === type);
    if (!node) throw new Error("media node missing");
    endTeamCanvasSession(session);
    session = startTeamCanvasSession(auth, result.projectIds[0]);
    setActiveUserScope(session.scope, { persist: false });
    root.render(createElement(CanvasNodeContent, { node, theme: canvasThemes.dark, mediaActive: true, isEditingContent: false, textareaRef: createRef<HTMLTextAreaElement>(), isBatchRoot: false, batchCount: 0, batchExpanded: false, batchOpening: false, batchRecovering: false, onContentChange: () => {}, onStopEditing: () => {}, mentionReferences: [] }));
    return node;
};
(window as any).renderImportedGroups = async () => {
    if (!result?.projectIds?.length) throw new Error("missing result");
    const response = await fetch(`/api/team/canvases/${encodeURIComponent(result.projectIds[0])}`);
    if (!response.ok) throw new Error(`canvas status ${response.status}`);
    const document = (await response.json()).data;
    importedCanvas = document;
    const nodes = document.nodes;
    const nodeById = new Map(nodes.map((node: any) => [node.id, node]));
    const frameChildrenById = new Map<string, any[]>();
    for (const node of nodes) if (node.parentId) frameChildrenById.set(node.parentId, [...(frameChildrenById.get(node.parentId) || []), node]);
    const noop = () => {};
    const ref = createRef<HTMLDivElement>();
    const props = { containerRef: ref, projectId: result.projectIds[0], readOnly: false, viewportScale: 1,
        displayConnections: [], readOnlyConnections: [], selectedConnectionId: null, relatedConnectionIds: new Set(), scriptScrollTopById: {},
        connectingParams: null, mouseWorld: { x: 0, y: 0 }, connectionTargetNodeId: null, connectionApproach: null,
        nodeById, visibleNodes: nodes, nodeStackOrder: [], frameChildrenById, linkedFolderPreviewNodesById: new Map(), dragPreview: null,
        selectedNodeIds: new Set(), activeMediaNodeId: null, onActiveMediaNodeChange: noop, frameDropTargetId: null, relatedNodeIds: new Set(), activeNodeId: null,
        selectionBox: null, batchChildCountById: new Map(), collapsingBatchIds: new Set(), openingBatchIds: new Set(), batchMotionById: new Map(),
        showImageInfo: false, reduceMediaEffects: false, resourceReferenceByNodeId: new Map(), mentionReferencesByNodeId: new Map(),
        selectedNodeBounds: null, batchSourceNodeIds: [], batchConnectionPreview: null, selectionBoundsElementRef: ref,
        renderCanvasNodeContent: (node: any) => createElement("span", null, node.title), onConnectionSelect: noop, onConnectionContextMenu: noop,
        onNodeMouseDown: noop, onNodeHoverStart: noop, onNodeHoverEnd: noop, onConnectStart: noop, onNodeResize: noop,
        onToggleFrame: noop, onFolderStyleChange: noop, onFolderThemeChange: noop, onNodeTitleChange: noop, onNodeContextMenu: noop,
        onNodeContentChange: noop, onToggleBatch: noop, onSetBatchPrimary: noop, onRetry: noop, onReloadResource: noop,
        onOpenTaskDetails: noop, onOpenVersions: noop, onViewImage: noop, onReplaceMedia: noop, onOpenTextEditor: noop, onOpenDrawing: noop,
        onStartBatchConnection: noop };
    root.render(createElement(CanvasProjectWorldLayers, props as any));
    return nodes;
};
(window as any).mountNestedInteraction = () => {
    if (!importedCanvas) throw new Error("no imported canvas");
    root.render(createElement(NestedInteractionHarness, { initialNodes: importedCanvas.nodes }));
};
(window as any).saveNestedInteraction = async () => {
    if (!importedCanvas?.id || !Number.isSafeInteger(importedCanvas.revision)) throw new Error("no imported canvas revision");
    if (session.canvasId !== importedCanvas.id) {
        endTeamCanvasSession(session);
        session = startTeamCanvasSession(auth, importedCanvas.id);
        setActiveUserScope(session.scope, { persist: false });
    }
    const state = (window as any).nestedState();
    const previousRevision = importedCanvas.revision;
    importedCanvas = await commitTeamCanvasProject(session, { ...importedCanvas, nodes: state.nodes, connections: state.rawConnections }, previousRevision);
    return { id: importedCanvas.id, revision: importedCanvas.revision, previousRevision };
};
(window as any).reopenNestedInteraction = async (id: string) => {
    endTeamCanvasSession(session);
    session = startTeamCanvasSession(auth, id);
    setActiveUserScope(session.scope, { persist: false });
    importedCanvas = await readTeamCanvasProject(session, id);
    root.render(createElement(NestedInteractionHarness, { initialNodes: importedCanvas.nodes, initialConnections: importedCanvas.connections }));
    return importedCanvas;
};
status.textContent = "ready";
