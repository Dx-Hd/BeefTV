import { describe, expect, test } from "bun:test";

import { createCanvasNode } from "../src/lib/canvas/canvas-project-domain";
import { applyCanvasHistoryPatch, createCanvasHistoryPatch, type CanvasHistorySnapshot } from "../src/pages/canvas/use-canvas-history";
import { CanvasNodeType, type CanvasConnection, type CanvasNodeData } from "../src/types/canvas";

function node(id: string, type = CanvasNodeType.Text): CanvasNodeData {
    return { ...createCanvasNode(type, { x: 0, y: 0 }), id };
}

function snapshot(nodes: CanvasNodeData[], connections: CanvasConnection[] = []): CanvasHistorySnapshot {
    return { nodes, connections, chatSessions: [], activeChatId: null, canvasAppearance: { mode: "dark" }, backgroundMode: "dots", showImageInfo: true };
}

describe("canvas history with external changes", () => {
    test("undo and redo retain independently added nodes and edges", () => {
        const base = node("base");
        const local = node("local");
        const remote = node("remote");
        const edge = { id: "remote-edge", fromNodeId: "base", toNodeId: "remote" } as CanvasConnection;
        const before = snapshot([base]);
        const after = snapshot([base, local]);
        const patch = createCanvasHistoryPatch(before, after)!;
        const merged = snapshot([base, remote, local], [edge]);
        const undone = applyCanvasHistoryPatch(merged, patch, "before")!;
        expect(undone.nodes.map((item) => item.id)).toEqual(["base", "remote"]);
        expect(undone.connections).toEqual([edge]);
        const redone = applyCanvasHistoryPatch(undone, patch, "after")!;
        expect(redone.nodes.map((item) => item.id)).toEqual(["base", "remote", "local"]);
        expect(redone.connections).toEqual([edge]);
    });

    test("does not overwrite another editor's update to the same node", () => {
        const original = node("node");
        const local = { ...original, title: "local" };
        const remote = { ...local, position: { x: 10, y: 20 } };
        const patch = createCanvasHistoryPatch(snapshot([original]), snapshot([local]))!;
        expect(applyCanvasHistoryPatch(snapshot([remote]), patch, "before")).toBeNull();
    });

    test("does not remove a node referenced by a new edge or a nested frame child", () => {
        const base = node("base");
        const frame = node("frame", CanvasNodeType.Frame);
        const patch = createCanvasHistoryPatch(snapshot([base]), snapshot([base, frame]))!;
        const edge = { id: "new-edge", fromNodeId: "base", toNodeId: "frame" } as CanvasConnection;
        expect(applyCanvasHistoryPatch(snapshot([base, frame], [edge]), patch, "before")).toBeNull();
        const child = { ...node("child", CanvasNodeType.Frame), parentId: "frame" };
        const grandchild = { ...node("grandchild"), parentId: "child" };
        expect(applyCanvasHistoryPatch(snapshot([base, frame, child, grandchild]), patch, "before")).toBeNull();
    });

    test("does not overwrite a concurrent reorder of tracked nodes", () => {
        const a = node("a");
        const b = node("b");
        const c = node("c");
        const patch = createCanvasHistoryPatch(snapshot([a, b, c]), snapshot([b, a, c]))!;
        expect(applyCanvasHistoryPatch(snapshot([c, b, a]), patch, "before")).toBeNull();
    });
});
