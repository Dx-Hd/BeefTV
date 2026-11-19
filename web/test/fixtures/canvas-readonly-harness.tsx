import React, { useCallback, useMemo, useRef, useState, type Dispatch, type SetStateAction } from "react";
import { createRoot } from "react-dom/client";
import { App } from "antd";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";

import { CanvasNodeActionContext } from "@/components/canvas/canvas-node-action-context";
import { CanvasNodeGraphContext } from "@/components/canvas/canvas-node-graph-context";
import { canvasThemes } from "@/lib/canvas-theme";
import { CanvasProjectNodeContent } from "@/pages/canvas/canvas-project-node-content";
import { CanvasProjectWorldLayers } from "@/pages/canvas/canvas-project-world-layers";
import { useCanvasUpload } from "@/pages/canvas/use-canvas-upload";
import { createCanvasPageUiStore } from "@/stores/canvas/use-canvas-page-ui-store";
import { CanvasNodeType, type CanvasConnection, type CanvasNodeData, type StoryboardRow } from "@/types/canvas";

const image = `data:image/svg+xml,${encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" width="80" height="40"><rect width="80" height="40" fill="red"/></svg>')}`;
function audioDataUrl() {
    const samples = 8000;
    const bytes = new Uint8Array(44 + samples * 2);
    const view = new DataView(bytes.buffer);
    for (const [offset, value] of [[0, "RIFF"], [8, "WAVE"], [12, "fmt "], [36, "data"]] as const) {
        for (let index = 0; index < value.length; index++) bytes[offset + index] = value.charCodeAt(index);
    }
    view.setUint32(4, bytes.length - 8, true);
    view.setUint32(16, 16, true);
    view.setUint16(20, 1, true);
    view.setUint16(22, 1, true);
    view.setUint32(24, 8000, true);
    view.setUint32(28, 16000, true);
    view.setUint16(32, 2, true);
    view.setUint16(34, 16, true);
    view.setUint32(40, samples * 2, true);
    return `data:audio/wav;base64,${btoa(Array.from(bytes, byte => String.fromCharCode(byte)).join(""))}`;
}
const row = { id: "row-1", shotNumber: 1, durationSeconds: 5, plotDescription: "第一镜", dialogue: "对白", assetBindings: [], status: "idle" } as StoryboardRow;
const nodes: CanvasNodeData[] = [
    { id: "text", type: CanvasNodeType.Text, title: "文字节点", position: { x: 10, y: 20 }, width: 240, height: 170, metadata: { content: "可浏览的文字" } },
    { id: "image", type: CanvasNodeType.Image, title: "图片节点", position: { x: 300, y: 20 }, width: 240, height: 170, metadata: { content: image, status: "success" } },
    { id: "video", type: CanvasNodeType.Video, title: "视频节点", position: { x: 590, y: 20 }, width: 240, height: 170, metadata: { content: "data:video/mp4;base64,AAAA", status: "success" } },
    { id: "frame", type: CanvasNodeType.Frame, title: "背板", position: { x: 880, y: 20 }, width: 240, height: 170, metadata: { frame: { collapsed: false, expandedWidth: 240, expandedHeight: 170 } } },
    { id: "folder", type: CanvasNodeType.Frame, title: "资料", position: { x: 730, y: 760 }, width: 240, height: 170, metadata: { frame: { collapsed: true, expandedWidth: 500, expandedHeight: 300 }, folder: { style: "glass", createdAt: "2026-01-01", themeCover: image } } },
    { id: "folder-child", parentId: "folder", type: CanvasNodeType.Text, title: "文件夹内容", position: { x: 750, y: 800 }, width: 200, height: 120, metadata: { content: "文件夹内部文字" } },
    { id: "closed-frame", type: CanvasNodeType.Frame, title: "折叠背板", position: { x: 1000, y: 760 }, width: 240, height: 144, metadata: { frame: { collapsed: true, expandedWidth: 700, expandedHeight: 500 } } },
    { id: "frame-child", parentId: "closed-frame", type: CanvasNodeType.Text, title: "背板内容", position: { x: 1040, y: 820 }, width: 200, height: 120, metadata: { content: "背板内部文字" } },
    { id: "nested-frame", parentId: "closed-frame", type: CanvasNodeType.Frame, title: "内层背板", position: { x: 1260, y: 850 }, width: 240, height: 144, metadata: { frame: { collapsed: true, expandedWidth: 400, expandedHeight: 280 } } },
    { id: "nested-child", parentId: "nested-frame", type: CanvasNodeType.Text, title: "内层内容", position: { x: 1300, y: 900 }, width: 200, height: 100, metadata: { content: "内层文字" } },
    { id: "linked-folder", type: CanvasNodeType.Frame, title: "关联资料", position: { x: 20, y: 1100 }, width: 240, height: 170, metadata: { frame: { collapsed: true, expandedWidth: 400, expandedHeight: 300 }, folder: { style: "glass", createdAt: "2026-01-01", themeCover: image, assetFolderId: "assets-1" } } },
    { id: "audio", type: CanvasNodeType.Audio, title: "音频节点", position: { x: 1170, y: 20 }, width: 240, height: 170, metadata: { content: audioDataUrl(), status: "success" } },
    { id: "script", type: CanvasNodeType.Script, title: "分镜节点", position: { x: 10, y: 300 }, width: 720, height: 420, metadata: { storyboard: { rows: [row], visibleColumns: [], referenceNodeIds: [] }, composerContent: "测试剧情" } },
    { id: "batch", type: CanvasNodeType.BatchTable, title: "批量节点", position: { x: 760, y: 300 }, width: 800, height: 420, metadata: { batchTable: { operation: "creative", concurrency: 1, referenceColumns: [{ id: "r1", label: "参考图 1" }], rows: [{ id: "batch-row", enabled: true, inputNodeIds: [], prompt: "任务提示" }] } } },
    { id: "conversion", type: CanvasNodeType.MediaConversion, title: "转换节点", position: { x: 10, y: 760 }, width: 320, height: 260, metadata: { mediaConversion: { schemaVersion: 1, operation: "grayscale", status: "completed", sourceFingerprint: "old" } as never } },
    { id: "upscale", type: CanvasNodeType.Upscale, title: "超分节点", position: { x: 380, y: 760 }, width: 320, height: 260 },
];

