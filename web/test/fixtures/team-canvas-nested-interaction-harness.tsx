import { useRef, useState } from "react";
import { App } from "antd";
import { CanvasProjectWorldLayers } from "@/pages/canvas/canvas-project-world-layers";
import { useCanvasRenderModel } from "@/pages/canvas/use-canvas-render-model";
import { useCanvasSelectionController } from "@/pages/canvas/use-canvas-selection-controller";
import { useCanvasNodeOperations } from "@/pages/canvas/use-canvas-node-operations";
import { createCanvasPageUiStore } from "@/stores/canvas/use-canvas-page-ui-store";
import { CanvasNodeType, type CanvasConnection, type CanvasNodeData } from "@/types/canvas";

const noop = () => {};
const emptyArray: never[] = [];
const emptyMap = new Map();

function NestedInteraction({ initialNodes, initialConnections }: { initialNodes: CanvasNodeData[]; initialConnections?: CanvasConnection[] }) {
    const outside: CanvasNodeData = { id: "external", type: CanvasNodeType.Text, title: "外部", position: { x: 800, y: 80 }, width: 100, height: 80 };
    const [nodes, setNodes] = useState(() => initialNodes.some((node) => node.id === outside.id) ? initialNodes : [...initialNodes, outside]);
    const connections = useRef<CanvasConnection[]>(initialConnections || [{ id: "external-edge", fromNodeId: "text", toNodeId: "external" }]);
    const nodesRef = useRef(nodes);
    nodesRef.current = nodes;
    const containerRef = useRef<HTMLDivElement>(null);
    const viewportRef = useRef({ x: 0, y: 0, k: 1 });
    const historyPausedRef = useRef(false);
    const [pageUi] = useState(createCanvasPageUiStore);
    const selected = pageUi((state) => state.selectedNodeIds);
    const selectedNodeIdsRef = useRef(selected);
    selectedNodeIdsRef.current = selected;
    const ctrl = useCanvasSelectionController({ pageUi, projectId: "fixture", containerRef, nodesRef, viewportRef, selectedNodeIdsRef, historyPausedRef, screenToCanvas: (x, y) => ({ x, y }), setNodes, cancelPendingConnectionCreate: noop, onCanvasSelectionStart: noop, onNodeInteractionStart: noop, onNodeClick: noop, onDeselect: noop });
    const model = useCanvasRenderModel({ nodes, connections: connections.current, assets: emptyArray, viewport: viewportRef.current, viewportSize: { width: 1280, height: 1000 }, mediaPerformanceMode: "auto", selectedNodeIds: selected, hoveredNodeId: null, dragPreview: ctrl.dragPreview, collapsingBatchIds: new Set(), addedSkills: emptyArray,
        infoNodeId: null, maskEditNodeId: null, annotationNodeId: null, splitNodeId: null, upscaleNodeId: null, angleNodeId: null, lightingNodeId: null, emotionNodeId: null, previewNodeId: null, contextMenu: null, versionCompareRootId: null, directorNodeId: null, scriptEditorNodeId: null, dialogNodeId: null, lodPinnedNodeIds: new Set(["text", "external"]) });
    const operations = useCanvasNodeOperations({ pageUi, projectId: "fixture", nodesRef, connectionsRef: connections, selectedNodeIdsRef, defaultDrawingEngine: "excalidraw", getCanvasCenter: () => ({ x: 0, y: 0 }), setNodes, setConnections: (update) => { connections.current = typeof update === "function" ? update(connections.current) : update; } });
    (window as any).nestedState = () => ({ nodes, rawConnections: connections.current, selected: [...selected], dragging: ctrl.isNodeDragging, visible: model.visibleNodes.map((node) => node.id), connections: model.displayConnections.map(({ from, to }) => ({ from: from.id, to: to.id })) });
    (window as any).duplicateNested = () => operations.duplicateNode("outer", "copy");
    const toggle = (id: string) => setNodes((current) => current.map((node) => node.id === id ? { ...node, metadata: { ...node.metadata, frame: { collapsed: !node.metadata?.frame?.collapsed, expandedWidth: node.width, expandedHeight: node.height } } } : node));
    const props = { containerRef, projectId: "fixture", viewportScale: 1, ...model, relatedConnectionIds: model.relatedHighlight.connectionIds, relatedNodeIds: model.relatedHighlight.nodeIds, nodeStackOrder: emptyArray, selectedConnectionId: null, scriptScrollTopById: {}, connectingParams: null, mouseWorld: { x: 0, y: 0 }, connectionTargetNodeId: null, connectionApproach: null, linkedFolderPreviewNodesById: emptyMap, dragPreview: ctrl.dragPreview, selectedNodeIds: selected, frameDropTargetId: ctrl.frameDropTargetId, selectionBox: null, collapsingBatchIds: new Set(), openingBatchIds: new Set(), showImageInfo: false, batchSourceNodeIds: emptyArray, batchConnectionPreview: null, selectionBoundsElementRef: containerRef,
        renderCanvasNodeContent: (node: CanvasNodeData) => node.title, onConnectionSelect: noop, onConnectionContextMenu: noop, onNodeMouseDown: ctrl.handleNodeMouseDown, onNodeHoverStart: noop, onNodeHoverEnd: noop, onConnectStart: noop, onNodeResize: noop, onToggleFrame: toggle, onFolderStyleChange: noop, onFolderThemeChange: noop, onNodeTitleChange: noop, onNodeContextMenu: noop, onNodeContentChange: noop, onToggleBatch: noop, onSetBatchPrimary: noop, onRetry: noop, onReloadResource: noop, onOpenTaskDetails: noop, onOpenVersions: noop, onViewImage: noop, onReplaceMedia: noop, onOpenTextEditor: noop, onOpenDrawing: noop, onStartBatchConnection: noop };
    return <div ref={containerRef} style={{ position: "relative", width: 1200, height: 1000 }}><CanvasProjectWorldLayers {...props} /></div>;
}

export function NestedInteractionHarness(props: { initialNodes: CanvasNodeData[]; initialConnections?: CanvasConnection[] }) {
    return <App><NestedInteraction {...props} /></App>;
}
