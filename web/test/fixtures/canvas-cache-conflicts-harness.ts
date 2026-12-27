import { getActiveUserScope, setActiveUserScope } from "@/lib/user-scope";
import { readCanvasCache, saveCanvasCache } from "@/lib/canvas/canvas-cache-partitions";
import { flushCanvasStorePersistence, pendingCanvasStorePersistence, restoreCachedCanvas, useCanvasStore, type CanvasProject } from "@/stores/canvas/use-canvas-store";
import { projectSyncProgress } from "@/stores/use-sync-progress-store";
import { readAllCanvasSyncDrafts, readCanvasSyncDrafts, preserveCanvasSyncDraft } from "@/services/canvas-sync-drafts";
import { loadCanvasOperationJournal, recordConfirmedCanvasCommit, updateCanvasOperationJournal, setCanvasJournalStorageDelay } from "@/services/canvas-operation-journal";
import { acceptExternalCanvasRevision, syncLocalCanvasProjectToBackend } from "@/services/local-workspace-repository";
import { setWorkspaceCapabilitySnapshot } from "@/services/workspace-mode";

const project = (id: string, revision = 1): CanvasProject => ({
    id, revision, title: "原画布", createdAt: "2026-01-01", updatedAt: "2026-01-02",
    nodes: [{ id: "n", title: "原文", type: "text", position: { x: 0, y: 0 }, width: 100, height: 100 }],
    connections: [], chatSessions: [], activeChatId: null, backgroundMode: "dots", viewport: { x: 0, y: 0, k: 1 },
    showImageInfo: true, directorScenes: [],
});

async function start() {
    setActiveUserScope(new URL(location.href).searchParams.get("scope") || "drafts", { persist: false });
    setWorkspaceCapabilitySnapshot({ contractVersion: 1, profile: "local", capabilities: { localAssets: true, providerCalls: true, canvasDelta: true } });
    const scope = getActiveUserScope();
    await useCanvasStore.persist.rehydrate();
    const live = (id: string) => useCanvasStore.getState().openProject(id)!;
    const flush = () => flushCanvasStorePersistence();
    return {
        async seed(ids: string[]) {
            await saveCanvasCache(scope, { base: [], projects: ids.map((id) => project(id)), revision: 0, draft: () => false });
        },
        async open(ids: string[]) {
            for (const id of ids) await restoreCachedCanvas(id, scope);
        },
        async edit(id: string, change: { title?: string; text?: string; revision?: number; drop?: boolean; remove?: boolean }) {
            if (change.remove) useCanvasStore.getState().deleteProjects([id]);
            else {
                const { text, drop, ...patch } = change;
                const item = live(id);
                const nodes = !text ? item.nodes : [{ ...item.nodes[0], title: text }];
                const next = { ...item, ...patch, nodes: drop ? [] : nodes };
                useCanvasStore.setState((state) => ({ projects: state.projects.map((p) => p.id === id ? next : p) }));
            }
            await flush();
        },
        async read(id: string) {
            const result = await readCanvasCache(scope, [id]);
            return {
                active: result.state.projects[0], dead: result.tombstones.projects[id], live: live(id),
                phase: projectSyncProgress(id, scope)?.phase,
                message: projectSyncProgress(id, scope)?.message,
                drafts: (await readCanvasSyncDrafts(id, scope)).map((entry) => entry.project),
                queued: Boolean(pendingCanvasStorePersistence(scope)),
            };
        },
        allDrafts: async () => (await readAllCanvasSyncDrafts(scope)).map((entry) => entry.project),
        backup: (id: string, title = live(id).title) => preserveCanvasSyncDraft({ ...live(id), title }, scope),
        flush,
        sync: (id: string) => syncLocalCanvasProjectToBackend(id),
        resolve: (id: string) => acceptExternalCanvasRevision(id),
        journal: (id: string) => loadCanvasOperationJournal(id, scope),
        confirm: (id: string, revision: number, ackOperationId?: string) =>
            recordConfirmedCanvasCommit({ ...project(id, revision), title: revision === 1 ? "原画布" : "已确认" + revision }, scope, { ackOperationId }),
        submit: (id: string, operationId: string) => updateCanvasOperationJournal(id, scope, (current) => {
            if (current.inFlight) return;
            const expectedRevision = current.confirmedRevision;
            const document = { ...live(id), title: operationId };
            return { ...current, inFlight: { operationId, expectedRevision, payload: { canvasId: id, expectedRevision, document } } };
        }),
        hold() {
            let release!: () => void;
            const ready = new Promise<void>((resolve) => { release = resolve; });
            setCanvasJournalStorageDelay({ beforeSet: async () => {
                Object.assign(window, { waiting: true });
                await ready;
            } });
            Object.assign(window, { release: () => { setCanvasJournalStorageDelay(null); release(); } });
        },
    };
}

void start().then((fixture) => Object.assign(window, { fixture }));
