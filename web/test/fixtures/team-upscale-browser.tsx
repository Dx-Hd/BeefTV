import { APP_STATE_STORE_NAME, localForageInstance } from "@/lib/localforage-storage";
import { resetInterruptedGeneration } from "@/lib/canvas/canvas-project-generation";
import { normalizeCanvasNodeTimestamps } from "@/lib/canvas/canvas-node-timestamps";
import { normalizeCanvasMediaNodeSemanticsList } from "@/lib/canvas/canvas-node-semantics";
import { onStorageNamespaceChange, setActiveUserScope } from "@/lib/user-scope";
import { restoreTeamUpscale, restoreTeamUpscaleBatch, syncTeamUpscaleReceipt, syncTeamUpscaleReceipts } from "@/pages/canvas/team-upscale-executor";
import { clearCanvasOperationJournal, clearCanvasPendingProjection, saveCanvasOperationJournal } from "@/services/canvas-operation-journal";
import { getUnconfirmedCanvasDiagnostic } from "@/services/local-workspace-repository";
import { useCanvasStore, type CanvasProject } from "@/stores/canvas/use-canvas-store";
import { assertCanvasSaveOwner, captureCanvasSaveOwner } from "@/services/canvas-backend-save-owner";
import { teamCanvasGeneration, teamCanvasIntentKey, teamUpscaleSharedCoordinator } from "@/services/team-canvas-generation";
import { createTeamUpscaleCoordinator, teamUpscaleIntentKey, type TeamUpscaleBatchIntent, type TeamUpscaleIntent } from "@/services/team-canvas-upscale";
import { createTeamUpscaleBatchCoordinator } from "@/services/team-canvas-upscale-batch";
import { startTeamCanvasSession } from "@/services/team-canvas-session";
import { removeCurrentTeamUpscaleIntent } from "@/services/team-upscale-intent-store";
import type { TeamSession } from "@/services/api/team-member";

const auth = { session: "fixture-session", member: { id: "member", teamId: "team", role: "editor", active: true, login: "fixture", displayName: "fixture" } } as TeamSession;
const session = startTeamCanvasSession(auth, "canvas");
setActiveUserScope(session.scope, { persist: false });
const store = localForageInstance(APP_STATE_STORE_NAME);
const upscale: TeamUpscaleIntent = { teamId: "team", memberId: "member", modelKey: "fixture::model", points: 8, request: { canvasId: "canvas", processorNodeId: "processor", sourceNodeId: "source", outputNodeId: "output", operationId: "original-operation", canvasRevision: 3, rateRevision: 2, quoteHash: "a".repeat(64) } };
const batch: TeamUpscaleBatchIntent = { kind: "batch", teamId: "team", memberId: "member", points: 16, request: { canvasId: "canvas", operationId: "original-batch", canvasRevision: 3, items: [{ processorNodeId: "processor", sourceNodeId: "source", outputNodeId: "output", rateRevision: 2, quoteHash: "a".repeat(64) }, { processorNodeId: "processor", sourceNodeId: "source-2", outputNodeId: "output-2", rateRevision: 2, quoteHash: "b".repeat(64) }] }, expectedItems: [{ outputNodeId: "output", points: 8, modelKey: "fixture::model" }, { outputNodeId: "output-2", points: 8, modelKey: "fixture::model" }] };
const normal = { request: { canvasId: "canvas", nodeId: "node", operationId: "normal-operation", canvasRevision: 3, configRevision: 1, rateRevision: 1 }, points: 8 };
const ups = createTeamUpscaleCoordinator(teamUpscaleSharedCoordinator);
const batches = createTeamUpscaleBatchCoordinator(teamUpscaleSharedCoordinator);
let unlock: (() => void) | undefined;
let ready = false;

