import { expect, mock, spyOn, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { App } from "antd";
import { useCanvasGenerationBatches } from "@/pages/canvas/use-canvas-generation-batches";
import { CanvasNodeType, type CanvasGenerationBatch, type CanvasNodeData } from "@/types/canvas";

test("batch retry retains original task identities and leaves confirmation-required items untouched", async () => {
    const app = spyOn(App, "useApp").mockReturnValue({ message: { warning: mock(), success: mock(), error: mock(), info: mock() }, modal: {}, notification: {} } as unknown as ReturnType<typeof App.useApp>);
    const batch: CanvasGenerationBatch = {
        id: "batch", projectId: "canvas", sourceNodeId: "source", mode: "storyboard_video", status: "failed",
        items: [
            { id: "allowed", rowId: "row-1", nodeId: "video-1", taskId: "original-1", status: "failed", retryCount: 0 },
            { id: "confirm", rowId: "row-2", nodeId: "video-2", taskId: "original-2", status: "failed", retryCount: 0 },
        ], createdAt: "2026-01-01T00:00:00Z", updatedAt: "2026-01-01T00:00:00Z",
    };
    const node = (id: string, metadata: CanvasNodeData["metadata"]): CanvasNodeData => ({ id, type: CanvasNodeType.Video, title: id, position: { x: 0, y: 0 }, width: 320, height: 180, metadata });
    const nodesRef = { current: [
        node("source", { generationBatches: [batch] }),
        node("video-1", { status: "error", taskOutcome: { phase: "failed", regenerate: "allowed", reason: "task_failed" } }),
        node("video-2", { status: "error", taskId: "original-2", taskOutcome: { phase: "failed", regenerate: "confirm", reason: "charged_result_unrecoverable" } }),
    ] };
    let changed!: () => void;
    const updated = new Promise<void>((resolve) => { changed = resolve; });
    let retry!: ReturnType<typeof useCanvasGenerationBatches>["retryFailedBatchItems"];
    function Harness() {
        retry = useCanvasGenerationBatches({
            projectId: "canvas", projectLoaded: false, nodes: nodesRef.current, nodesRef,
            setNodes: (value) => { nodesRef.current = typeof value === "function" ? value(nodesRef.current) : value; changed(); },
            handleGenerateNode: async () => { throw new Error("no task should start before the scheduler runs"); },
        }).retryFailedBatchItems;
        return null;
    }
    try {
        renderToStaticMarkup(createElement(Harness));
        retry("source", "batch");
        await Promise.race([updated, new Promise<never>((_, reject) => setTimeout(() => reject(new Error("batch retry did not update")), 2000))]);
        const current = nodesRef.current.find((item) => item.id === "source")!.metadata!.generationBatches![0]!;
        expect(current.items.map((item) => item.status)).toEqual(["waiting", "failed"]);
        expect(nodesRef.current.find((item) => item.id === "video-1")!.metadata).toMatchObject({ retryOf: "original-1", attemptGroupId: "original-1", status: "idle" });
        expect(nodesRef.current.find((item) => item.id === "video-2")!.metadata).toMatchObject({ taskId: "original-2", status: "error" });
    } finally {
        app.mockRestore();
    }
});
