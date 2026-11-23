import React, { useEffect, useLayoutEffect, useMemo, useState } from "react";
import { Dropdown } from "antd";
import { FileAudio, FileText, MoreHorizontal, Pencil, Plus, SlidersHorizontal, Sparkles, Video } from "lucide-react";

import { CANVAS_FOLDER_THEME_OPTIONS, resolveCanvasFolderTheme, resolveCanvasFolderThemeCover } from "@/lib/canvas/canvas-folder-theme";
import { canvasNodeVideoPreviewUrl } from "@/lib/canvas/canvas-media-preview";
import { CachedResourceImage } from "@/components/cached-resource-image";
import { safeResourcePreviewFallback } from "@/services/api/resources";
import { isTeamCanvasContext } from "@/services/team-canvas-session";
import type { CanvasFolderStyle, CanvasFolderTheme, CanvasNodeData } from "@/types/canvas";
import { CanvasNodeType } from "@/types/canvas";

const FOLDER_STYLE_OPTIONS: Array<{ key: CanvasFolderStyle; label: string }> = [
    { key: "glass", label: "流光玻璃" },
    { key: "stacked", label: "内容陈列" },
    { key: "midnight", label: "午夜封面" },
    { key: "paper", label: "纸感收藏" },
    { key: "cinema", label: "电影胶片" },
    { key: "compact", label: "紧凑资料" },
];

export const CanvasFolderPreview = React.memo(function CanvasFolderPreview({
    data,
    childNodes,
    active,
    isDropTarget,
    readOnly,
    canOpen = !readOnly,
    onToggleCollapsed,
    onTitleChange,
    onStyleChange,
    onThemeChange,
}: {
    data: CanvasNodeData;
    childNodes: CanvasNodeData[];
    active: boolean;
    isDropTarget: boolean;
    readOnly: boolean;
    canOpen?: boolean;
    onToggleCollapsed: (nodeId: string) => void;
    onTitleChange: (nodeId: string, title: string) => void;
    onStyleChange: (nodeId: string, style: CanvasFolderStyle) => void;
    onThemeChange: (nodeId: string, theme: CanvasFolderTheme) => void;
}) {
    const style = data.metadata?.folder?.style || "glass";
    const theme = resolveCanvasFolderTheme(data.metadata?.folder?.theme);
    const [editing, setEditing] = useState(false);
    const [title, setTitle] = useState(data.title);
    const previewNodes = useMemo(
        () => childNodes.filter(canPreviewFolderNode).slice(-(style === "stacked" ? 2 : 3)),
        [childNodes, style],
    );
    const themeCover = resolveCanvasFolderThemeCover(theme, data.metadata?.folder?.themeCover);
    const showAdd = style === "glass" || childNodes.length === 0;
    const folderMenu = {
        selectedKeys: [`style:${style}`, `theme:${theme}`],
        items: [
            {
                key: "open",
                label: data.metadata?.folder?.assetFolderId ? "打开素材文件夹" : "打开文件夹",
            },
            {
                key: "styles",
                label: "文件夹样式",
                children: FOLDER_STYLE_OPTIONS.map((item) => ({ key: `style:${item.key}`, label: item.label })),
            },
            {
                key: "themes",
                label: "主题皮肤",
                children: CANVAS_FOLDER_THEME_OPTIONS.map((item) => ({ key: `theme:${item.key}`, label: item.label })),
            },
        ],
        onClick: ({ key }: { key: string }) => {
            if (readOnly) return;
            if (key === "open") onToggleCollapsed(data.id);
            if (key.startsWith("style:")) onStyleChange(data.id, key.slice(6) as CanvasFolderStyle);
            if (key.startsWith("theme:")) onThemeChange(data.id, key.slice(6) as CanvasFolderTheme);
        },
    };

    useEffect(() => setTitle(data.title), [data.title]);
    useLayoutEffect(() => {
        if (!readOnly) return;
        setEditing(false);
        setTitle(data.title);
    }, [data.title, readOnly]);

    const commitTitle = () => {
        setEditing(false);
        if (readOnly) {
            setTitle(data.title);
            return;
        }
        const next = title.trim() || "未命名文件夹";
        setTitle(next);
        onTitleChange(data.id, next);
    };

    return (
        <div className={`canvas-folder-preview canvas-folder-preview-${style}${readOnly && canOpen ? " pointer-events-auto" : ""}${active ? " is-active" : ""}${isDropTarget ? " is-drop-target" : ""}`}>
            <div className="canvas-folder-back" aria-hidden>
                <FolderThemeMedia source={themeCover} />
            </div>

            <div className="canvas-folder-paper-sheet" aria-hidden />

            <div className="canvas-folder-preview-stack" aria-hidden>
                {(previewNodes.length ? previewNodes : [undefined, undefined]).map((node, index) => (
                    <div key={node?.id || `folder-placeholder-${index}`} className={`canvas-folder-preview-card canvas-folder-preview-card-${index + 1}`}>
                        <FolderNodeMedia node={node} />
                    </div>
                ))}
            </div>

            <div className="canvas-folder-front">
                <div className="canvas-folder-front-media" aria-hidden>
                    <FolderThemeMedia source={themeCover} />
                </div>
                <div className="canvas-folder-front-tint" aria-hidden />

                <div className="canvas-folder-copy">
                    {editing && !readOnly ? (
                        <input
                            autoFocus
                            className="canvas-folder-title-input"
                            value={title}
                            onChange={(event) => setTitle(event.target.value)}
                            onBlur={commitTitle}
                            onMouseDown={(event) => event.stopPropagation()}
                            onKeyDown={(event) => {
                                if (event.key === "Enter") commitTitle();
                                if (event.key === "Escape") {
                                    setTitle(data.title);
                                    setEditing(false);
                                }
                            }}
                        />
                    ) : (
                        <button
                            type="button"
                            className="canvas-folder-title"
                            title={readOnly ? data.title : `${data.title} · 点击重命名`}
                            onClick={(event) => {
                                event.stopPropagation();
                                if (!readOnly) setEditing(true);
                            }}
                            onDoubleClick={(event) => {
                                event.stopPropagation();
                                if (!readOnly) setEditing(true);
                            }}
                        >
                            <span>{data.title}</span>
                            {!readOnly ? <Pencil aria-hidden /> : null}
                        </button>
                    )}
                    <span className="canvas-folder-meta">{style === "midnight" ? formatFolderDate(data.metadata?.folder?.createdAt) : `${childNodes.length} 项内容`}</span>
                </div>

                {canOpen && (showAdd || readOnly) ? (
                    <button
                        type="button"
                        className="canvas-folder-action canvas-folder-add"
                        aria-label={data.metadata?.folder?.assetFolderId ? "打开素材文件夹" : "打开文件夹"}
                        title={data.metadata?.folder?.assetFolderId ? "打开素材文件夹" : "打开文件夹"}
                        onMouseDown={(event) => event.stopPropagation()}
                        onClick={(event) => {
                            event.stopPropagation();
                            onToggleCollapsed(data.id);
                        }}
                    >
                        <Plus />
                    </button>
                ) : !readOnly ? (
                    <Dropdown trigger={["click"]} menu={folderMenu}>
                        <button
                            type="button"
                            className="canvas-folder-action canvas-folder-options"
                            aria-label={`文件夹选项，当前 ${childNodes.length} 项`}
                            title="切换文件夹样式与主题"
                            onMouseDown={(event) => event.stopPropagation()}
                            onClick={(event) => event.stopPropagation()}
                        >
                            <MoreHorizontal />
                        </button>
                    </Dropdown>
                ) : null}

                {!readOnly && showAdd ? (
                    <Dropdown trigger={["click"]} menu={folderMenu}>
                        <button type="button" className="canvas-folder-style-trigger" aria-label="切换文件夹样式与主题" title="切换文件夹样式与主题" onMouseDown={(event) => event.stopPropagation()} onClick={(event) => event.stopPropagation()}>
                            <MoreHorizontal />
                        </button>
                    </Dropdown>
                ) : null}

                {readOnly && !canOpen && childNodes.length > 0 ? <span className="canvas-folder-count">{childNodes.length}</span> : null}
            </div>
        </div>
    );
});

