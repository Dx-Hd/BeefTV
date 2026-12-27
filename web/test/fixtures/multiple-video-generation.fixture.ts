import "../helpers/localforage-bun-memory";
import { mock } from "bun:test";
import { strict as assert } from "node:assert";
import { useCanvasStore } from "@/stores/canvas/use-canvas-store";
import { CanvasNodeType } from "@/types/canvas";

const original = await import("@/lib/canvas/canvas-project-generation");
const calls: any[] = [];
let saved: any;
let saveFails = false;
let expectedCount = 4;
const pending: Array<() => void> = [];
mock.module("@/services/local-workspace-repository", () => ({ persistCanvasDocument: async (_id: string, patch: any) => {
    if (saveFails) throw new Error("save failed");
    saved = structuredClone(patch);
    useCanvasStore.getState().updateProject("canvas", patch);
} }));
mock.module("@/services/canvas-generation-target", () => ({ persistCanvasGenerationTarget: async () => {} }));
mock.module("@/lib/canvas/canvas-project-generation", () => ({ ...original,
    runCanvasGenerationTaskToConsumer: async (input: any, deps: any) => {
        assert.equal(saved.nodes.filter((n: any) => n.metadata?.taskClientOperationId).length, expectedCount);
        calls.push(input);
        await deps.prepareTarget(input);
        deps.onSubmission({ taskClientOperationId: input.clientOperationId, generationSubmissionState: "submitting" });
        if (calls.indexOf(input) === 1) {
            deps.onSubmission({ taskClientOperationId: input.clientOperationId, generationSubmissionState: "unknown" });
            throw new Error("receipt unavailable");
        }
        await new Promise<void>(resolve => pending.push(resolve));
        deps.bindTask({ id: `task-${input.nodeId}`, status: "succeeded", clientOperationId: input.clientOperationId });
        await deps.consumeTask({ id: `task-${input.nodeId}` });
    },
}));
const { executeVideoGeneration, CanvasVideoPartialFailure } = await import("@/pages/canvas/canvas-media-generation-executors");
const source: any = { id: "source", type: CanvasNodeType.Video, title: "source", position: { x: 0, y: 0 }, width: 200, height: 100, metadata: { videoOutputCount: 4 } };
useCanvasStore.setState({ projects: [{ id: "canvas", nodes: [source], connections: [] } as any] });
const nodesRef = { current: [source] };
let resultIds: string[] = [];
let errors: string[] = [];
const execution: any = {
    projectId: "canvas", nodeId: "source", sourceNode: source, canvasNodes: [source], canvasConnections: [], nodesRef,
    prompt: "test @[node:image]", effectivePrompt: "test 图片1", generationConfig: { size: "16:9", model: "fixture" },
    generationContext: { prompt: "test", referenceImages: [], referenceVideos: [], referenceAudios: [], resolvedCharacterVersions: [], resolvedCharacterVoices: [] },
    controller: new AbortController(), videoOutputCount: 4, styleMetadata: {}, skillMetadata: {},
    setNodes: (value: any) => { nodesRef.current = typeof value === "function" ? value(nodesRef.current) : value; },
    setConnections: () => {}, registerPendingNodeIds: (ids: string[]) => { resultIds = ids; },
    startGenerationRequest: () => {}, finishGenerationRequest: () => {},
    bindGenerationTask: (id: string, task: any) => { nodesRef.current = nodesRef.current.map(n => n.id === id ? { ...n, metadata: { ...n.metadata, taskId: task.id, generationSubmissionState: "accepted" } } : n); },
    applyGenerationTaskResult: async () => {}, showError: (message: string) => { errors.push(message); },
};
const running = executeVideoGeneration(execution);
while (pending.length < 3) await new Promise(resolve => setTimeout(resolve, 1));
assert.equal(calls.length, 4);
assert.equal(new Set(calls.map(call => call.clientOperationId)).size, 4);
assert.equal(new Set(resultIds).size, 4);
assert.deepEqual(new Set(saved.nodes.filter((n: any) => n.metadata?.taskClientOperationId).map((n: any) => n.id)), new Set(resultIds));
assert.ok(saved.nodes.filter((n: any) => n.metadata?.taskClientOperationId).every((n: any) => n.metadata.composerContent === "test @[node:image]" && n.metadata.prompt === "test 图片1"));
assert.equal(nodesRef.current.find(n => n.id === calls[1].nodeId)?.metadata.generationSubmissionState, "unknown");
pending.forEach(resolve => resolve());
await assert.rejects(running, CanvasVideoPartialFailure);
assert.equal(errors.length, 1);
assert.equal(nodesRef.current.filter(n => n.metadata?.taskId).length, 3);
assert.equal(nodesRef.current.find(n => n.id === calls[1].nodeId)?.metadata.generationSubmissionState, "unknown");

expectedCount = 2;
calls.length = 0;
pending.length = 0;
errors = [];
useCanvasStore.setState({ projects: [{ id: "canvas", nodes: [source], connections: [] } as any] });
nodesRef.current = [source];
execution.videoOutputCount = 2;
const twoVideos = executeVideoGeneration(execution);
while (pending.length < 1) await new Promise(resolve => setTimeout(resolve, 1));
assert.equal(calls.length, 2);
assert.equal(new Set(calls.map(call => call.clientOperationId)).size, 2);
pending.forEach(resolve => resolve());
await assert.rejects(twoVideos, CanvasVideoPartialFailure);
assert.equal(errors.length, 1);

saveFails = true;
calls.length = 0;
useCanvasStore.setState({ projects: [{ id: "canvas", nodes: [source], connections: [] } as any] });
nodesRef.current = [source];
await assert.rejects(executeVideoGeneration(execution), /save failed/);
assert.equal(calls.length, 0);
console.log("PASS: planned four unique tasks, isolated unknown receipt and save failure");
