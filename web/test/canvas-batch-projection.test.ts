import { afterEach, expect, spyOn, test } from "bun:test";
import * as storage from "@/lib/localforage-storage";
import { getActiveUserScope } from "@/lib/user-scope";
import { bindBackendCanvasGenerationResult } from "@/services/canvas-generation-consumer";
import { loadCanvasOperationJournal, resetCanvasOperationJournalMemory, saveCanvasOperationJournal } from "@/services/canvas-operation-journal";
import { confirmedBatchTarget, expandBatchReceipt, onlyBatchProgress } from "@/services/canvas-batch-projection";
import { setWorkspaceCapabilitySnapshot } from "@/services/workspace-mode";
import { resetLocalCanvasBackendSaveState } from "@/services/local-workspace-repository";
import { useCanvasStore, withCanvasStorePersistenceSuppressed, type CanvasProject } from "@/stores/canvas/use-canvas-store";
import type { GenerationTask } from "@/services/api/task-center";
import type { CanvasTaskBindReceipt, WorkspaceOperationResult } from "@/services/api/operations";
import { CanvasNodeType } from "@/types/canvas";

const operationId = "attach-node:result:target:0";
const task: GenerationTask = {
    id: "result", clientOperationId: "batch:b:row:0", projectId: "test", type: "canvas_video", prompt: "景别",
    status: "succeeded", attempts: 1, createdAt: "2026-01-01T00:00:00Z", updatedAt: "2026-01-02T00:00:00Z",
    outputs: [{ outputIndex: 0, mediaType: "video", resourceId: "media", materializedAssetId: "asset" }],
};
const target = { task, operationId, canvasId: "test", nodeId: "target", outputIndex: 0 };
function snapshot(): CanvasProject {
    return {
        id: "test", title: "项目", revision: 20, createdAt: task.createdAt, updatedAt: task.createdAt,
        nodes: [...["target", "sibling"].map((id, i) => ({
            id, title: id, type: CanvasNodeType.Video, width: 320, height: 180, position: { x: i * 100, y: 0 },
            metadata: { taskId: i ? "sibling" : task.id, taskClientOperationId: i ? "batch:b:other:0" : task.clientOperationId, taskBatchId: "b",
                generationSubmissionState: "accepted", prompt: "景别", status: "loading", taskStatus: "queued", taskProgress: 0 },
        } as const)), {
            id: "script", title: "分镜", type: CanvasNodeType.Script, position: { x: 0, y: 400 }, width: 320, height: 180,
            metadata: { generationBatches: [{
                id: "b", sourceNodeId: "script", projectId: "test", mode: "storyboard_video", status: "running",
                server: { state: "running", revision: 1 }, createdAt: task.createdAt, updatedAt: task.createdAt,
                items: ["target", "sibling"].map((nodeId, i) => ({
                    id: i ? "other" : "row", taskId: i ? "sibling" : task.id, rowId: String(i), nodeId, retryCount: 0, status: "queued",
                })),
            }] },
        }],
        connections: [], chatSessions: [], activeChatId: null, backgroundMode: "grid", showImageInfo: false,
        viewport: { x: 0, y: 0, k: 1 }, directorScenes: [],
    };
}

function response(): WorkspaceOperationResult<CanvasTaskBindReceipt> {
    const node = snapshot().nodes[0];
    const content = "/api/resources/media/file", storageKey = "resource:media";
    return {
        op: "canvas.task.bind", opId: operationId, revision: 21, replayed: false,
        result: {
            projectionRevision: 20, revision: 21, updatedAt: task.updatedAt, applied: true, alreadyBound: false,
            canvasId: "test", taskId: task.id, nodeId: "target", outputIndex: 0, effectKey: operationId,
            bindingStatus: "bound", mediaType: "video", resourceId: "media", storageKey, content,
            node: { ...node, metadata: { ...node.metadata, taskType: task.type, status: "success", taskStatus: "succeeded",
                generationEffectKeys: [operationId], storageKey, content, taskProgress: 100 } },
        },
    };
}

function progress() {
    const doc = snapshot();
    doc.nodes.slice(0, 2).forEach((node, i) => {
        node.updatedAt = task.updatedAt;
        Object.assign(node.metadata!, { taskStage: "running", taskStatus: i ? "running" : "succeeded", taskProgress: i ? 40 : 100, taskUpdatedAt: task.updatedAt });
    });
    return doc;
}