const fixture = {
    clear: async () => { await store.removeItem(teamUpscaleIntentKey(session)); await store.removeItem(teamCanvasIntentKey(session)); },
    seedUpscale: () => store.setItem(teamUpscaleIntentKey(session), upscale),
    seedBatch: () => store.setItem(teamUpscaleIntentKey(session), batch),
    seedNormal: () => store.setItem(teamCanvasIntentKey(session), normal),
    readUpscale: () => store.getItem(teamUpscaleIntentKey(session)),
    hold: () => {
        ready = false;
        const pending = new Promise<void>(resolve => { unlock = resolve; });
        void teamUpscaleSharedCoordinator.exclusive(session, async () => { ready = true; await pending; });
    },
    held: () => ready,
    release: () => { unlock?.(); unlock = undefined; },
    attemptLock: async () => {
        try { await teamUpscaleSharedCoordinator.exclusive(session, async () => {}); return "acquired"; }
        catch (error) { return error instanceof Error ? error.message : String(error); }
    },
    attemptUpscale: async () => {
        try {
            await ups.generate(session, { prepare: async () => { throw new Error("prepare reached"); }, confirm: async () => true, unchanged: () => true, sync: async () => {} });
            return "accepted";
        } catch (error) { return error instanceof Error ? error.message : String(error); }
    },
    attemptBatch: async () => {
        try {
            await batches.generate(session, { prepare: async () => { throw new Error("prepare reached"); }, confirm: async () => true, unchanged: () => true, sync: async () => {} });
            return "accepted";
        } catch (error) { return error instanceof Error ? error.message : String(error); }
    },
    startBatch: async () => {
        try {
            await batches.generate(session, { prepare: async () => ({ canvasId: "canvas", revision: 3, items: batch.request.items.map(({ processorNodeId, sourceNodeId, outputNodeId }) => ({ processorNodeId, sourceNodeId, outputNodeId })) }), confirm: async () => true, unchanged: () => true, sync: async () => {} });
            return "accepted";
        } catch (error) { return error instanceof Error ? error.message : String(error); }
    },
    attemptNormal: async () => {
        try {
            await teamCanvasGeneration.generate(session, { prepare: async () => { throw new Error("prepare reached"); }, confirm: async () => true, unchanged: () => true, sync: async () => {} });
            return "accepted";
        } catch (error) { return error instanceof Error ? error.message : String(error); }
    },
    removeWithSwitch: async (at: number, isBatch = false) => {
        const owner = captureCanvasSaveOwner();
        const controller = new AbortController();
        const off = onStorageNamespaceChange(() => controller.abort());
        let checks = 0;
        try {
            await removeCurrentTeamUpscaleIntent(teamUpscaleIntentKey(session), isBatch ? batch : upscale, () => {
                checks++;
                if (checks === at) {
                    setActiveUserScope("fixture-away", { persist: false });
                    setActiveUserScope(session.scope, { persist: false });
                }
                assertCanvasSaveOwner(owner, session.canvasId);
            }, controller.signal);
            return { checks, removed: true };
        } catch (error) { return { checks, removed: false, error: error instanceof Error ? error.name : String(error) }; }
        finally { off(); }
    },
    restore: async () => {
        try { await restoreTeamUpscale(session, async () => {}); return "restored"; }
        catch (error) { return error instanceof Error ? error.message : String(error); }
    },
    restoreBatch: async () => {
        try { await restoreTeamUpscaleBatch(session, async () => {}); return "restored"; }
        catch (error) { return error instanceof Error ? error.message : String(error); }
    },
    switchAwayAndBack: () => {
        setActiveUserScope("fixture-away", { persist: false });
        setActiveUserScope(session.scope, { persist: false });
    },
    projection: async (dirty: boolean, isBatch = false, restored = false, editNode = false) => {
        const project = { id: "canvas", title: "画布", revision: 3, nodes: [{ id: "output", type: "image", position: { x: 0, y: 0 }, width: 100, height: 100, title: "结果", metadata: { taskId: "task", ...(restored ? { status: "loading" } : {}) } }, ...(isBatch ? [{ id: "output-2", type: "image", position: { x: 0, y: 150 }, width: 100, height: 100, title: "结果二", metadata: { taskId: "task-2", ...(restored ? { status: "loading" } : {}) } }] : [])], connections: [], chatSessions: [], activeChatId: null, createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z", backgroundMode: "grid", showImageInfo: false, viewport: { x: 0, y: 0, k: 1 }, directorScenes: [] } as CanvasProject;
        useCanvasStore.setState({ projects: [project], hydrated: true });
        await saveCanvasOperationJournal({ userScope: session.scope, canvasId: session.canvasId, confirmedRevision: 3, confirmedSnapshot: project, inFlight: null, pendingProjection: { identity: "fixture-projection", revision: 3, base: project, remote: project } });
        const before = getUnconfirmedCanvasDiagnostic(session.canvasId)?.reason;
        const charge = { id: "charge", teamId: "team", memberId: "member", canvasId: "canvas", nodeId: "output", taskId: "task", kind: "upscale", modelKey: "fixture::model", points: 8, status: "reserved", canvasRevision: 3, rateRevision: 2 } as const;
        let called = false;
        try {
            const readLive = () => {
                const nodes = restored ? normalizeCanvasMediaNodeSemanticsList(normalizeCanvasNodeTimestamps(resetInterruptedGeneration(project.nodes), { createdAt: project.createdAt, updatedAt: project.updatedAt })) : project.nodes;
                return { ...project, nodes: editNode ? nodes.map(node => node.id === "output-2" ? { ...node, title: "未保存的节点修改" } : node) : nodes, chatSessions: dirty ? [{ id: "unsaved", messages: [{ content: "草稿" }] }] as unknown as CanvasProject["chatSessions"] : [] };
            };
            const sync = async () => { called = true; await clearCanvasPendingProjection(session.canvasId, session.scope, "fixture-projection"); };
            if (isBatch) await syncTeamUpscaleReceipts(session, [charge, { ...charge, id: "charge-2", nodeId: "output-2", taskId: "task-2", canvasRevision: 4 }], readLive, () => {}, sync);
            else await syncTeamUpscaleReceipt(session, charge, readLive, () => {}, sync);
            return { before, called, after: getUnconfirmedCanvasDiagnostic(session.canvasId)?.reason || "clean" };
        } catch (error) { return { before, called, after: getUnconfirmedCanvasDiagnostic(session.canvasId)?.reason, error: error instanceof Error ? error.message : String(error) }; }
        finally { await clearCanvasOperationJournal(session.canvasId, session.scope); }
    },
};
(window as unknown as { upscaleFixture: typeof fixture }).upscaleFixture = fixture;
document.getElementById("root")!.textContent = "ready";