const events: string[] = [];
(window as typeof window & { canvasEvents: string[]; canvasDocument: CanvasNodeData[] }).canvasEvents = events;
(window as typeof window & { canvasDocument: CanvasNodeData[] }).canvasDocument = nodes;
const record = (name: string) => () => { events.push(name); };
const noop = () => {};
let finishUpload: ((id: string) => void) | undefined;
(window as typeof window & { finishCanvasUpload: () => void }).finishCanvasUpload = () => finishUpload?.("fixture-upload");

function Harness() {
    const [readOnly, setReadOnly] = useState(true);
    const [viewX, setViewX] = useState(0);
    const [selected, setSelected] = useState(new Set<string>());
    const [pageUi] = useState(createCanvasPageUiStore);
    const containerRef = useRef<HTMLDivElement>(null);
    const selectionBoundsElementRef = useRef<HTMLDivElement>(null);
    const nodesRef = useRef(nodes);
    const connectionsRef = useRef([]);
    const nodeById = useMemo(() => new Map(nodes.map(node => [node.id, node])), []);
    const frameChildrenById = useMemo(() => {
        const result = new Map<string, CanvasNodeData[]>();
        for (const node of nodes) if (node.parentId) result.set(node.parentId, [...(result.get(node.parentId) || []), node]);
        return result;
    }, []);
    const visibleNodes = nodes.filter(node => !node.parentId || !nodeById.get(node.parentId)?.metadata?.frame?.collapsed);
    const connections = [{ id: "inside-edge", fromNodeId: "frame-child", toNodeId: "nested-child" }, { id: "outside-edge", fromNodeId: "frame-child", toNodeId: "text" }];
    const linkedPreviews = new Map([["assets-1", [{ id: "asset-preview", type: CanvasNodeType.Text, title: "关联文字", position: { x: 0, y: 0 }, width: 200, height: 120, metadata: { content: "合成关联内容" } }]]]);
    const actions = useMemo(() => ({
        updateMetadata: (id: string) => { events.push(`metadata:${id}`); },
        updateNode: (id: string) => { events.push(`node:${id}`); },
        updateMediaNode: (id: string) => { events.push(`media:${id}`); },
        upload: record("upload"), duplicate: record("duplicate"), deleteNode: record("delete"),
    }), []);
    const graph = useMemo(() => ({ getNode: (id: string) => nodeById.get(id), getUpstreamNodes: (id: string) => id === "conversion" || id === "upscale" ? [nodeById.get("image")!] : [] }), [nodeById]);
    const renderCanvasNodeContent = (node: CanvasNodeData) => <CanvasProjectNodeContent
        node={node} projectId="fixture" readOnly={readOnly} theme={canvasThemes.dark} viewportScale={1}
        document={{ nodesRef, connectionsRef, connections: [] } as never}
        dialogs={{ setStylePickerOpen: noop, setScriptEditorNodeId: noop } as never}
        renderModel={{ configInputsById: new Map(), mentionReferencesByNodeId: new Map() } as never}
        generation={new Proxy({}, { get: (_target, key) => record(`generation:${String(key)}`) }) as never}
        nodeEditor={{ handleConfigNodeChange: record("config"), handleNodeResize: record("resize") } as never}
        mediaTools={{ mergeVideosByIds: noop } as never}
        connectionController={{ handleConnectStart: record("connect"), handleConnectDrop: record("connect-drop") } as never}
        uploads={{ replaceNodeMedia: noop, createFileNode: () => { events.push("create-file"); return new Promise<string>(resolve => { finishUpload = resolve; }); } } as never}
        workflowInstances={{} as never} pageUi={pageUi} onFocusImage={noop} onOpenDirector={record("director")}
        onOpenStory={record("story")} onNodeMouseDown={record("drag")} />;
    return <App>
        <button data-testid="mode" onClick={() => setReadOnly(value => !value)}>{readOnly ? "只读" : "编辑"}</button>
        <button data-testid="pan" onClick={() => setViewX(value => value === 0 ? -4000 : 0)}>平移</button>
        <output data-testid="selection">{[...selected].join(",")}</output>
        <UploadHarness readOnly={readOnly} />
        <div ref={containerRef} style={{ position: "relative", width: 1600, height: 760 }}>
            <CanvasNodeActionContext.Provider value={actions}>
                <CanvasNodeGraphContext.Provider value={graph}>
                    <CanvasProjectWorldLayers
                        containerRef={containerRef} projectId="fixture" readOnly={readOnly} viewportScale={1}
                        displayConnections={[]} readOnlyConnections={connections} readOnlyViewport={{ x: viewX, y: 0, k: 1, width: 1600, height: 1800 }} selectedConnectionId={null} relatedConnectionIds={new Set()} scriptScrollTopById={{}}
                        connectingParams={null} mouseWorld={{ x: 0, y: 0 }} connectionTargetNodeId={null} connectionApproach={null}
                        nodeById={nodeById} visibleNodes={readOnly ? visibleNodes : visibleNodes.filter(node => node.id !== "upscale")} nodeStackOrder={[]} frameChildrenById={frameChildrenById}
                        linkedFolderPreviewNodesById={linkedPreviews} dragPreview={null} selectedNodeIds={selected}
                        activeMediaNodeId="video" onActiveMediaNodeChange={noop} frameDropTargetId={null}
                        relatedNodeIds={new Set()} activeNodeId={null} selectionBox={null} batchChildCountById={new Map()}
                        collapsingBatchIds={new Set()} openingBatchIds={new Set()} batchMotionById={new Map()}
                        showImageInfo={false} reduceMediaEffects={false} resourceReferenceByNodeId={new Map()}
                        mentionReferencesByNodeId={new Map()} selectedNodeBounds={null} batchSourceNodeIds={[]}
                        batchConnectionPreview={null} selectionBoundsElementRef={selectionBoundsElementRef}
                        renderCanvasNodeContent={renderCanvasNodeContent} onConnectionSelect={noop}
                        onConnectionContextMenu={record("connection-menu")} onNodeMouseDown={record("drag")}
                        onReadOnlyNodeSelect={id => { events.push(`select:${id}`); setSelected(new Set([id])); }}
                        onNodeHoverStart={noop} onNodeHoverEnd={noop} onConnectStart={record("connect")}
                        onNodeResize={record("resize")} onToggleFrame={record("frame")} onFolderStyleChange={record("style")}
                        onFolderThemeChange={record("theme")} onNodeTitleChange={record("title")}
                        onNodeContextMenu={record("node-menu")} onNodeContentChange={record("content")}
                        onToggleBatch={record("batch")} onSetBatchPrimary={record("primary")} onRetry={record("retry")}
                        onReloadResource={record("recover")} onOpenTaskDetails={noop} onCancelTask={record("cancel")}
                        onOpenVersions={noop} onViewImage={record("view-image")} onReplaceMedia={record("replace")}
                        onOpenTextEditor={record("text-editor")} onOpenDrawing={record("drawing")}
                        onStartBatchConnection={record("connect-batch")}
                    />
                </CanvasNodeGraphContext.Provider>
            </CanvasNodeActionContext.Provider>
        </div>
    </App>;
}

