import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { App } from "antd";
import { useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { MemoryRouter } from "react-router";

import { CanvasProjectSidebar, type CanvasProjectChapterPayload } from "@/components/canvas/canvas-project-sidebar";
import { compileCanvasStylePreset, defaultProjectStyleSelection } from "@/lib/canvas/canvas-style-system";
import { useCanvasStyleWorkflow } from "@/pages/canvas/use-canvas-style-workflow";
import type { CanvasPageUiStoreHook } from "@/stores/canvas/use-canvas-page-ui-store";
import type { CanvasNodeData } from "@/types/canvas";
import "@/styles/globals.css";
import "@/styles/workspace-product.css";

const pageUi = { getState: () => ({ setSelectedNodeIds() {}, setSelectedConnectionId() {}, setDialogNodeId() {} }) } as unknown as CanvasPageUiStoreHook;
const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });

function Fixture() {
    const [chapter, setChapter] = useState<CanvasProjectChapterPayload | null>(null);
    const [nodes, setNodes] = useState<CanvasNodeData[]>([]);
    const nodesRef = useRef<CanvasNodeData[]>([]);
    const selectedNodeIdsRef = useRef(new Set<string>());
    const [, setStylePickerOpen] = useState(false);
    const { applyCanvasStyleAsync } = useCanvasStyleWorkflow({ pageUi, canvasId: "personal-canvas", domainProjectId: "personal-project", nodesRef, selectedNodeIdsRef, getCanvasCenter: () => ({ x: 0, y: 0 }), setNodes, setStylePickerOpen });
    return <div style={{ display: "flex", height: "800px" }}>
        <CanvasProjectSidebar projectId="personal-project" onAddChapter={setChapter} onLocateStyle={() => {}} onOpenAssets={() => {}} />
        <main><button type="button" onClick={() => void applyCanvasStyleAsync(compileCanvasStylePreset(defaultProjectStyleSelection))}>应用个人画风</button><output data-testid="chapter">{chapter?.sourceText}</output><output data-testid="nodes">{nodes.map(node => node.title).join(",")}</output></main>
    </div>;
}

createRoot(document.getElementById("root")!).render(<QueryClientProvider client={queryClient}><App><MemoryRouter><Fixture /></MemoryRouter></App></QueryClientProvider>);
