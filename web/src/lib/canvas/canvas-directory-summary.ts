import type { CanvasLibrarySummary } from "@/services/api/workspace-data";
import type { CanvasProject } from "@/stores/canvas/use-canvas-store";
import type { CanvasNodeData } from "@/types/canvas";
import { canvasWorkspaceProjectId } from "./canvas-workspace-project";

export type CachedCanvasSummary = CanvasLibrarySummary & { draft?: boolean };

function coverRef(value?: string) {
    if (!value || value.length > 512 || /^(?:blob:|data:)/i.test(value) || /[?#@]/.test(value)) return undefined;
    return value;
}

function preview(node: CanvasNodeData): CanvasNodeData | undefined {
    const m = node.metadata;
    if (!m || !["video", "image"].includes(node.type)) return;
    const storageKey = coverRef(m.storageKey);
    const content = coverRef(m.content);
    const previewContent = coverRef(m.previewContent);
    const poster = m.videoPreview && {
        storageKey: coverRef(m.videoPreview.storageKey),
        content: coverRef(m.videoPreview.content) || "",
    };
    if (!storageKey && !content && !previewContent && !poster?.content && !poster?.storageKey) return;
    return {
        id: node.id, title: node.title, type: node.type,
        position: { x: 0, y: 0 }, width: node.width, height: node.height,
        metadata: { storageKey, content, previewContent, videoPreview: poster },
    };
}

const seen = new WeakMap<CanvasProject, CanvasLibrarySummary>();

export function canvasSummary(project: CanvasProject): CanvasLibrarySummary {
    const cached = seen.get(project);
    if (cached) return cached;
    const { id, title, canvasTitle, projectId, workspaceProjectId, folderId, revision, createdAt, updatedAt, nodes } = project;
    const previewNodes: CanvasNodeData[] = [];
    for (const node of nodes) {
        const media = preview(node);
        if (media) previewNodes.push(media);
        if (previewNodes.length === 4) break;
    }
    const result = { id, title, canvasTitle, projectId, workspaceProjectId, folderId, revision, createdAt, updatedAt, nodeCount: nodes.length, previewNodes };
    seen.set(project, result);
    return result;
}

export function summarizeCanvasGroups(items: Iterable<CachedCanvasSummary>, query: string) {
    const groups = new Map<string, CachedCanvasSummary[]>();
    for (const item of items) {
        const id = canvasWorkspaceProjectId(item);
        const group = groups.get(id) || [];
        group.push(item);
        groups.set(id, group);
    }
    const projects: CachedCanvasSummary[] = [];
    for (const [id, group] of groups) {
        if (query && !group.some((item) => [item.title, item.canvasTitle].some((title) => title?.toLowerCase().includes(query)))) continue;
        const root = group.find((item) => item.id === id) || group.reduce((a, b) =>
            (a.createdAt.localeCompare(b.createdAt) || a.id.localeCompare(b.id)) < 0 ? a : b);
        projects.push({
            ...root, canvasCount: group.length, nodeCount: group.reduce((n, c) => n + c.nodeCount, 0),
            previewNodes: [root, ...group.filter((c) => c !== root)].flatMap((c) => c.previewNodes).slice(0, 4),
            updatedAt: group.reduce((latest, c) => latest < c.updatedAt ? c.updatedAt : latest, root.updatedAt),
            draft: group.some((c) => c.draft),
        });
    }
    return projects;
}
