import { localForageStorageForScope, type ScopedStateStorage } from "@/lib/localforage-storage";
import type { CanvasProject } from "@/stores/canvas/use-canvas-store";
import { draftIndexKey, stageCanvasDrafts } from "./canvas-conflict-drafts";
import { canvasSummary, type CachedCanvasSummary } from "./canvas-directory-summary";
import { parseCanvasStorageDocument, rebaseCanvasProjects, serializeCanvasStorageDocument, type CanvasStorageDocument } from "./canvas-storage-revision";

export const CANVAS_STORE_KEY = "infinite-canvas:canvas_store";
const bodyKey = (id: string) => `${CANVAS_STORE_KEY}:body:${encodeURIComponent(id)}`;
const summaryKey = (id: string) => `${CANVAS_STORE_KEY}:summary:${encodeURIComponent(id)}`;
const LAYOUT = "canvas-parts-v1";
type Header = { layout: typeof LAYOUT; storageRevision: number; version: number; ids: string[]; deleted: string[] };
type Index = { raw: string | null; header: Header; legacy?: CanvasStorageDocument };
type Writes = Map<string, string | null>;
const directories = new Map<string, Map<string, CachedCanvasSummary>>();
const listeners = new Set<() => void>();
const empty: ReadonlyMap<string, CachedCanvasSummary> = new Map();

export function canvasCacheSummaries(scope: string): ReadonlyMap<string, CachedCanvasSummary> {
    return directories.get(scope) || empty;
}

export function subscribeCanvasCache(listener: () => void) {
    listeners.add(listener);
    return () => { listeners.delete(listener); };
}

function publish(scope: string, entries: Map<string, CachedCanvasSummary>) {
    directories.set(scope, entries);
    for (const listener of listeners) listener();
}

async function readIndex(storage: ScopedStateStorage): Promise<Index> {
    const raw = await storage.getItem(CANVAS_STORE_KEY);
    const header = raw ? JSON.parse(raw) as Header : undefined;
    if (header?.layout === LAYOUT) {
        if (!Number.isSafeInteger(header.storageRevision) || !Array.isArray(header.ids) || !Array.isArray(header.deleted)) throw new Error("本地画布目录损坏");
        return { raw, header };
    }
    const legacy = raw ? parseCanvasStorageDocument(raw) : undefined;
    const ids = legacy?.state.projects.map((project) => project.id) || [];
    if (new Set(ids).size !== ids.length || ids.some((id) => !id)) throw new Error("旧画布缓存中有重复或缺失的画布编号，已保留原始记录");
    const dead = new Set(Object.values(legacy?.tombstones || {}).flatMap((group) => Object.keys(group)));
    for (const id of ids) dead.delete(id);
    return { raw, legacy, header: { layout: LAYOUT, ids, deleted: [...dead], version: legacy?.version || 0, storageRevision: legacy?.storageRevision || 0 } };
}

async function many(storage: ScopedStateStorage, names: string[]) {
    if (storage.readMany) return storage.readMany(names);
    return Promise.all(names.map((key) => storage.getItem(key)));
}

async function commit(storage: ScopedStateStorage, expected: string | null, writes: Writes, guards?: Writes, marker = CANVAS_STORE_KEY) {
    const committed = await storage.compareAndWrite?.(marker, expected, writes, guards);
    if (committed !== undefined) return committed;
    // Non-IndexedDB StateStorage drivers run under the same per-workspace
    // browser lock. Write the marker last, rolling back failed batches.
    if (await storage.getItem(marker) !== expected) return false;
    if (guards) {
        const observed = await many(storage, [...guards.keys()]);
        if ([...guards.values()].some((value, i) => value !== observed[i])) return false;
    }
    const before = await many(storage, [...writes.keys()]);
    const write = (key: string, value: string | null) => value === null ? storage.removeItem(key) : storage.setItem(key, value);
    const applied: string[] = [];
    try {
        for (const [key, value] of writes) {
            await write(key, value);
            applied.push(key);
        }
    } catch (error) {
        for (let i = applied.length - 1; i >= 0; i--) await write(applied[i], before[i]);
        throw error;
    }
    return true;
}

