import { expect, test, mock, spyOn } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { App } from "antd";
import * as canvasProjectGeneration from "../src/lib/canvas/canvas-project-generation";
import { useCanvasGenerationRetry } from "../src/pages/canvas/use-canvas-generation-retry";
import type { GenerationTask } from "../src/services/api/task-center";
import * as taskCenter from "../src/services/api/task-center";
import * as canvasVideoRetry from "../src/services/canvas-video-retry";
import { defaultConfig } from "../src/stores/use-config-store";
import { CanvasNodeType, type CanvasNodeData } from "../src/types/canvas";
import { retryStoredCanvasVideo } from "../src/services/canvas-video-retry";

test("video retry reuses the persisted task without reading changed canvas inputs", async () => {
    const task = { id: "original", type: "canvas_video", status: "failed", outcome: { phase: "failed", regenerate: "allowed", reason: "task_failed" }, prompt: "original compiled prompt" } as GenerationTask;
    const queryGenerationTask = mock(async () => task);
    const retryGenerationTask = mock(async (_id: string, _options?: unknown) => ({ ...task, status: "queued" as const }));
    const waitForGenerationTask = mock(async () => ({ ...task, status: "succeeded" as const }));
    const result = await retryStoredCanvasVideo(task.id, new AbortController().signal, () => {}, { queryGenerationTask, retryGenerationTask, waitForGenerationTask });
    expect(retryGenerationTask.mock.calls[0]?.[0]).toBe("original");
    expect(result.prompt).toBe(task.prompt);
    expect(waitForGenerationTask.mock.calls[0]?.[0]).toBe(task.id);
});

test("cancelled observation cannot start a paid retry", async () => {
    const controller = new AbortController();
    const task = { id: "original", type: "canvas_video", status: "failed" } as GenerationTask;
    const retryGenerationTask = mock(async () => task);
    await expect(retryStoredCanvasVideo(task.id, controller.signal, () => {}, {
        queryGenerationTask: async () => { controller.abort(); return task; },
        retryGenerationTask,
        waitForGenerationTask: async () => task,
    })).rejects.toThrow();
    expect(retryGenerationTask).not.toHaveBeenCalled();
});

test("accepted or completed original videos are recovered instead of resubmitted", async () => {
    for (const status of ["running", "succeeded"] as const) {
        const task = { id: "original", type: "canvas_video", status, outcome: status === "running" ? { phase: "running", regenerate: "blocked", reason: "task_running" } : { phase: "ready", regenerate: "allowed", reason: "result_ready" } } as GenerationTask;
        const retryGenerationTask = mock(async () => task);
        await retryStoredCanvasVideo(task.id, new AbortController().signal, () => {}, {
            queryGenerationTask: async () => task, retryGenerationTask, waitForGenerationTask: async () => task,
        });
        expect(retryGenerationTask).not.toHaveBeenCalled();
    }
});