test("隔离批次正常进度，删除、人工修改、用户素材、重投、外部版本均必须预存", () => {
    const base = confirmedBatchTarget(snapshot(), target)!;
    expect(onlyBatchProgress(base, progress(), task)).toBe(true);
    const unsafe = [
        (doc: CanvasProject) => { doc.title = "人工标题"; },
        (doc: CanvasProject) => { doc.nodes.reverse(); },
        (doc: CanvasProject) => { doc.nodes.pop(); },
        (doc: CanvasProject) => { doc.nodes[0].position.x += 10; },
        (doc: CanvasProject) => { doc.nodes[0].metadata!.prompt = "修改提示"; },
        (doc: CanvasProject) => { doc.nodes[1].metadata!.storageKey = "resource:manual"; },
        (doc: CanvasProject) => { doc.nodes[0].metadata!.taskClientOperationId = "batch:b:row:1"; },
        (doc: CanvasProject) => { doc.nodes[0].metadata!.taskId = "replacement"; },
        (doc: CanvasProject) => { doc.nodes[0].metadata!.taskBatchId = undefined; },
        (doc: CanvasProject) => { doc.nodes[1].metadata!.taskStatus = "cancelled"; },
        (doc: CanvasProject) => { doc.nodes[0].metadata!.taskOutcome = { phase: "retrievable", reason: "wait", regenerate: "blocked" }; },
        (doc: CanvasProject) => { doc.revision = 21; },
        (doc: CanvasProject) => { doc.nodes[2].metadata!.generationBatches![0].server!.state = "paused"; },
        (doc: CanvasProject) => { doc.nodes[2].metadata!.generationBatches![0].items.reverse(); },
        (doc: CanvasProject) => { doc.nodes[2].metadata!.generationBatches![0].items[1].status = "succeeded"; },
        (doc: CanvasProject) => { doc.nodes[2].metadata!.generationBatches![0].items[1].retryCount = 1; },
    ];
    for (const mutate of unsafe) {
        const edited = progress();
        mutate(edited);
        expect(onlyBatchProgress(base, edited, task)).toBe(false);
    }
    expect(confirmedBatchTarget(undefined, target)).toBeUndefined();
    expect(confirmedBatchTarget(snapshot(), { ...target, task: { ...task, clientOperationId: "other" } })).toBeUndefined();
    expect(onlyBatchProgress(base, progress(), { ...task, retryOf: "retry" })).toBe(false);
});

test("同批次已绑定镜头只结算状态和时间，不跳过手工素材变更", () => {
    const base = snapshot();
    Object.assign(base.nodes[1].metadata!, {
        status: "success", taskStatus: "succeeded", taskOutcome: { phase: "ready" }, resultOrigin: "generated", nodeRole: "result",
        generationEffectKeys: ["attach-node:sibling:sibling:0"], storageKey: "resource:other", content: "/api/resources/other/file",
    });
    Object.assign(base.nodes[0].metadata!, { taskStatus: "running", taskOutcome: { phase: "fetching" }, taskErrorCode: "DELIVERY_PENDING" });
    const current = structuredClone(base);
    current.nodes[0] = progress().nodes[0];
    current.nodes[1].metadata!.taskCompletedAt = task.updatedAt;
    Object.assign(current.nodes[2].metadata!.generationBatches![0].items[1], { status: "succeeded", submissionUncertain: false });
    const projection = confirmedBatchTarget(base, target)!;
    expect(onlyBatchProgress(projection, current, task)).toBe(true);
    current.nodes[1].metadata!.storageKey = "resource:manual";
    expect(onlyBatchProgress(projection, current, task)).toBe(false);
});

test("已确认的失败同伴无变化时不重复预存，编辑失败原因或重试仍要求保存", () => {
    const base = snapshot();
    Object.assign(base.nodes[1].metadata!, { status: "error", taskStatus: "failed", errorDetails: "请求未发出",
        taskOutcome: { phase: "failed", reason: "request_not_sent", regenerate: "allowed" } });
    Object.assign(base.nodes[2].metadata!.generationBatches![0].items[1], { status: "failed", errorDetails: "请求未发出" });
    const projection = confirmedBatchTarget(base, target)!;
    const current = structuredClone(base);
    current.nodes[0] = progress().nodes[0];
    current.nodes[2].metadata!.generationBatches![0].items[0].status = "running";
    expect(onlyBatchProgress(projection, current, task)).toBe(true);
    const changed = structuredClone(current);
    changed.nodes[1].metadata!.errorDetails = "已提交待核对";
    expect(onlyBatchProgress(projection, changed, task)).toBe(false);
    current.nodes[2].metadata!.generationBatches![0].items[1].retryCount++;
    expect(onlyBatchProgress(projection, current, task)).toBe(false);
});