export async function saveCanvasDraft(scope: string, snapshot: CanvasProject) {
    const storage = localForageStorageForScope(scope);
    for (let attempt = 0; attempt < 4; attempt++) {
        const writes: Writes = new Map();
        const { expected, groups } = await stageCanvasDrafts(storage, [snapshot], writes);
        const index = expected.get(draftIndexKey)!;
        expected.delete(draftIndexKey);
        if (!writes.size || await commit(storage, index, writes, expected, draftIndexKey)) return groups.get(snapshot.id)!.length;
    }
    throw new Error("其他窗口正在保存草稿，请重试");
}

function part(document: CanvasStorageDocument, id: string, project?: CanvasProject): CanvasStorageDocument {
    const tombstones = document.tombstones;
    function only<T>(source: Record<string, T>): Record<string, T> {
        return Object.prototype.hasOwnProperty.call(source, id) ? { [id]: source[id] } : {};
    }
    return {
        version: document.version, storageRevision: document.storageRevision,
        state: { projects: project ? [project] : [] },
        tombstones: {
            projects: only(tombstones.projects), nodes: only(tombstones.nodes), connections: only(tombstones.connections),
            sessions: only(tombstones.sessions), messages: only(tombstones.messages),
        },
    };
}

function subset(source: CanvasStorageDocument, ids: Set<string>): CanvasStorageDocument {
    const pick = <T>(map: Record<string, T>) => Object.fromEntries(Object.entries(map).filter(([key]) => ids.has(key)));
    const { projects, nodes, connections, sessions, messages } = source.tombstones;
    return {
        ...source, state: { projects: source.state.projects.filter((p) => ids.has(p.id)) },
        tombstones: { projects: pick(projects), nodes: pick(nodes), connections: pick(connections), sessions: pick(sessions), messages: pick(messages) },
    };
}

async function loadParts(storage: ScopedStateStorage, index: Index, ids: string[]): Promise<CanvasStorageDocument | undefined> {
    const { header, legacy } = index;
    if (legacy) return subset(legacy, new Set(ids));
    const result = parseCanvasStorageDocument(null);
    result.storageRevision = header.storageRevision;
    result.version = header.version;
    const active = new Set(header.ids);
    const known = new Set([...active, ...header.deleted]);
    const selected = ids.filter((id) => known.has(id));
    if (!selected.length) return result;
    const [marker, ...values] = await many(storage, [CANVAS_STORE_KEY, ...selected.map(bodyKey)]);
    if (marker !== index.raw) return;
    values.forEach((raw, i) => {
        const id = selected[i];
        if (!raw) throw new Error("本地画布内容缺失，未覆盖现有记录");
        const value = parseCanvasStorageDocument(raw);
        if (value.state.projects.length !== Number(active.has(id)) || (active.has(id) && value.state.projects[0]?.id !== id)) throw new Error("本地画布与目录不一致");
        result.state.projects.push(...value.state.projects);
        for (const key of Object.keys(value.tombstones) as Array<keyof typeof value.tombstones>) {
            if (Object.prototype.hasOwnProperty.call(value.tombstones[key], id)) {
                Object.defineProperty(result.tombstones[key], id, { value: value.tombstones[key][id], enumerable: true, configurable: true, writable: true });
            }
        }
    });
    return result;
}

export async function readCanvasCache(scope: string, ids?: readonly string[]) {
    const storage = localForageStorageForScope(scope);
    for (let attempt = 0; attempt < 4; attempt++) {
        const index = await readIndex(storage);
        const doc = await loadParts(storage, index, ids ? [...new Set(ids)] : index.header.ids);
        if (doc) return doc;
    }
    throw new Error("本地画布正在被其他窗口修改，请重试");
}

function stage(writes: Writes, document: CanvasStorageDocument, id: string, project?: CanvasProject, draft = false) {
    const summary = project ? { ...canvasSummary(project), draft } : undefined;
    writes.set(bodyKey(id), serializeCanvasStorageDocument(part(document, id, project)));
    writes.set(summaryKey(id), summary ? JSON.stringify(summary) : null);
    return summary;
}

