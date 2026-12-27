import { useRef, useState, type ComponentProps } from "react";
import { createRoot } from "react-dom/client";
import { App, ConfigProvider } from "antd";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { getAntThemeConfig } from "@/lib/app-theme";
import { createStoryboardRow } from "@/lib/canvas/canvas-project-domain";
import { syncBoundStoryboardNodesForRows } from "@/lib/canvas/canvas-storyboard-materializer";
import { CanvasProjectNodeContent } from "@/pages/canvas/canvas-project-node-content";
import { createCanvasMediaOperation } from "@/pages/canvas/canvas-media-operation";
import { useCanvasOwnerLifetime } from "@/pages/canvas/canvas-owner-epoch";
import { useCanvasVideoTools, type UseCanvasVideoToolsOptions } from "@/pages/canvas/use-canvas-video-tools";
import { CanvasNodeType, type CanvasConnection, type CanvasNodeData, type StoryboardRow } from "@/types/canvas";

const noop = () => {};
const queries = new QueryClient();
const pageUi = { getState: () => ({ setSelectedNodeIds: noop, setSelectedConnectionId: noop, setDialogNodeId: noop, setScriptScrollTopById: noop }) };
const small = location.search.includes("small");
const count = small ? 3 : 100;
const dark = location.search.includes("dark");

function fixture() {
    const rows = Array.from({ length: count }, (_, i) => createStoryboardRow(i + 1, {
        id: "r" + i, videoNodeId: "v" + i, videoMotionPrompt: "保留运镜" + i,
    }));
    const board: CanvasNodeData = {
        id: "board", type: CanvasNodeType.Script, title: "分镜清单", width: 920, height: 550, position: { x: 0, y: 0 },
        metadata: { storyboard: { rows, referenceNodeIds: [], visibleColumns: [] }, workflowKind: "storyboard" },
    };
    const videos: CanvasNodeData[] = rows.map((r, i) => ({
        id: r.videoNodeId!, title: "视频" + (i + 1), type: CanvasNodeType.Video, width: 160, height: 90,
        position: { x: 1050, y: -i * 120 },
        metadata: i >= 98 ? { status: "error" } : {
            status: "success", content: "blob:" + r.videoNodeId, storageKey: "resource:" + r.videoNodeId, taskId: "t" + i,
            shotIndex: count - i, durationMs: 3200, hasAudio: i % 2 === 0, videoTrimStartMs: 200, videoTrimEndMs: 3400,
            ...(i === 0 && small ? { versionOfNodeId: "v0", versionLabel: "A", versionPrimary: true } : {}),
        },
    }));
    if (small) videos.push({ ...videos[0], id: "alternative", metadata: { ...videos[0].metadata, content: "blob:alt", storageKey: "resource:alt", taskId: "t-alt", versionLabel: "B", versionPrimary: false } });
    return [board, ...videos.reverse()];
}

const media = {
    submissions: 0, uploads: 0, saves: 0,
    calls: [] as Array<Array<{ id: string; storageKey: string; durationMs: number; hasAudio: boolean }>>,
    pause: false, failSave: false, release: noop,
    async merge(inputs: typeof media.calls[number]) {
        this.calls.push(inputs);
        if (this.pause) await new Promise<void>((resolve) => { this.release = resolve; });
        return new Blob(["encoded"], { type: "video/mp4" });
    },
    async store() {
        const key = "merged" + ++this.uploads;
        return { url: "blob:" + key, storageKey: "resource:" + key, mimeType: "video/mp4", width: 160, height: 90 };
    },
};
const generate = () => { media.submissions++; };

function Harness() {
    const [nodes, setNodes] = useState(fixture);
    const [connections, setConnections] = useState<CanvasConnection[]>([]);
    const [projectId, setProjectId] = useState("original");
    const [readOnly, setReadOnly] = useState(false);
    const nodesRef = useRef(nodes), connectionsRef = useRef(connections), projectIdRef = useRef(projectId);
    const selectedNodeIdsRef = useRef(new Set(["board"]));
    nodesRef.current = nodes;
    connectionsRef.current = connections;
    projectIdRef.current = projectId;
    const { lifetime, mountedRef } = useCanvasOwnerLifetime(projectId);
    const { message, modal } = App.useApp();
    const mediaTools = useCanvasVideoTools({
        nodesRef, connectionsRef, selectedNodeIdsRef, projectId, projectIdRef, setNodes, setConnections, pageUi, message, modal,
        beginMediaOperation: () => createCanvasMediaOperation(lifetime, projectId, () => projectIdRef.current, () => mountedRef.current),
        persistMediaNodes: async ([node]: CanvasNodeData[], links: CanvasConnection[]) => {
            if (media.failSave) throw new Error("模拟保存失败");
            if (links.length !== new Set(node.metadata?.videoMergeSourceNodeIds).size) throw new Error("保存漏掉来源连接");
            media.saves++;
            return new Map([[node.id, "asset-" + node.id]]);
        },
    } as unknown as UseCanvasVideoToolsOptions);
    const changeRows = (apply: (rows: StoryboardRow[]) => StoryboardRow[]) => setNodes((previous) => {
        const board = previous[0];
        const rows = board.metadata!.storyboard!.rows;
        return syncBoundStoryboardNodesForRows(board, rows, apply(rows), previous, connectionsRef.current);
    });
    const props = {
        node: nodes[0], projectId, readOnly, viewportScale: 1, document: { nodesRef, connectionsRef, connections },
        dialogs: {}, renderModel: { mentionReferencesByNodeId: new Map() },
        generation: {
            generateScriptVideos: generate, createAndGenerateScriptVideos: generate, generateScriptImages: generate, generateScriptRows: generate,
            updateScriptRow: (_id: string, rowId: string, patch: Partial<StoryboardRow>) => changeRows((rows) => rows.map((row) => row.id === rowId ? { ...row, ...patch } : row)),
            removeScriptRow: (_id: string, rowId: string) => changeRows((rows) => rows.filter((row) => row.id !== rowId)),
        },
        nodeEditor: { handleConfigNodeChange: noop, handleNodeResize: noop }, connectionController: {}, uploads: {}, workflowInstances: {}, mediaTools, pageUi,
    } as unknown as ComponentProps<typeof CanvasProjectNodeContent>;
    Object.assign(window, { media, cuts: {
        outputs: nodes.filter((n) => n.metadata?.videoComposition), rows: nodes[0].metadata!.storyboard!.rows,
        fill: () => setNodes((items) => items.map((n) => ["v98", "v99"].includes(n.id) ? { ...n, metadata: { status: "success", content: "blob:" + n.id, storageKey: "resource:" + n.id } } : n)),
        reorder: () => changeRows((rows) => [...rows].reverse()),
        move: () => setNodes((items) => items.map((n) => ({ ...n, position: { x: -n.position.x, y: -n.position.y } }))),
        reopen: () => setNodes((items) => JSON.parse(JSON.stringify(items))),
        switch: () => { setProjectId("other"); setNodes(fixture()); setConnections([]); },
        lock: () => setReadOnly(true),
    } });
    return <div style={{ width: 920, height: 550, margin: "60px auto" }}><CanvasProjectNodeContent {...props} /></div>;
}

document.documentElement.classList.toggle("dark", dark);
createRoot(document.getElementById("root")!).render(<ConfigProvider theme={getAntThemeConfig(dark)}>
    <App><QueryClientProvider client={queries}><Harness /></QueryClientProvider></App>
</ConfigProvider>);
