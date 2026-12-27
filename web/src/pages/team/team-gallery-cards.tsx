import { Button, Input, Select } from "antd";
import { Clapperboard, FileText, Folder, Image as ImageIcon, Layers3, Music2, Search, Video, Workflow } from "lucide-react";
import { useEffect, useMemo, useState } from "react";

import { ownedResourceIdFromMediaRef } from "@/services/api/resources";
import type { TeamCanvas, TeamProject } from "@/services/api/team-member";
import { mediaRevision, readTeamLibraryThumbnail } from "@/services/resource-thumbnail";
import { useCanvasCoverVisible } from "@/components/canvas/use-canvas-cover-visible";
import { CanvasNodeType, type CanvasNodeData } from "@/types/canvas";

type CoverSource = { key: string; resourceId?: string; directUrl?: string; version?: string };

function isDirectImageUrl(value?: string) {
    return Boolean(value && /^(https?:|blob:|data:image\/|\/(?:api\/)?resources\/)/.test(value));
}

function findTeamCoverSource(nodes?: CanvasNodeData[]): CoverSource | undefined {
    if (!nodes?.length) return undefined;
    for (const node of [...nodes].reverse()) {
        if (node.type === CanvasNodeType.Image) {
            const resourceId = ownedResourceIdFromMediaRef(node.metadata?.storageKey, node.metadata?.content)
                || ownedResourceIdFromMediaRef(undefined, node.metadata?.previewContent);
            const version = mediaRevision(node.metadata?.content);
            if (resourceId) return { key: `res:${resourceId}:${version || ""}`, resourceId, version };
            const url = [node.metadata?.previewContent, node.metadata?.content].find((item) => isDirectImageUrl(item));
            if (url) return { key: `url:${url}`, directUrl: url };
        }
        if (node.type === CanvasNodeType.Video) {
            const preview = node.metadata?.videoPreview;
            const resourceId = ownedResourceIdFromMediaRef(node.metadata?.storageKey, node.metadata?.content)
                || ownedResourceIdFromMediaRef(preview?.storageKey, preview?.content);
            const version = mediaRevision(node.metadata?.content);
            if (resourceId) return { key: `res:${resourceId}:${version || ""}`, resourceId, version };
            if (preview?.content && preview.content !== node.metadata?.content && isDirectImageUrl(preview.content)) {
                return { key: `url:${preview.content}`, directUrl: preview.content };
            }
        }
    }
    return undefined;
}

function nodeIcon(type: CanvasNodeData["type"]) {
    switch (type) {
        case CanvasNodeType.Text:
            return <FileText className="size-3" />;
        case CanvasNodeType.Script:
            return <Clapperboard className="size-3" />;
        case CanvasNodeType.Image:
            return <ImageIcon className="size-3" />;
        case CanvasNodeType.Video:
            return <Video className="size-3" />;
        case CanvasNodeType.Audio:
            return <Music2 className="size-3" />;
        default:
            return <Layers3 className="size-3" />;
    }
}

function miniNodePositions(nodes: CanvasNodeData[]) {
    const sample = nodes.slice(0, 6);
    const minX = Math.min(...sample.map((node) => node.position.x));
    const minY = Math.min(...sample.map((node) => node.position.y));
    const maxX = Math.max(...sample.map((node) => node.position.x + Math.max(80, node.width || 160)));
    const maxY = Math.max(...sample.map((node) => node.position.y + Math.max(60, node.height || 100)));
    const spanX = Math.max(maxX - minX, 1);
    const spanY = Math.max(maxY - minY, 1);
    return sample.map((node) => {
        const left = 8 + ((node.position.x - minX) / spanX) * 56;
        const top = 12 + ((node.position.y - minY) / spanY) * 58;
        return { node, style: { left: `${left.toFixed(1)}%`, top: `${top.toFixed(1)}%` } };
    });
}

