import { setActiveUserScope } from "@/lib/user-scope";
import { createCanvasNode, createStoryboardRow } from "@/lib/canvas/canvas-project-domain";
import { executeTeamStoryboardFirstFrameVideos } from "@/pages/canvas/team-canvas-first-frame-video";
import { loadTeamCanvasCatalog, teamCanvasCatalog } from "@/services/team-canvas-models";
import { startTeamCanvasSession } from "@/services/team-canvas-session";
import { recordCanvasDocumentBase, useCanvasStore } from "@/stores/canvas/use-canvas-store";
import { teamCanvasModelConfig } from "@/stores/use-config-store";
import { CanvasNodeType, type CanvasConnection, type CanvasNodeData } from "@/types/canvas";

const session = startTeamCanvasSession({ session: "fixture", member: { id: "member", teamId: "team", login: "fixture", displayName: "Fixture", role: "editor", active: true } }, "chat-canvas");
setActiveUserScope(session.scope, { persist: false });
const script = createCanvasNode(CanvasNodeType.Script, { x: 0, y: 0 }, { storyboard: { rows: [createStoryboardRow(1, { id: "row", imageNodeId: "frame", videoMotionPrompt: "小船" })], visibleColumns: ["shotNumber"], referenceNodeIds: [] } });
script.id = "script";
const frame = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { content: "/api/team/resources/frame/file", storageKey: "resource:frame", status: "success" });
frame.id = "frame";
const nodesRef: { current: CanvasNodeData[] } = { current: [script, frame] };
const connectionsRef: { current: CanvasConnection[] } = { current: [] };
let chatSessions = [{ id: "chat", title: "初始聊天", messages: [], createdAt: "fixture", updatedAt: "fixture" }];
let activeChatId: string | null = "chat";
const project = { id: "chat-canvas", title: "聊天画布", revision: 1, createdAt: "fixture", updatedAt: "fixture", nodes: nodesRef.current, connections: connectionsRef.current, chatSessions, activeChatId, backgroundMode: "grid" as const, showImageInfo: false, viewport: { x: 0, y: 0, k: 1 }, directorScenes: [] };
useCanvasStore.setState({ projects: [project] });
recordCanvasDocumentBase(project, session.scope);
const status = document.getElementById("status")!;
let savedScopeProject = project;
(window as any).editChat = (title: string, id: string) => { chatSessions = [{ ...chatSessions[0], id, title }]; activeChatId = id; };
(window as any).liveChat = () => ({ chatSessions, activeChatId });
(window as any).editGraph = () => {
    nodesRef.current = nodesRef.current.map((node) => node.id === "script" ? { ...node, title: "恢复期间节点草稿" } : node);
    connectionsRef.current = [...connectionsRef.current, { id: "draft-edge", fromNodeId: "frame", toNodeId: "script" }];
};
(window as any).liveGraph = () => ({ nodes: nodesRef.current, connections: connectionsRef.current });
(window as any).storeCanvas = () => useCanvasStore.getState().openProject(session.canvasId);
(window as any).switchChatScope = () => {
    savedScopeProject = useCanvasStore.getState().openProject(session.canvasId)!;
    setActiveUserScope("other-team", { persist: false });
    useCanvasStore.setState({ projects: [{ ...project, title: "其他团队同编号画布", nodes: [], connections: [], chatSessions: [{ id: "other", title: "其他团队草稿", messages: [], createdAt: "fixture", updatedAt: "fixture" }], activeChatId: "other" }] });
};
(window as any).restoreChatScope = () => { setActiveUserScope(session.scope, { persist: false }); useCanvasStore.setState({ projects: [savedScopeProject] }); };

async function setup() {
    await loadTeamCanvasCatalog(session);
    const config = teamCanvasModelConfig(teamCanvasCatalog(session));
    document.getElementById("generate")!.addEventListener("click", () => {
        status.textContent = "working";
        void executeTeamStoryboardFirstFrameVideos({
            session, scriptNodeId: "script", rowIds: ["row"], config, nodesRef, connectionsRef,
            readLiveCanvasContent: () => ({ nodes: nodesRef.current, connections: connectionsRef.current, chatSessions, activeChatId }),
            setNodes: (value) => { nodesRef.current = typeof value === "function" ? value(nodesRef.current) : value; },
            setConnections: (value) => { connectionsRef.current = typeof value === "function" ? value(connectionsRef.current) : value; },
            signal: new AbortController().signal,
            confirm: async () => { status.textContent = "quote"; return new Promise<boolean>((resolve) => { (window as any).answerFirstFrameQuote = resolve; }); },
        }).then((result) => { status.textContent = result.recovered ? "recovered" : result.submitted ? "submitted" : "cancelled"; })
            .catch((error: unknown) => { status.textContent = `error:${error instanceof Error ? error.message : String(error)}`; });
    });
    status.textContent = "ready";
}
void setup().catch((error: unknown) => { status.textContent = `setup-error:${error instanceof Error ? error.message : String(error)}`; });
