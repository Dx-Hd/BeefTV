import { expect, mock, spyOn, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { App } from "antd";
import { useCanvasGenerationExecutor } from "@/pages/canvas/use-canvas-generation-executor";
import * as storedRetry from "@/services/canvas-video-retry";
import { createCanvasPageUiStore } from "@/stores/canvas/use-canvas-page-ui-store";
import type { GenerationTask } from "@/services/api/task-center";
import { CanvasNodeType, type CanvasNodeData } from "@/types/canvas";

test("batch executor retries the saved task and never hydrates today's canvas inputs", async () => {
    const app = spyOn(App, "useApp").mockReturnValue({ message: { warning: mock(), success: mock(), error: mock(), info: mock(), destroy: mock(), loading: mock() }, modal: {}, notification: {} } as unknown as ReturnType<typeof App.useApp>);
    const task = { id: "original", projectId: "canvas", type: "canvas_image", status: "succeeded" } as GenerationTask;
    const retry = spyOn(storedRetry, "retryStoredCanvasGeneration").mockImplementation(async (_id, _mode, _signal, onUpdate) => { onUpdate({ ...task, status: "queued" }); return task; });
    const node: CanvasNodeData = { id: "target", type: CanvasNodeType.Image, title: "image", position: { x: 0, y: 0 }, width: 320, height: 240, metadata: { status: "idle", retryOf: "original" } };
    const nodesRef = { current: [node] };
    const results: string[] = [];
    let generate!: ReturnType<typeof useCanvasGenerationExecutor>;
    function Harness() {
        generate = useCanvasGenerationExecutor({
            pageUi: createCanvasPageUiStore(), projectId: "canvas", addedSkills: [], assets: [], nodesRef, connectionsRef: { current: [] },
            setNodes: (value) => { nodesRef.current = typeof value === "function" ? value(nodesRef.current) : value; }, setConnections: () => {}, setRunningNodeId: () => {},
            startGenerationRequest: (_id, _origin, _running, controller) => controller || new AbortController(), finishGenerationRequest: () => {},
            bindGenerationTask: (id, update) => { nodesRef.current = nodesRef.current.map((item) => item.id === id ? { ...item, metadata: { ...item.metadata, taskId: update.id } } : item); },
            applyGenerationTaskResult: async (id, _result, owned) => { expect(owned?.()).toBe(true); results.push(id); },
        });
        return null;
    }
    try {
        renderToStaticMarkup(createElement(Harness));
        await generate("target", "image", "changed role prompt", { retryContext: { retryOf: "original", attemptGroupId: "original", clientOperationId: "retry:one" }, waitForTaskCapacity: true });
        expect(retry).toHaveBeenCalledTimes(1);
        expect(retry.mock.calls[0]?.[0]).toBe("original");
        expect(retry.mock.calls[0]?.[4]).toEqual({ projectId: "canvas", nodeIds: ["target"] });
        expect(results).toEqual(["target"]);
    } finally {
        retry.mockRestore();
        app.mockRestore();
    }
});

test("a storyboard batch retries a native image group as one task and restores its children", async () => {
    const app = spyOn(App, "useApp").mockReturnValue({ message: { warning: mock(), success: mock(), error: mock(), info: mock(), destroy: mock(), loading: mock() }, modal: {}, notification: {} } as unknown as ReturnType<typeof App.useApp>);
    const task = { id: "original", projectId: "canvas", type: "canvas_image", status: "succeeded" } as GenerationTask;
    const retry = spyOn(storedRetry, "retryStoredCanvasGeneration").mockImplementation(async (_id, _mode, _signal, onUpdate) => { onUpdate({ ...task, status: "queued" }); return task; });
    const makeNode = (id: string, metadata: CanvasNodeData["metadata"]): CanvasNodeData => ({ id, type: CanvasNodeType.Image, title: id, position: { x: 0, y: 0 }, width: 320, height: 240, metadata });
    const nodesRef = { current: [
        makeNode("root", { status: "idle", retryOf: "original", isBatchRoot: true, batchChildIds: ["one", "two"] }),
        makeNode("one", { status: "error", batchRootId: "root", taskId: "original", taskOutputIndex: 0 }),
        makeNode("two", { status: "error", batchRootId: "root", taskId: "original", taskOutputIndex: 1 }),
    ] };
    const results: string[] = [];
    let generate!: ReturnType<typeof useCanvasGenerationExecutor>;
    function Harness() {
        generate = useCanvasGenerationExecutor({
            pageUi: createCanvasPageUiStore(), projectId: "canvas", addedSkills: [], assets: [], nodesRef, connectionsRef: { current: [] },
            setNodes: (value) => { nodesRef.current = typeof value === "function" ? value(nodesRef.current) : value; }, setConnections: () => {}, setRunningNodeId: () => {},
            startGenerationRequest: (_id, _origin, _running, controller) => controller || new AbortController(), finishGenerationRequest: () => {},
            bindGenerationTask: (id, update) => { nodesRef.current = nodesRef.current.map((node) => node.id === id ? { ...node, metadata: { ...node.metadata, taskId: update.id, status: "loading" } } : node); },
            applyGenerationTaskResult: async (id, _result, owned) => {
                expect(owned?.()).toBe(true);
                results.push(id);
                nodesRef.current = nodesRef.current.map((node) => node.id === id ? { ...node, metadata: { ...node.metadata, status: "success", content: `image:${id}` } } : node);
            },
        });
        return null;
    }
    try {
        renderToStaticMarkup(createElement(Harness));
        await generate("root", "image", "changed role prompt", { retryContext: { retryOf: "original", attemptGroupId: "original", clientOperationId: "retry:one" }, waitForTaskCapacity: true });
        expect(retry).toHaveBeenCalledTimes(1);
        expect(retry.mock.calls[0]?.[4]).toEqual({ projectId: "canvas", nodeIds: ["one", "two"] });
        expect(results).toEqual(["one", "two"]);
        expect(nodesRef.current[0]!.metadata).toMatchObject({ status: "success", primaryImageId: "one", content: "image:one" });
    } finally {
        retry.mockRestore();
        app.mockRestore();
    }
});