test("useCanvasGenerationRetry never rebuilds a video when the stored request cannot be retried", async () => {
    const readyChannel = {
        ...defaultConfig.channels[0]!,
        id: "beeftv",
        pinned: true,
        baseUrl: "https://api.example.com",
        apiKey: "test-key",
        hasApiKey: true,
        models: ["fixture-video-model"],
    };
    const buildConfigSpy = spyOn(canvasProjectGeneration, "buildGenerationConfig").mockReturnValue({
        ...defaultConfig,
        model: "fixture-video-model",
        videoModel: "fixture-video-model",
        baseUrl: "https://api.example.com",
        apiKey: "test-key",
        channels: [readyChannel],
    });
    const storedRetrySpy = spyOn(canvasVideoRetry, "retryStoredCanvasVideo").mockRejectedValue(new Error("原任务不是画布视频任务，无法按原输入重试"));
    const consumerCalls: Array<Record<string, unknown>> = [];
    const consumerSpy = spyOn(canvasProjectGeneration, "runCanvasGenerationTaskToConsumer").mockImplementation(async (input) => {
        consumerCalls.push(input as unknown as Record<string, unknown>);
        return { id: "fallback-video-task", type: "canvas_video", status: "succeeded" } as GenerationTask;
    });

    const nodeWithPrompt: CanvasNodeData = {
        id: "video-1",
        type: CanvasNodeType.Video,
        title: "分镜视频 1",
        position: { x: 0, y: 0 },
        width: 320,
        height: 180,
        metadata: {
            status: "error",
            taskId: "storyboard-task-1",
            prompt: "雨夜街头镜头推进",
            errorDetails: "旧错误",
        },
    };
    const nodeWithoutPrompt: CanvasNodeData = {
        id: "video-2",
        type: CanvasNodeType.Video,
        title: "分镜视频 2",
        position: { x: 0, y: 240 },
        width: 320,
        height: 180,
        metadata: {
            status: "error",
            taskId: "storyboard-task-2",
            prompt: "   ",
            errorDetails: "旧错误",
        },
    };

    const nodesRef = { current: [nodeWithPrompt, nodeWithoutPrompt] };
    let retry!: ReturnType<typeof useCanvasGenerationRetry>;
    function Harness() {
        retry = useCanvasGenerationRetry({
            projectId: "project-retry-test",
            addedSkills: [],
            assets: [],
            nodesRef,
            connectionsRef: { current: [] },
            setNodes: (updater) => {
                nodesRef.current = typeof updater === "function" ? updater(nodesRef.current) : updater;
            },
            setRunningNodeId: () => {},
            startGenerationRequest: () => new AbortController(),
            finishGenerationRequest: () => {},
            bindGenerationTask: () => {},
            applyGenerationTaskResult: async () => {},
            regenerateImageBatch: async () => {},
            regenerateTeamNode: async () => {},
        });
        return null;
    }

    try {
        renderToStaticMarkup(createElement(Harness));
        await retry(nodeWithPrompt);
        expect(consumerCalls).toHaveLength(0);
        expect(nodesRef.current.find((item) => item.id === "video-1")?.metadata?.generationErrorSummary).toBe("原任务不是画布视频任务，无法按原输入重试");

        await retry(nodeWithoutPrompt);
        expect(consumerCalls).toHaveLength(0);
        const updatedWithoutPrompt = nodesRef.current.find((item) => item.id === "video-2");
        expect(updatedWithoutPrompt?.metadata?.status).toBe("error");
        expect(updatedWithoutPrompt?.metadata?.generationErrorSummary).toBe("原任务不是画布视频任务，无法按原输入重试");
        expect(updatedWithoutPrompt?.metadata?.errorDetails).toBe("原任务不是画布视频任务，无法按原输入重试");
    } finally {
        buildConfigSpy.mockRestore();
        storedRetrySpy.mockRestore();
        consumerSpy.mockRestore();
    }
});