export function TeamCanvasCoverPreview({
    session,
    nodes,
    alt,
    emptyKind,
}: {
    session: string;
    nodes?: CanvasNodeData[];
    alt: string;
    emptyKind: "project" | "canvas";
}) {
    const source = useMemo(() => findTeamCoverSource(nodes), [nodes]);
    const cover = useCanvasCoverVisible();
    const [resolved, setResolved] = useState<{ session: string; key: string; url: string }>();
    const [failedKey, setFailedKey] = useState("");

    useEffect(() => {
        if (!cover.visible || !source?.resourceId) return;
        setFailedKey("");
        let active = true;
        let objectUrl = "";
        const controller = new AbortController();
        void readTeamLibraryThumbnail(session, source.resourceId, source.version, controller.signal)
            .then((blob) => {
                if (!active) return;
                objectUrl = URL.createObjectURL(blob);
                setResolved({ session, key: source.key, url: objectUrl });
            })
            .catch(() => {
                if (active) setFailedKey(source.key);
            });
        return () => {
            active = false;
            controller.abort();
            if (objectUrl) URL.revokeObjectURL(objectUrl);
        };
    }, [session, cover.visible, source]);

    if (!cover.visible) return <div className="size-full" aria-hidden="true" ref={cover.ref} />;
    const activeUrl =
        source && failedKey !== source.key
            ? source.directUrl || (resolved?.session === session && resolved.key === source.key ? resolved.url : "")
            : "";

    if (activeUrl) {
        return (
            <img
                src={activeUrl}
                alt={alt}
                className="team-member-gallery-cover-img"
                draggable={false}
                onError={() => source && setFailedKey(source.key)}
            />
        );
    }

    if (nodes?.length) {
        return (
            <div className="team-member-mini-map" aria-hidden="true">
                {miniNodePositions(nodes).map(({ node, style }) => (
                    <span key={node.id} className="team-member-mini-node" style={style}>
                        {nodeIcon(node.type)}
                        <span>{node.title || "节点"}</span>
                    </span>
                ))}
            </div>
        );
    }

    return (
        <div className="team-member-gallery-empty" aria-hidden="true">
            {emptyKind === "project" ? <Folder className="size-6" /> : <Workflow className="size-6" />}
        </div>
    );
}

export function TeamProjectsGallery({
    session,
    projects,
    canvases,
    editable,
    isAdmin,
    busy,
    loading,
    projectName,
    keyword,
    selectedFilter,
    editingProject,
    renameProjectName,
    onKeywordChange,
    onSelectFilter,
    onProjectNameChange,
    onCreateProject,
    onStartRename,
    onRenameValueChange,
    onSaveRename,
    onCancelRename,
    onRemoveProject,
}: {
    session: string;
    projects: TeamProject[];
    canvases: TeamCanvas[];
    editable: boolean;
    isAdmin: boolean;
    busy: boolean;
    loading: boolean;
    projectName: string;
    keyword: string;
    selectedFilter: string;
    editingProject: string;
    renameProjectName: string;
    onKeywordChange: (value: string) => void;
    onSelectFilter: (projectId: string) => void;
    onProjectNameChange: (value: string) => void;
    onCreateProject: () => void;
    onStartRename: (item: TeamProject) => void;
    onRenameValueChange: (value: string) => void;
    onSaveRename: (item: TeamProject) => void;
    onCancelRename: () => void;
    onRemoveProject: (item: TeamProject) => void;
}) {
    const query = keyword.trim().toLowerCase();
    const filtered = useMemo(
        () => (query ? projects.filter((item) => item.name.toLowerCase().includes(query)) : projects),
        [projects, query],
    );

    return (
        <section className="team-member-card team-member-card--wide">
            <div className="team-member-section-head">
                <h2>
                    团队项目 <span className="team-member-count">{projects.length}</span>
                </h2>
                <div className="team-member-section-controls">
                    <Input
                        allowClear
                        className="team-member-search"
                        aria-label="搜索团队项目"
                        placeholder="搜索项目..."
                        prefix={<Search className="size-3.5 opacity-60" />}
                        value={keyword}
                        onChange={(event) => onKeywordChange(event.target.value)}
                    />
                    {editable ? (
                        <div className="team-member-section-create">
                            <Input
                                aria-label="新项目名称"
                                placeholder="新项目名称"
                                value={projectName}
                                maxLength={80}
                                disabled={busy || loading}
                                onChange={(event) => onProjectNameChange(event.target.value)}
                            />
                            <Button disabled={busy || loading || !projectName.trim()} onClick={onCreateProject}>
                                创建项目
                            </Button>
                        </div>
                    ) : null}
                </div>
            </div>

            {!projects.length ? (
                <p className="team-member-muted">暂无团队项目</p>
            ) : !filtered.length ? (
                <p className="team-member-muted">没有匹配的团队项目</p>
            ) : (
                <ul className="team-member-card-grid" aria-label="团队项目列表">
                    {filtered.map((item) => {
                        const linkedCanvas = canvases.find((canvas) => canvas.projectId === item.id && canvas.nodes?.length) || canvases.find((canvas) => canvas.projectId === item.id);
                        const isSelected = selectedFilter === item.id;
                        return (
                            <li key={item.id} className={`team-member-gallery-card ${isSelected ? "is-selected" : ""}`}>
                                <button
                                    type="button"
                                    className="team-member-gallery-cover"
                                    onClick={() => onSelectFilter(isSelected ? "all" : item.id)}
                                    title={isSelected ? "取消项目筛选" : `筛选「${item.name}」下属画布`}
                                >
                                    <TeamCanvasCoverPreview
                                        session={session}
                                        nodes={linkedCanvas?.nodes}
                                        alt={`${item.name} 封面`}
                                        emptyKind="project"
                                    />
                                    <span className="team-member-gallery-badge">{item.canvasCount} 个画布</span>
                                    {item.status === "archived" ? <span className="team-member-gallery-badge is-right">已归档</span> : null}
                                </button>
                                <div className="team-member-gallery-body">
                                    {editable && editingProject === item.id ? (
                                        <div className="team-member-gallery-rename">
                                            <Input
                                                size="small"
                                                aria-label="项目新名称"
                                                value={renameProjectName}
                                                maxLength={80}
                                                disabled={busy}
                                                onChange={(event) => onRenameValueChange(event.target.value)}
                                            />
                                            <div className="team-member-actions">
                                                <Button size="small" type="primary" disabled={busy || !renameProjectName.trim()} onClick={() => onSaveRename(item)}>
                                                    保存名称
                                                </Button>
                                                <Button size="small" disabled={busy} onClick={onCancelRename}>
                                                    取消
                                                </Button>
                                            </div>
                                        </div>
                                    ) : (
                                        <>
                                            <strong className="team-member-gallery-title">{item.name}</strong>
                                            <span className="team-member-muted">
                                                {item.canvasCount} 个画布{item.status === "archived" ? " · 已归档" : ""}
                                            </span>
                                        </>
                                    )}
                                </div>
                                {editable || isAdmin ? (
                                    <div className="team-member-gallery-footer">
                                        {editable && editingProject !== item.id ? (
                                            <Button size="small" disabled={busy || loading} onClick={() => onStartRename(item)}>
                                                重命名项目
                                            </Button>
                                        ) : <span />}
                                        {isAdmin ? (
                                            <Button size="small" danger disabled={busy || loading} onClick={() => onRemoveProject(item)}>
                                                删除项目
                                            </Button>
                                        ) : null}
                                    </div>
                                ) : null}
                            </li>
                        );
                    })}
                </ul>
            )}
        </section>
    );
}

