import { canvasContentSnapshot } from "@/lib/canvas/canvas-content";
import { supportsCanvasDelta } from "@/services/workspace-mode";
import type { CanvasProject } from "@/stores/canvas/use-canvas-store";
import type { CanvasConnection, CanvasNodeData } from "@/types/canvas";

type CollectionDelta<T> = { upsert?: T[]; remove?: string[]; order?: string[] };
export type CanvasDocumentDelta = {
    nodes?: CollectionDelta<CanvasNodeData>;
    connections?: CollectionDelta<CanvasConnection>;
    set?: Record<string, unknown>;
    unset?: string[];
};

const identity = new Set(["id", "projectId", "workspaceProjectId", "createdAt", "userId", "teamId"]);
const equal = (a: unknown, b: unknown) => a === b || JSON.stringify(a) === JSON.stringify(b);

function changes<T extends { id: string }>(base: T[], next: T[]): CollectionDelta<T> | null | undefined {
    if (base === next) return;
    if (!Array.isArray(next)) return null;
    const index = new Map<string, T>();
    const remaining = new Set<string>();
    const upsert: T[] = [], added: string[] = [];
    for (const item of base) {
        if (typeof item?.id !== "string" || !item.id.trim() || item.id !== item.id.trim() || index.has(item.id)) return null;
        index.set(item.id, item);
    }
    for (const item of next) {
        if (typeof item?.id !== "string" || !item.id.trim() || item.id !== item.id.trim() || remaining.has(item.id)) return null;
        remaining.add(item.id);
        const before = index.get(item.id);
        if (!before) added.push(item.id);
        if (!equal(before, item)) upsert.push(item);
    }
    const remove: string[] = [], retained: string[] = [];
    for (const id of index.keys()) (remaining.has(id) ? retained : remove).push(id);
    const natural = retained.concat(added);
    const result: CollectionDelta<T> = {};
    if (upsert.length) result.upsert = upsert;
    if (remove.length) result.remove = remove;
    if (next.some((v, i) => v.id !== natural[i])) result.order = next.map(v => v.id);
    return Object.keys(result).length ? result : undefined;
}

// Freeze the selected wire format with the operation ID. A retry must never
// calculate a different diff against a newer local or remote projection.
export function buildCanvasDelta(base: CanvasProject | null, next: CanvasProject, expectedRevision: number, team: boolean): CanvasDocumentDelta | undefined {
    if (!supportsCanvasDelta() || !base || !Number.isSafeInteger(expectedRevision) || expectedRevision < 1 ||
        base.id !== next.id || base.revision !== expectedRevision || !Array.isArray(base.nodes) || !Array.isArray(base.connections)) return;
    const nodes = changes(base.nodes, next.nodes);
    const connections = changes(base.connections, next.connections);
    if (nodes === null || connections === null) return;
    const patch: CanvasDocumentDelta = {};
    if (nodes) patch.nodes = nodes;
    if (connections) patch.connections = connections;
    const previous = canvasContentSnapshot(base) as Record<string, unknown>;
    const current = canvasContentSnapshot(next) as Record<string, unknown>;
    for (const key of new Set([...Object.keys(previous), ...Object.keys(current)])) {
        if (identity.has(key) || key === "nodes" || key === "connections" || (team && key === "folderId")) continue;
        if (equal(previous[key], current[key])) continue;
        if (current[key] === undefined) (patch.unset ??= []).push(key);
        else (patch.set ??= Object.create(null))[key] = current[key];
    }
    if (!Object.keys(patch).length) return;
    // A wholesale replacement is smaller on the original full-save path.
    if (!patch.unset && next.nodes.length > 0 && nodes?.upsert?.length === next.nodes.length) return;
    return structuredClone(patch);
}