test("精简回执精确对应一个已确认目标，拒绝错误版本、错误输出或缺失字段", () => {
    const base = confirmedBatchTarget(snapshot(), target)!;
    const expanded = expandBatchReceipt(base, target, response())!;
    expect(expanded.revision).toBe(21);
    expect(expanded.nodes[0].metadata?.storageKey).toBe("resource:media");
    expect(expanded.nodes[1]).toEqual(base.base.nodes[1]);
    expect(base.base).toEqual(snapshot());
    const duplicate = snapshot();
    duplicate.nodes[1].id = "target";
    expect(confirmedBatchTarget(duplicate, target)).toBeUndefined();
    for (const change of [
        { projectionRevision: 19 }, { revision: 22 }, { bindingStatus: "deleted" }, { effectKey: "other" }, { taskId: "other" },
        { resourceId: "other" }, { outputIndex: 1 }, { canvasId: "other" }, { nodeId: "other" }, { node: { id: "target" } },
        { node: { ...response().result.node, title: "被修改" } }, { updatedAt: "invalid" },
    ]) {
        const item = response();
        Object.assign(item.result, change);
        expect(expandBatchReceipt(base, target, item)).toBeUndefined();
    }
});

afterEach(() => {
    setWorkspaceCapabilitySnapshot(null);
    resetCanvasOperationJournalMemory();
    resetLocalCanvasBackendSaveState();
});

for (const scenario of ["normal", "invalid", "old", "inflight", "edit"] as const) {
    test("真实绑定队列使用已确认快照 " + scenario, async () => {
        const memory = new Map<string, string>();
        const mock = spyOn(storage, "localForageStorageForScope").mockImplementation(() => ({
            getItem: async (key) => memory.get(key) || null,
            setItem: async (key, value) => { memory.set(key, value); },
            removeItem: async (key) => { memory.delete(key); },
        }));
        try {
            setWorkspaceCapabilitySnapshot({ contractVersion: 1, profile: "local", capabilities: { localAssets: true, providerCalls: true, canvasBatches: scenario !== "old" } });
            const base = snapshot();
            const live = progress();
            if (scenario === "edit") live.nodes[1].title = "保留编辑";
            withCanvasStorePersistenceSuppressed(() => useCanvasStore.setState({ projects: [live] }));
            await saveCanvasOperationJournal({
                canvasId: "test", userScope: getActiveUserScope(), confirmedSnapshot: base, confirmedRevision: 20, pendingProjection: null,
                inFlight: scenario === "inflight" ? { operationId: "save", expectedRevision: 20, payload: { document: base, expectedRevision: 20, canvasId: "test" } } : null,
            });
            let saves = 0;
            const calls: Array<{ operationId: string; revision?: number }> = [];
            let projected: CanvasProject | undefined;
            await bindBackendCanvasGenerationResult({
                canvasId: "test", nodeId: "target", task, isCurrent: () => true, nodesRef: { current: live.nodes }, setNodes: () => {},
                runtime: {
                    hydrateOutputs: async () => undefined,
                    persistDocument: async () => { saves++; },
                    bindOutput: async (input) => {
                        calls.push({ operationId: input.operationId, revision: input.projectionRevision });
                        const item = response();
                        if (!input.projectionRevision) {
                            item.result.canvas = { ...base, revision: 21, nodes: [item.result.node, base.nodes[1]] };
                        } else if (scenario === "invalid") item.result.effectKey = "stale";
                        return item;
                    },
                    adoptConfirmedProjection: async (doc) => { projected = doc; return doc; },
                },
            });
            expect(calls.every((item) => item.operationId === operationId)).toBe(true);
            expect(calls.map((item) => item.revision)).toEqual(scenario === "invalid" ? [20, undefined] : [scenario === "old" || scenario === "inflight" ? undefined : 20]);
            expect(saves).toBe(["edit", "inflight", "old"].includes(scenario) ? 1 : 0);
            expect(projected?.nodes[1].title).toBe("sibling");
            expect(projected?.nodes[1].metadata?.taskStatus).toBe("queued");
            expect((await loadCanvasOperationJournal("test")).confirmedRevision).toBe(20);
        } finally { mock.mockRestore(); }
    });
}