export function TeamCanvasesGallery({
    session,
    canvases,
    projects,
    editable,
    isAdmin,
    busy,
    loading,
    projectsReady = true,
    canvasName,
    canvasUncertain,
    keyword,
    selectedFilter,
    onKeywordChange,
    onSelectFilter,
    onCanvasNameChange,
    onCreateCanvas,
    onAssignProject,
    onOpenCanvas,
    onRemoveCanvas,
}: {
    session: string;
    canvases: TeamCanvas[];
    projects: TeamProject[];
    editable: boolean;
    isAdmin: boolean;
    busy: boolean;
    loading: boolean;
    projectsReady?: boolean;
    canvasName: string;
    canvasUncertain: boolean;
    keyword: string;
    selectedFilter: string;
    onKeywordChange: (value: string) => void;
    onSelectFilter: (projectId: string) => void;
    onCanvasNameChange: (value: string) => void;
    onCreateCanvas: () => void;
    onAssignProject: (item: TeamCanvas, projectId: string) => void;
    onOpenCanvas: (canvasId: string) => void;
    onRemoveCanvas: (item: TeamCanvas) => void;
}) {
    const query = keyword.trim().toLowerCase();
    const filtered = useMemo(() => canvases.filter((item) => {
        if (selectedFilter === "__unassigned__" && item.projectId) return false;
        if (selectedFilter !== "all" && selectedFilter !== "__unassigned__" && item.projectId !== selectedFilter) return false;
        if (query && !(item.title || "未命名画布").toLowerCase().includes(query)) return false;
        return true;
    }), [canvases, query, selectedFilter]);

    return (
        <section className="team-member-card team-member-card--wide">
            <div className="team-member-section-head">
                <h2>
                    团队画布 <span className="team-member-count">{filtered.length}</span>
                </h2>
                <div className="team-member-section-controls">
                    <Input
                        allowClear
                        className="team-member-search"
                        aria-label="搜索团队画布"
                        placeholder="搜索画布..."
                        prefix={<Search className="size-3.5 opacity-60" />}
                        value={keyword}
                        onChange={(event) => onKeywordChange(event.target.value)}
                    />
                    {editable ? (
                        <div className="team-member-section-create">
                            <Input
                                aria-label="新画布名称"
                                placeholder="新画布名称"
                                value={canvasName}
                                maxLength={120}
                                disabled={busy || canvasUncertain}
                                onChange={(event) => onCanvasNameChange(event.target.value)}
                            />
                            <Button disabled={busy || (!canvasName.trim() && !canvasUncertain)} onClick={onCreateCanvas}>
                                {canvasUncertain ? "核对并重试" : "创建画布"}
                            </Button>
                        </div>
                    ) : null}
                </div>
            </div>

            {projects.length ? (
                <div className="team-member-filter-bar" role="group" aria-label="按项目筛选团队画布">
                    <button
                        type="button"
                        className={`team-member-filter-pill ${selectedFilter === "all" ? "is-active" : ""}`}
                        onClick={() => onSelectFilter("all")}
                    >
                        全部画布
                    </button>
                    {projects.map((project) => (
                        <button
                            key={project.id}
                            type="button"
                            className={`team-member-filter-pill ${selectedFilter === project.id ? "is-active" : ""}`}
                            onClick={() => onSelectFilter(project.id)}
                        >
                            {project.name}
                        </button>
                    ))}
                    <button
                        type="button"
                        className={`team-member-filter-pill ${selectedFilter === "__unassigned__" ? "is-active" : ""}`}
                        onClick={() => onSelectFilter("__unassigned__")}
                    >
                        未归入项目
                    </button>
                </div>
            ) : null}

            {!canvases.length ? (
                <p className="team-member-muted">暂无团队画布</p>
            ) : !filtered.length ? (
                <p className="team-member-muted">当前筛选下暂无团队画布</p>
            ) : (
                <ul className="team-member-card-grid" aria-label="团队画布列表">
                    {filtered.map((item) => {
                        const title = item.title || "未命名画布";
                        const nodeCount = item.nodeCount ?? item.nodes?.length ?? 0;
                        const projectLabel = item.projectId ? projects.find((project) => project.id === item.projectId)?.name || "所属项目待读取" : "未归入项目";
                        return (
                            <li key={item.id} className="team-member-gallery-card">
                                <button
                                    type="button"
                                    className="team-member-gallery-cover"
                                    onClick={() => onOpenCanvas(item.id)}
                                    title={`打开「${title}」`}
                                >
                                    <TeamCanvasCoverPreview
                                        session={session}
                                        nodes={item.nodes}
                                        alt={`${title} 封面`}
                                        emptyKind="canvas"
                                    />
                                    <span className="team-member-gallery-badge">v{item.revision ?? "—"}</span>
                                    <span className="team-member-gallery-badge is-bottom-right">{nodeCount} 个节点</span>
                                </button>
                                <div className="team-member-gallery-body">
                                    <strong className="team-member-gallery-title">{title}</strong>
                                    <span className="team-member-muted">
                                        版本 {item.revision ?? "—"} · {nodeCount} 个节点
                                    </span>
                                    {editable ? (
                                        <Select
                                            size="small"
                                            aria-label={`${title}所属项目`}
                                            className="team-member-project-select"
                                            value={item.projectId || ""}
                                            disabled={busy || loading || !projectsReady}
                                            options={[
                                                { value: "", label: "未归入项目" },
                                                ...projects.map((project) => ({
                                                    value: project.id,
                                                    label: project.name,
                                                    disabled: project.status === "archived",
                                                })),
                                            ]}
                                            onChange={(value) => onAssignProject(item, value)}
                                        />
                                    ) : (
                                        <span className="team-member-project-pill">{projectLabel}</span>
                                    )}
                                </div>
                                <div className="team-member-gallery-footer">
                                    <Button size="small" type="primary" disabled={busy} onClick={() => onOpenCanvas(item.id)}>
                                        打开
                                    </Button>
                                    {isAdmin ? (
                                        <Button size="small" danger disabled={busy || loading} onClick={() => onRemoveCanvas(item)}>
                                            删除画布
                                        </Button>
                                    ) : null}
                                </div>
                            </li>
                        );
                    })}
                </ul>
            )}
        </section>
    );
}