function UploadHarness({ readOnly }: { readOnly: boolean }) {
    const [, setUploadNodes] = useState<CanvasNodeData[]>([]);
    const [, setUploadConnections] = useState<CanvasConnection[]>([]);
    const nodesRef = useRef<CanvasNodeData[]>([]);
    const connectionsRef = useRef<CanvasConnection[]>([]);
    const selectedNodeIdsRef = useRef(new Set<string>());
    const [pageUi] = useState(createCanvasPageUiStore);
    const fixture = window as unknown as { deferUploadUpdate: boolean; flushUploadUpdate?: () => void; uploadNodes: () => CanvasNodeData[]; startRealUpload: () => Promise<string | null>; seedScript: () => void; startScriptReplacement: () => Promise<boolean>; finishReplacement?: () => void };
    const setNodes = useCallback<Dispatch<SetStateAction<CanvasNodeData[]>>>((update) => {
        const apply = () => setUploadNodes(current => {
            const next = typeof update === "function" ? update(current) : update;
            if (next !== current) events.push("upload-write");
            nodesRef.current = next;
            return next;
        });
        if (fixture.deferUploadUpdate) { fixture.deferUploadUpdate = false; fixture.flushUploadUpdate = apply; }
        else apply();
    }, []);
    const uploads = useCanvasUpload({
        readOnly, pageUi, canvasId: "upload-fixture", nodesRef, connectionsRef, selectedNodeIdsRef,
        getCanvasCenter: () => ({ x: 100, y: 100 }), screenToCanvas: (x, y) => ({ x, y }), setNodes, setConnections: setUploadConnections,
    });
    fixture.uploadNodes = () => nodesRef.current;
    fixture.startRealUpload = () => uploads.createFileNode(new File(["synthetic"], "audio.wav", { type: "audio/wav" }), { x: 100, y: 100 });
    fixture.seedScript = () => setNodes(current => [...current, { id: "replacement-script", type: CanvasNodeType.Script, title: "原剧本", position: { x: 0, y: 0 }, width: 300, height: 200, metadata: { composerContent: "原内容" } }]);
    fixture.startScriptReplacement = () => {
        const file = new File(["synthetic"], "replacement.txt", { type: "text/plain" });
        Object.defineProperty(file, "arrayBuffer", { value: () => new Promise(resolve => { fixture.finishReplacement = () => resolve(new TextEncoder().encode("新内容").buffer); }) });
        return uploads.replaceNodeMedia("replacement-script", file);
    };
    return null;
}

const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
createRoot(document.getElementById("root")!).render(<QueryClientProvider client={queryClient}><Harness /></QueryClientProvider>);
