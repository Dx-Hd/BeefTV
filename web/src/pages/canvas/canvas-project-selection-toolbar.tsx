import { Dropdown } from "antd";
import { AlignHorizontalSpaceAround, AlignVerticalSpaceAround, ChevronDown, Copy, Download, FolderPlus, Grid3X3, Scan, Workflow } from "lucide-react";
import { useState, type RefObject } from "react";

import { CanvasSelectionToolbar } from "@/components/canvas/canvas-workspace-overlays";
import { canvasThemes } from "@/lib/canvas-theme";
import { canvasDockStyle } from "@/lib/canvas/canvas-aceternity-style";
import { collectDownloadableMediaNodes } from "@/lib/canvas/canvas-batch-download";
import { canSaveCanvasNodeAsset } from "@/lib/canvas/canvas-node-asset";
import { useCanvasThemeStore } from "@/stores/canvas/use-canvas-theme-store";
import type { CanvasNodeData } from "@/types/canvas";

type CanvasProjectSelectionToolbarProps = {
    anchorRef: RefObject<HTMLDivElement | null>;
    containerRef: RefObject<HTMLDivElement | null>;
    count: number;
    readOnly?: boolean;
    isProjectLinked: boolean;
    nodes: CanvasNodeData[];
    selectedNodeIds: ReadonlySet<string>;
    onArrange: (mode: "row" | "column" | "grid" | "flow") => void;
    onSaveAssets: (nodes: CanvasNodeData[]) => Promise<void>;
    onDuplicate: () => void;
    onGroup: () => void;
    onDownload: (nodes: CanvasNodeData[]) => Promise<void>;
};

const buttonClass = "aceternity-dock-command inline-flex h-8 shrink-0 items-center justify-center gap-1.5 whitespace-nowrap rounded-[var(--dock-item-radius)] px-2.5 text-xs font-medium outline-none";

export function CanvasProjectSelectionToolbarContent({ count, readOnly = false, isProjectLinked, nodes, selectedNodeIds, onArrange, onSaveAssets, onDuplicate, onGroup, onDownload }: Omit<CanvasProjectSelectionToolbarProps, "anchorRef" | "containerRef">) {
    const theme = canvasThemes[useCanvasThemeStore((state) => state.theme)];
    const selectedNodes = nodes.filter((node) => selectedNodeIds.has(node.id));
    const downloadableNodes = collectDownloadableMediaNodes(nodes, selectedNodeIds);
    const [arrangeOpen, setArrangeOpen] = useState(false);
    const [saving, setSaving] = useState(false);
    const [downloading, setDownloading] = useState(false);
    const assetLabel = isProjectLinked ? "保存到项目资产" : "保存到我的素材";

    return (
        <div role="toolbar" aria-label={`已选 ${count} 个节点的操作`} className="aceternity-floating-panel flex max-w-full items-center gap-0.5 overflow-x-auto rounded-[var(--r-lg)] border p-1" style={canvasDockStyle(theme)}>
                <Dropdown
                    open={arrangeOpen}
                    onOpenChange={setArrangeOpen}
                    trigger={["click"]}
                    placement="bottomLeft"
                    disabled={readOnly}
                    menu={{ items: [
                        { key: "flow", label: "按连线整理 (Alt+L)", icon: <Workflow className="size-4" />, onClick: () => onArrange("flow") },
                        { key: "grid", label: "宫格排列", icon: <Grid3X3 className="size-4" />, onClick: () => onArrange("grid") },
                        { key: "row", label: "水平排列", icon: <AlignHorizontalSpaceAround className="size-4" />, onClick: () => onArrange("row") },
                        { key: "column", label: "垂直排列", icon: <AlignVerticalSpaceAround className="size-4" />, onClick: () => onArrange("column") },
                    ] }}
                    popupRender={(menu) => <div className="canvas-node-toolbar-menu" data-canvas-no-zoom onPointerDown={(event) => event.stopPropagation()} onMouseDown={(event) => event.stopPropagation()}>{menu}</div>}
                >
                    <button type="button" className={`${buttonClass} ${arrangeOpen ? "is-active" : ""}`} aria-label="排列" aria-haspopup="menu" aria-expanded={arrangeOpen} disabled={readOnly}>
                        <Grid3X3 className="size-4" aria-hidden="true" /><ChevronDown className="size-3" aria-hidden="true" />
                    </button>
                </Dropdown>
                <button type="button" className={buttonClass} title="按连线整理 (Alt+L)" disabled={readOnly} onClick={() => onArrange("flow")}>
                    <Workflow className="size-4" aria-hidden="true" />按连线整理
                </button>
                <span className="aceternity-dock-separator mx-0.5 h-5 w-px shrink-0" aria-hidden="true" />
                <button type="button" className={buttonClass} disabled={readOnly || !selectedNodes.some(canSaveCanvasNodeAsset) || saving} onClick={() => { setSaving(true); void onSaveAssets(selectedNodes).finally(() => setSaving(false)); }}>
                    <FolderPlus className="size-4" aria-hidden="true" />{assetLabel}
                </button>
                <button type="button" className={buttonClass} disabled={readOnly} onClick={onDuplicate}>
                    <Copy className="size-4" aria-hidden="true" />创建副本
                </button>
                <button type="button" className={buttonClass} disabled={readOnly} onClick={onGroup}>
                    <Scan className="size-4" aria-hidden="true" />打组
                </button>
                <button type="button" className={buttonClass} aria-label="下载" title="下载" disabled={!downloadableNodes.length || downloading} onClick={() => { setDownloading(true); void onDownload(downloadableNodes).finally(() => setDownloading(false)); }}>
                    <Download className="size-4" aria-hidden="true" />
                </button>
        </div>
    );
}

export function CanvasProjectSelectionToolbar({ anchorRef, containerRef, ...props }: CanvasProjectSelectionToolbarProps) {
    return (
        <CanvasSelectionToolbar anchorRef={anchorRef} containerRef={containerRef} count={props.count}>
            <CanvasProjectSelectionToolbarContent {...props} />
        </CanvasSelectionToolbar>
    );
}
