import { App } from "antd";
import { useLayoutEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { setActiveUserScope } from "@/lib/user-scope";
import { useCanvasImageTools } from "@/pages/canvas/use-canvas-image-tools";
import { prepareTeamGenerationNode } from "@/pages/canvas/team-canvas-generation-executor";
import { loadTeamCanvasCatalog } from "@/services/team-canvas-models";
import { startTeamCanvasSession } from "@/services/team-canvas-session";
import { createCanvasPageUiStore } from "@/stores/canvas/use-canvas-page-ui-store";
import { useEffectiveConfig } from "@/stores/use-config-store";
import { CanvasNodeType, type CanvasConnection, type CanvasNodeData } from "@/types/canvas";

const session = startTeamCanvasSession({ session: "fixture-session", member: { id: "member", teamId: "team", login: "fixture", displayName: "Fixture", role: "editor", active: true } }, "canvas");
setActiveUserScope(session.scope, { persist: false });
const fixture: any = { calls: [], current: true };
(window as any).angleFixture = fixture;
const source: CanvasNodeData = { id: "source", type: CanvasNodeType.Image, title: "原图", position: { x: 0, y: 0 }, width: 200, height: 200, metadata: { storageKey: "resource:fixture-image", model: "fixture::image", status: "success" } };

function Harness() {
    const [nodes, setNodes] = useState<CanvasNodeData[]>([source]);
    const [connections, setConnections] = useState<CanvasConnection[]>([]);
    const nodesRef = useRef(nodes);
    const connectionsRef = useRef(connections);
    const [pageUi] = useState(createCanvasPageUiStore);
    const config = useEffectiveConfig();
    nodesRef.current = nodes;
    connectionsRef.current = connections;
    const tools = useCanvasImageTools({
        pageUi, projectId: "canvas", nodesRef, connectionsRef, setNodes, setConnections,
        setRunningNodeId: () => undefined,
        startGenerationRequest: () => new AbortController(), finishGenerationRequest: () => undefined, bindGenerationTask: () => undefined,
        beginMediaOperation: () => ({ isCurrent: () => fixture.current, wait: async <T,>(value: PromiseLike<T>) => { const result = await value; if (!fixture.current) throw new DOMException("Aborted", "AbortError"); return result; }, run: <T,>(action: () => T) => fixture.current ? action() : undefined }) as any,
        persistMediaNodes: async (nodes) => {
            fixture.persisted = structuredClone(nodes);
            return fixture.emptyPersist ? new Map() : new Map(nodes.map(node => [node.id, `asset-${node.id}`]));
        },
        generateTeamImage: (nodeId, prompt) => {
            const target = nodesRef.current.find(node => node.id === nodeId)!;
            const prepared = prepareTeamGenerationNode({ session, source: target, mode: "image", prompt, config, nodes: nodesRef.current, connections: connectionsRef.current, previousMayRetry: false });
            fixture.calls.push({ nodeId, prompt, references: prepared.references, preparedNodeId: prepared.nodeId, count: prepared.count, preparedNodes: structuredClone(prepared.nodes), nodes: structuredClone(nodesRef.current), connections: structuredClone(connectionsRef.current) });
            return new Promise<void>(resolve => { fixture.release = resolve; });
        },
        message: { error: (text: string) => { fixture.error = text; } } as any,
    });
    useLayoutEffect(() => {
        fixture.start = () => tools.generateAngleNode(source, { horizontalAngle: 45, pitchAngle: 0, cameraDistance: 4.8, wideAngle: false });
        fixture.startEmotion = () => tools.generateEmotionNode({ ...source, metadata: { ...source.metadata, content: "synthetic-image" } }, {} as any);
        fixture.startMask = (count = 1) => tools.maskEditImageNode(source, { prompt: "修改局部", generationConfig: { count: String(count) }, maskDataUrl: "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=" });
        fixture.addObstacles = () => setNodes((current) => [...current, { ...source, id: "right", position: { x: 296, y: 0 } }, { ...source, id: "below", position: { x: 0, y: 296 } }]);
        fixture.moveSource = () => setNodes((current) => current.map((node) => node.id === "source" ? { ...node, position: { x: 500, y: 500 } } : node));
        fixture.snapshot = () => ({ nodes, connections });
    });
    return <output data-testid="node-count">{nodes.length}</output>;
}

await loadTeamCanvasCatalog(session);
createRoot(document.getElementById("root")!).render(<App><Harness /></App>);
