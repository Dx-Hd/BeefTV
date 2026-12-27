import { nanoid } from "nanoid";
import { localForageStorageForScope, type ScopedStateStorage } from "@/lib/localforage-storage";
import { getActiveUserScope } from "@/lib/user-scope";
import type { CanvasProject } from "@/stores/canvas/use-canvas-store";
import { normalizeCanvasProjectGraph, sameCanvasContent } from "./canvas-content";

export type CanvasSyncDraft = { id: string; savedAt: string; project: CanvasProject };
const draftKey = (projectId: string) => `infinite-canvas:sync-drafts:${projectId}`;
export const draftIndexKey = "infinite-canvas:sync-draft-index";

function parseIndex(raw: string | null) {
    const ids: string[] = raw ? JSON.parse(raw) : [];
    if (!Array.isArray(ids) || ids.some((id) => typeof id !== "string" || !id)) throw new Error("本地画布草稿目录损坏");
    return ids;
}

function parseDrafts(raw: string | null, id: string): CanvasSyncDraft[] {
    const entries: CanvasSyncDraft[] = raw ? JSON.parse(raw) : [];
    if (!Array.isArray(entries) || entries.some((item) => item?.project?.id !== id)) {
        throw new Error("本地画布草稿内容异常，已保留原始记录");
    }
    return entries.map((item) => ({ ...item, project: normalizeCanvasProjectGraph(item.project) }));
}

export async function readAllCanvasSyncDrafts(scope = getActiveUserScope()) {
    const ids = parseIndex(await localForageStorageForScope(scope).getItem(draftIndexKey));
    return (await Promise.all(ids.map((id) => readCanvasSyncDrafts(id, scope)))).flat();
}

export async function readCanvasSyncDrafts(projectId: string, scope = getActiveUserScope()) {
    return parseDrafts(await localForageStorageForScope(scope).getItem(draftKey(projectId)), projectId);
}

// Both paths hold the canvas lock. Stage the original, unmerged branches so
// a single IndexedDB commit can preserve them alongside the body/tombstone.
export async function stageCanvasDrafts(storage: ScopedStateStorage, snapshots: CanvasProject[], writes: Map<string, string | null>) {
    const unique = [...new Set(snapshots.map((p) => p.id))];
    const names = [draftIndexKey, ...unique.map(draftKey)];
    const values = storage.readMany ? await storage.readMany(names) : await Promise.all(names.map((key) => storage.getItem(key)));
    const expected = new Map(names.map((key, i) => [key, values[i]]));
    const index = parseIndex(values[0]);
    const ids = new Set(index);
    const groups = new Map(unique.map((id, i) => [id, parseDrafts(values[i + 1], id)]));
    const changed = new Set<string>();
    for (const snapshot of snapshots) {
        const drafts = groups.get(snapshot.id)!;
        ids.add(snapshot.id);
        if (!drafts.some((draft) => sameCanvasContent(draft.project, snapshot))) {
            drafts.push({ id: nanoid(), savedAt: new Date().toISOString(), project: snapshot });
            changed.add(snapshot.id);
        }
    }
    if (ids.size !== index.length) writes.set(draftIndexKey, JSON.stringify([...ids]));
    for (const id of changed) writes.set(draftKey(id), JSON.stringify(groups.get(id)));
    return { expected, groups };
}
