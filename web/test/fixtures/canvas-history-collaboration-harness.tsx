import { App } from "antd";
import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";

import { createCanvasNode } from "../../src/lib/canvas/canvas-project-domain";
import { useCanvasHistory } from "../../src/pages/canvas/use-canvas-history";
import { createCanvasPageUiStore } from "../../src/stores/canvas/use-canvas-page-ui-store";
import { CanvasNodeType, type CanvasAssistantSession, type CanvasConnection, type CanvasNodeData } from "../../src/types/canvas";

const ui = createCanvasPageUiStore();
const base = { ...createCanvasNode(CanvasNodeType.Text, { x: 0, y: 0 }), id: "base" };
const local = { ...createCanvasNode(CanvasNodeType.Text, { x: 20, y: 0 }), id: "local" };
const remote = { ...createCanvasNode(CanvasNodeType.Text, { x: 40, y: 0 }), id: "remote" };
const appearance = { mode: "dark" as const };

function Fixture() {
    const [nodes, setNodes] = useState<CanvasNodeData[]>([base]);
    const [connections, setConnections] = useState<CanvasConnection[]>([]);
    const [chatSessions, setChatSessions] = useState<CanvasAssistantSession[]>([]);
    const [activeChatId, setActiveChatId] = useState<string | null>(null);
    const history = useCanvasHistory({ pageUi: ui, projectId: "fixture", projectLoaded: true, nodes, connections, chatSessions, activeChatId, canvasAppearance: appearance, backgroundMode: "dots", showImageInfo: true, setNodes, setConnections, setChatSessions, setActiveChatId, applyCanvasAppearance: () => {}, setBackgroundMode: () => {}, setShowImageInfo: () => {} });
    useEffect(() => {
        history.resetHistory({ nodes, connections, chatSessions, activeChatId, canvasAppearance: appearance, backgroundMode: "dots", showImageInfo: true });
    }, []);
    const addRemote = () => {
        const next = [...nodes, remote];
        history.adoptExternalSnapshot({ nodes: next, connections, chatSessions, activeChatId });
        setNodes(next);
    };
    const changeLocalRemotely = () => {
        const next = nodes.map((node) => node.id === "local" ? { ...node, title: "远程修改" } : node);
        history.adoptExternalSnapshot({ nodes: next, connections, chatSessions, activeChatId });
        setNodes(next);
    };
    const connectRemote = () => {
        const next = [...connections, { id: "remote-edge", fromNodeId: "base", toNodeId: "local" } as CanvasConnection];
        history.adoptExternalSnapshot({ nodes, connections: next, chatSessions, activeChatId });
        setConnections(next);
    };
    return <>
        <button onClick={() => setNodes((current) => [...current, local])}>本地添加</button>
        <button onClick={addRemote}>远程添加</button>
        <button onClick={changeLocalRemotely}>远程修改</button>
        <button onClick={connectRemote}>远程连接</button>
        <button onClick={() => setNodes((current) => current.map((node) => node.id === "base" ? { ...node, title: "后续编辑" } : node))}>后续编辑</button>
        <button onClick={history.undoCanvas}>撤销</button><button onClick={history.redoCanvas}>重做</button>
        <output id="state">{JSON.stringify({ nodes: nodes.map(({ id, title }) => ({ id, title })), connections: connections.map(({ id }) => id), history: history.historyState })}</output>
    </>;
}

createRoot(document.getElementById("root")!).render(<App><Fixture /></App>);
