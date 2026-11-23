import { useState } from "react";
import { createRoot } from "react-dom/client";
import { MemoryRouter } from "react-router";
import { QueryClientProvider } from "@tanstack/react-query";
import { App, ConfigProvider } from "antd";
import { CanvasNodePromptPanel } from "../../src/components/canvas/canvas-node-prompt-panel";
import { appQueryClient } from "../../src/lib/query-client";
import { buildCanvasResourceReferences } from "../../src/lib/canvas/canvas-resource-references";
import { replaceCanvasNodeReference } from "../../src/lib/canvas/canvas-reference-replace";
import { writeCanvasNodePrompt } from "../../src/lib/canvas/canvas-node-prompt";
import { useCanvasThemeStore } from "../../src/stores/canvas/use-canvas-theme-store";
import { useConfigStore } from "../../src/stores/use-config-store";
import { CanvasNodeType, type CanvasConnection, type CanvasNodeData } from "../../src/types/canvas";
import { h3AspectConfig } from "./h3-aspect-config";

useCanvasThemeStore.setState({ active: true, theme: "dark" });
useConfigStore.getState().replaceConfig(h3AspectConfig());
const picture = (color: string) => `data:image/svg+xml,${encodeURIComponent(`<svg xmlns="http://www.w3.org/2000/svg" width="160" height="90"><rect width="160" height="90" fill="${color}"/></svg>`)}`;
const initialNodes: CanvasNodeData[] = [
    { id: "old", type: CanvasNodeType.Image, title: "旧参考图", position: { x: 0, y: 0 }, width: 160, height: 90, metadata: { content: picture("#768a9c") } },
    { id: "new", type: CanvasNodeType.Image, title: "新参考图", position: { x: 0, y: 150 }, width: 160, height: 90, metadata: { content: picture("#a87d58") } },
    { id: "video", type: CanvasNodeType.Video, title: "视频", position: { x: 220, y: 0 }, width: 360, height: 200, metadata: { composerContent: "人物走过 @[node:old]", prompt: "人物走过 @[node:old]", size: "9:16" } },
];
const initialConnections: CanvasConnection[] = [{ id: "edge", fromNodeId: "old", toNodeId: "video" }];

function Harness() {
    const [graph, setGraph] = useState({ nodes: initialNodes, connections: initialConnections });
    const node = graph.nodes.find((item) => item.id === "video")!;
    const references = buildCanvasResourceReferences(graph.nodes, graph.connections, node.id);
    return <main style={{ width: 700, margin: "100px auto" }}>
        <CanvasNodePromptPanel
            projectId="fixture-project"
            node={node}
            isRunning={false}
            mentionReferences={references}
            referenceNodes={graph.nodes}
            referenceConnections={graph.connections}
            onPromptChange={(_id, prompt) => setGraph((current) => ({ ...current, nodes: current.nodes.map((item) => item.id === "video" ? writeCanvasNodePrompt(item, prompt) : item) }))}
            onConfigChange={(_id, patch) => setGraph((current) => ({ ...current, nodes: current.nodes.map((item) => item.id === "video" ? { ...item, metadata: { ...item.metadata, ...patch } } : item) }))}
            onGenerate={() => {}}
            onAddReference={(_id, reference) => reference}
            onReplaceReference={(id, oldReference, source) => setGraph((current) => replaceCanvasNodeReference(current.nodes, current.connections, id, oldReference, source))}
        />
        <output data-testid="graph">{JSON.stringify(graph)}</output>
    </main>;
}

createRoot(document.getElementById("root")!).render(<ConfigProvider><App><MemoryRouter><QueryClientProvider client={appQueryClient}><Harness /></QueryClientProvider></MemoryRouter></App></ConfigProvider>);