function canPreviewFolderNode(node: CanvasNodeData) {
    return node.type !== CanvasNodeType.Frame;
}

function FolderImage({ source, storageKey, eager = false }: { source: string; storageKey?: string; eager?: boolean }) {
    if (isTeamCanvasContext() && (storageKey || safeResourcePreviewFallback(source) !== source)) return <CachedResourceImage src={source} storageKey={storageKey} eager={eager} alt="" loading={eager ? "eager" : "lazy"} decoding="async" draggable={false} style={{ width: "100%", height: "100%", objectFit: "cover" }} />;
    return <img src={source} alt="" loading={eager ? "eager" : "lazy"} decoding="async" draggable={false} />;
}

function FolderThemeMedia({ source }: { source: string }) {
    return <FolderImage source={source} eager />;
}

function FolderNodeMedia({ node }: { node?: CanvasNodeData }) {
    if (node?.type === CanvasNodeType.Image && (node.metadata?.content || node.metadata?.previewContent || (isTeamCanvasContext() && node.metadata?.storageKey))) {
        return <FolderImage source={node.metadata.content || node.metadata.previewContent || ""} storageKey={node.metadata.storageKey} />;
    }
    const videoPreview = node ? canvasNodeVideoPreviewUrl(node) : "";
    if (videoPreview) {
        return <FolderImage source={videoPreview} storageKey={node?.metadata?.videoPreview?.storageKey} />;
    }
    if (node?.type === CanvasNodeType.Drawing && (node.metadata?.drawingPreviewUrl || node.metadata?.content)) {
        return <FolderImage source={node.metadata.drawingPreviewUrl || node.metadata.content || ""} storageKey={node.metadata.drawingPreviewStorageKey} />;
    }
    if (node?.type === CanvasNodeType.Video) return <Video className="canvas-folder-file-icon" />;
    if (node?.type === CanvasNodeType.Audio) return <FileAudio className="canvas-folder-file-icon" />;
    if (node?.type === CanvasNodeType.Skill) return <Sparkles className="canvas-folder-file-icon" />;
    if (node?.type === CanvasNodeType.Config) return <SlidersHorizontal className="canvas-folder-file-icon" />;
    if (node?.type === CanvasNodeType.Text || node?.type === CanvasNodeType.Script) {
        return <span className="canvas-folder-text-preview">{node.metadata?.content || node.title}</span>;
    }
    if (node) return <FileText className="canvas-folder-file-icon" />;
    return <span className="canvas-folder-file-sheet" />;
}

function formatFolderDate(value?: string) {
    const date = value ? new Date(value) : new Date();
    if (Number.isNaN(date.getTime())) return "刚刚创建";
    return new Intl.DateTimeFormat("zh-CN", { month: "short", day: "numeric" }).format(date);
}