test("one persisted native image task restores all of its batch outputs", async () => {
    const task = { id: "original", projectId: "canvas", type: "canvas_image", status: "succeeded" } as GenerationTask;
    const stored = spyOn(canvasVideoRetry, "retryStoredCanvasGeneration").mockImplementation(async (_id, _mode, _signal, update) => {
        update({ ...task, status: "queued" });
        return task;
    });
    const makeNode = (id: string, metadata: CanvasNodeData["metadata"]): CanvasNodeData => ({ id, type: CanvasNodeType.Image, title: id, position: { x: 0, y: 0 }, width: 320, height: 240, metadata });
    const nodesRef = { current: [
        makeNode("root", { status: "error", taskId: "original", isBatchRoot: true, batchChildIds: ["one", "two"] }),
        makeNode("one", { status: "error", taskId: "original", batchRootId: "root", taskOutputIndex: 0 }),
        makeNode("two", { status: "error", taskId: "original", batchRootId: "root", taskOutputIndex: 1 }),
    ] };
    const applied: string[] = [];
    let retry!: ReturnType<typeof useCanvasGenerationRetry>;
    function Harness() {
        retry = useCanvasGenerationRetry({
            projectId: "canvas", addedSkills: [], assets: [], nodesRef, connectionsRef: { current: [] },
            setNodes: (value) => { nodesRef.current = typeof value === "function" ? value(nodesRef.current) : value; },
            setRunningNodeId: () => {}, startGenerationRequest: () => new AbortController(), finishGenerationRequest: () => {},
            bindGenerationTask: (id, update) => { nodesRef.current = nodesRef.current.map((node) => node.id === id ? { ...node, metadata: { ...node.metadata, taskId: update.id, status: "loading" } } : node); },
            applyGenerationTaskResult: async (id, _task, owned) => {
                expect(owned?.()).toBe(true);
                applied.push(id);
                nodesRef.current = nodesRef.current.map((node) => node.id === id ? { ...node, metadata: { ...node.metadata, status: "success", content: `image:${id}` } } : node);
            },
            regenerateImageBatch: async () => { throw new Error("must not create another batch"); }, regenerateTeamNode: async () => {},
        });
        return null;
    }
    try {
        renderToStaticMarkup(createElement(Harness));
        await retry(nodesRef.current[0]!);
        expect(stored).toHaveBeenCalledTimes(1);
        expect(stored.mock.calls[0]?.[4]).toEqual({ projectId: "canvas", nodeIds: ["one", "two"] });
        expect(applied).toEqual(["one", "two"]);
        expect(nodesRef.current[0]!.metadata).toMatchObject({ status: "success", primaryImageId: "one", content: "image:one" });
    } finally {
        stored.mockRestore();
    }
});

test("a stale confirmation cannot replace a task the backend now reports as retrievable", async () => {
    const channel = { ...defaultConfig.channels[0]!, id: "beeftv", pinned: true, baseUrl: "https://api.example.com", apiKey: "test-key", hasApiKey: true, models: ["fixture-image-model"] };
    const config = spyOn(canvasProjectGeneration, "buildGenerationConfig").mockReturnValue({ ...defaultConfig, model: "fixture-image-model", imageModel: "fixture-image-model", baseUrl: "https://api.example.com", apiKey: "test-key", channels: [channel] });
    const detail = spyOn(taskCenter, "queryGenerationTask").mockResolvedValue({
        id: "original", projectId: "canvas", type: "canvas_image", status: "failed",
        outcome: { phase: "retrievable", regenerate: "blocked", reason: "submission_unknown" },
        inputJson: JSON.stringify({ mode: "image", metadata: { nodeId: "image", resolvedCharacterVersions: [] } }),
    } as GenerationTask);
    const submit = spyOn(canvasProjectGeneration, "runCanvasGenerationTaskToConsumer").mockImplementation(async () => { throw new Error("must not create a replacement task"); });
    const node: CanvasNodeData = { id: "image", type: CanvasNodeType.Image, title: "image", position: { x: 0, y: 0 }, width: 320, height: 240, metadata: { status: "error", taskId: "original", prompt: "画面", taskOutcome: { phase: "failed", regenerate: "confirm", reason: "charged_result_unrecoverable" } } };
    const nodesRef = { current: [node] };
    let retry!: ReturnType<typeof useCanvasGenerationRetry>;
    function Harness() {
        retry = useCanvasGenerationRetry({
            projectId: "canvas", addedSkills: [], assets: [], nodesRef, connectionsRef: { current: [] },
            setNodes: (value) => { nodesRef.current = typeof value === "function" ? value(nodesRef.current) : value; }, setRunningNodeId: () => {},
            startGenerationRequest: () => new AbortController(), finishGenerationRequest: () => {}, bindGenerationTask: () => {}, applyGenerationTaskResult: async () => {},
            regenerateImageBatch: async () => {}, regenerateTeamNode: async () => {},
        });
        return null;
    }
    try {
        renderToStaticMarkup(createElement(Harness));
        await retry(node);
        expect(detail).toHaveBeenCalledTimes(1);
        expect(submit).not.toHaveBeenCalled();
        expect(nodesRef.current[0]!.metadata?.status).toBe("error");
    } finally {
        config.mockRestore(); detail.mockRestore(); submit.mockRestore();
    }
});