export async function hydrateCanvasCache(scope: string, liveIds: string[]): Promise<CanvasStorageDocument> {
    const storage = localForageStorageForScope(scope);
    for (let attempt = 0; attempt < 4; attempt++) {
        const index = await readIndex(storage);
        const { header, legacy } = index;
        const directory = new Map<string, CachedCanvasSummary>();
        if (legacy) {
            // A legacy cache is already fully decoded for its one-time migration.
            // Keep it available offline even if the user has exhausted quota.
            const writes: Writes = new Map();
            for (const project of legacy.state.projects) {
                directory.set(project.id, stage(writes, legacy, project.id, project, true)!);
            }
            for (const id of header.deleted) stage(writes, legacy, id);
            writes.set(CANVAS_STORE_KEY, JSON.stringify(header));
            try {
                if (!await commit(storage, index.raw, writes)) continue;
            } catch {
                console.warn("本地分区缓存暂时无法写入，已保留旧版画布数据");
            }
            publish(scope, directory);
            return legacy;
        }
        if (header.ids.length) {
            const [marker, ...values] = await many(storage, [CANVAS_STORE_KEY, ...header.ids.map(summaryKey)]);
            if (marker !== index.raw) continue;
            values.forEach((value, i) => {
                const item = value && JSON.parse(value) as CachedCanvasSummary;
                if (!item || item.id !== header.ids[i]) throw new Error("本地画布目录不完整");
                directory.set(item.id, item);
            });
        }
        const doc = await loadParts(storage, index, liveIds);
        if (!doc) continue;
        publish(scope, directory);
        return doc;
    }
    throw new Error("本地画布目录已改变，请重试");
}

export async function saveCanvasCache(scope: string, changes: {
    base: CanvasProject[]; projects: CanvasProject[]; revision: number; draft: (project: CanvasProject) => boolean;
    held?: ReadonlySet<string>;
    onConflict?: (ids: ReadonlySet<string>) => void;
}) {
    const storage = localForageStorageForScope(scope);
    const ids = [...new Set([...changes.base, ...changes.projects].map((p) => p.id))];
    for (let attempt = 0; attempt < 4; attempt++) {
        const index = await readIndex(storage);
        const { header } = index;
        const durable = await loadParts(storage, index, ids);
        if (!durable) continue;
        // On first write there is no competing snapshot. Only use prior
        // in-memory rows to record removals, never as a second durable editor.
        const present = index.raw ? null : new Set(changes.projects.map((p) => p.id));
        const { document, conflicts } = rebaseCanvasProjects({
            document: durable, baseProjects: present ? changes.base.filter((p) => !present.has(p.id)) : changes.base,
            localProjects: changes.projects, baseRevision: changes.revision, held: changes.held,
        });
        const writes: Writes = new Map();
        const conflictIds = new Set(conflicts.map((conflict) => conflict.projectId || conflict.id));
        if (conflictIds.size) changes.onConflict?.(conflictIds);
        const drafts = conflictIds.size ? await stageCanvasDrafts(storage,
            [...durable.state.projects, ...changes.projects].filter((project) => conflictIds.has(project.id)), writes) : undefined;
        const directory = new Map(canvasCacheSummaries(scope));
        if (index.legacy) {
            for (const project of index.legacy.state.projects) directory.set(project.id, stage(writes, index.legacy, project.id, project, true)!);
            for (const id of header.deleted) stage(writes, index.legacy, id);
        }
        const active = new Set(header.ids);
        const deleted = new Set(header.deleted);
        const projects = new Map(document.state.projects.map((project) => [project.id, project]));
        for (const id of ids) {
            const project = projects.get(id);
            const summary = stage(writes, document, id, project, project && changes.draft(project));
            if (summary) {
                directory.set(id, summary);
                active.add(id);
                deleted.delete(id);
            } else {
                directory.delete(id);
                active.delete(id);
                deleted.add(id);
            }
        }
        writes.set(CANVAS_STORE_KEY, JSON.stringify({ ...header, storageRevision: document.storageRevision, ids: [...active], deleted: [...deleted] }));
        if (!await commit(storage, index.raw, writes, drafts?.expected)) continue;
        publish(scope, directory);
        return { document, durable, conflicts: drafts?.groups };
    }
    throw new Error("其他窗口正在修改画布，已保留待写内容，请重试");
}

export async function removeCanvasCache(scope: string) {
    const storage = localForageStorageForScope(scope);
    const { raw, header } = await readIndex(storage);
    const writes: Writes = new Map();
    for (const id of [...header.ids, ...header.deleted]) {
        writes.set(bodyKey(id), null);
        writes.set(summaryKey(id), null);
    }
    writes.set(CANVAS_STORE_KEY, null);
    if (!await commit(storage, raw, writes)) throw new Error("本地画布目录已改变，未清除缓存");
    publish(scope, new Map());
}
