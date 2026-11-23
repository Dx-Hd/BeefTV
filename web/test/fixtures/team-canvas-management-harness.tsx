import { App } from "antd";
import type LocalForage from "localforage";
import { useRef } from "react";
import { createRoot } from "react-dom/client";

import { installLocalForageStoreFactoryForTests } from "@/lib/localforage-storage";
import { setActiveUserScope } from "@/lib/user-scope";
import { useTeamCanvasManagement } from "@/pages/canvas/use-team-canvas-management";
import { startTeamCanvasSession } from "@/services/team-canvas-session";
import { recordCanvasDocumentBase, useCanvasStore, type CanvasProject } from "@/stores/canvas/use-canvas-store";
import { CanvasNodeType } from "@/types/canvas";

const memory = new Map<string, unknown>();
installLocalForageStoreFactoryForTests((name) => ({
    ready: async () => undefined,
    getItem: async (key: string) => memory.get(`${name}\0${key}`) ?? null,
    setItem: async (key: string, value: unknown) => { memory.set(`${name}\0${key}`, value); return value; },
    removeItem: async (key: string) => { memory.delete(`${name}\0${key}`); },
    keys: async () => [], length: async () => 0, iterate: async () => undefined,
}) as unknown as LocalForage);

const role = new URLSearchParams(location.search).get("role") === "viewer" ? "viewer" : "editor";
const session = startTeamCanvasSession({ session: "fixture-token", member: { id: "member", teamId: "team", login: "fixture", displayName: "Fixture", role, active: true } }, "source");
setActiveUserScope(session.scope, { persist: false });
const project: CanvasProject = {
    id: "source", title: "团队画布", revision: 1, createdAt: "fixture", updatedAt: "fixture",
    nodes: [{ id: "node", type: CanvasNodeType.Text, title: "文本", position: { x: 0, y: 0 }, width: 100, height: 100, metadata: { content: "保留内容", status: "success" } }],
    connections: [], chatSessions: [], activeChatId: null, backgroundMode: "grid", showImageInfo: false, viewport: { x: 0, y: 0, k: 1 }, directorScenes: [],
};
useCanvasStore.setState({ projects: [project] });
recordCanvasDocumentBase(project, session.scope);

function Harness() {
    const live = useRef({ nodes: project.nodes, connections: project.connections, chatSessions: project.chatSessions, activeChatId: project.activeChatId });
    const management = useTeamCanvasManagement(session, role === "viewer", { save: async () => true, readLive: () => live.current });
    return <main data-busy={String(management.busy)}>
        <div role="status">{management.feedback?.text}</div>
        <div data-testid="list-error">{management.listError}</div>
        <div data-testid="canvas-list">{management.canvases.map((item) => <button key={item.id} onClick={() => void management.switchCanvas(item.id)}>{item.title}</button>)}</div>
        {role !== "viewer" && <button onClick={() => void management.duplicateCanvas("source")}>复制当前画布</button>}
        <button onClick={() => { live.current = { ...live.current, nodes: project.nodes.map((node) => ({ ...node, title: "未保存编辑" })) }; }}>制造未保存编辑</button>
    </main>;
}

createRoot(document.getElementById("root")!).render(<App><Harness /></App>);