test("confirmed canvas retry rechecks the task and sends the original identity and proof", async () => {
    const channel = { ...defaultConfig.channels[0]!, id: "beeftv", pinned: true, baseUrl: "https://api.example.com", apiKey: "test-key", hasApiKey: true, models: ["fixture-image-model"] };
    const config = spyOn(canvasProjectGeneration, "buildGenerationConfig").mockReturnValue({ ...defaultConfig, model: "fixture-image-model", imageModel: "fixture-image-model", baseUrl: "https://api.example.com", apiKey: "test-key", channels: [channel] });
    const app = spyOn(App, "useApp").mockReturnValue({ message: { error: mock(), warning: mock() }, modal: { confirm: (options: { onOk: () => void }) => { queueMicrotask(options.onOk); return { destroy() {} }; } }, notification: {} } as unknown as ReturnType<typeof App.useApp>);
    const original = { id: "original", projectId: "canvas", type: "canvas_image", status: "failed", outcome: { phase: "failed", regenerate: "confirm", reason: "charged_result_unrecoverable" }, retryInputHash: "a".repeat(64), inputJson: JSON.stringify({ mode: "image", metadata: { nodeId: "image", resolvedCharacterVersions: [] } }) } as GenerationTask;
    let changed = false;
    let reads = 0;
    const detail = spyOn(taskCenter, "queryGenerationTask").mockImplementation(async () => {
        reads++;
        return changed && reads === 3 ? { ...original, outcome: { phase: "retrievable", regenerate: "blocked", reason: "provider_result_pending" } } : original;
    });
    const submitted: Array<Record<string, unknown>> = [];
    const submit = spyOn(canvasProjectGeneration, "runCanvasGenerationTaskToConsumer").mockImplementation(async (input) => { submitted.push(input as unknown as Record<string, unknown>); return original; });
    const node: CanvasNodeData = { id: "image", type: CanvasNodeType.Image, title: "image", position: { x: 0, y: 0 }, width: 320, height: 240, metadata: { status: "error", taskId: "original", prompt: "画面", taskOutcome: original.outcome } };
    const nodesRef = { current: [node] };
    let retry!: ReturnType<typeof useCanvasGenerationRetry>;
    function Harness() {
        retry = useCanvasGenerationRetry({
            projectId: "canvas", addedSkills: [], assets: [], nodesRef, connectionsRef: { current: [] },
            setNodes: (value) => { nodesRef.current = typeof value === "function" ? value(nodesRef.current) : value; }, setRunningNodeId: () => {},
            startGenerationRequest: () => new AbortController(), finishGenerationRequest: () => {}, bindGenerationTask: () => {}, applyGenerationTaskResult: async () => {},
            regenerateImageBatch: async () => {}, regenerateTeamNode: async () => {},
        });
        return null;
    }
    try {
        renderToStaticMarkup(createElement(Harness));
        changed = true;
        await retry(node);
        expect(submitted).toHaveLength(0);
        expect(reads).toBe(3);
        nodesRef.current = [node];
        changed = false;
        reads = 0;
        await retry(node);
        expect(reads).toBe(3);
        expect(submitted).toHaveLength(1);
        expect(submitted[0].retryOf).toBe("original");
        expect(submitted[0].metadata).toMatchObject({ retryInputHash: "a".repeat(64), retryOutcome: original.outcome });
    } finally {
        config.mockRestore(); app.mockRestore(); detail.mockRestore(); submit.mockRestore();
    }
});
