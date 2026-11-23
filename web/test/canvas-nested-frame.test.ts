import { describe, expect, test } from "bun:test";

import { applyFrameDrop, buildCanvasFrameDropIndex, createCollapsedFrameLookup, extractNodeFromCanvasFolder, findFrameDropTarget, findFrameDropTargetFromIndex, getFrameChildIds, resolveFrameConnection, unpackCanvasFolder } from "@/lib/canvas/canvas-frame";
import { createCanvasSelectionSpatialIndexCache } from "@/lib/canvas/canvas-selection";
import { applyCanvasOperations, type CanvasSnapshot } from "@/lib/canvas/canvas-operation-contract";
import { removeCanvasNodes } from "@/lib/canvas/canvas-project-domain";
import { CanvasNodeType, type CanvasNodeData } from "@/types/canvas";

const frame = (id: string, parentId?: string, collapsed = false): CanvasNodeData => ({
    id, type: CanvasNodeType.Frame, title: id, parentId, position: { x: id === "outer" ? 0 : 80, y: id === "outer" ? 0 : 100 }, width: id === "outer" ? 800 : 250, height: id === "outer" ? 600 : 200,
    metadata: { frame: { collapsed, expandedWidth: 800, expandedHeight: 600 } },
});
const text = (id: string, parentId?: string): CanvasNodeData => ({ id, type: CanvasNodeType.Text, title: id, parentId, position: { x: 100, y: 150 }, width: 100, height: 80 });

describe("多层画布分组", () => {
    test("祖先折叠时隐藏所有后代，连接指向最外层可见分组", () => {
        const outer = frame("outer", undefined, true);
        const inner = frame("inner", "outer", true);
        const leaf = text("leaf", "inner");
        const outside = { ...text("outside"), position: { x: 1000, y: 0 } };
        const nodes = [leaf, inner, outside, outer];
        const collapsed = createCollapsedFrameLookup(new Map(nodes.map((node) => [node.id, node])));
        expect(collapsed(leaf)?.id).toBe("outer");
        expect(collapsed(inner)?.id).toBe("outer");
        expect(collapsed(outer)).toBeNull();
        expect(resolveFrameConnection({ id: "connection", fromNodeId: "leaf", toNodeId: "outside" }, nodes)?.from.id).toBe("outer");
        expect(resolveFrameConnection({ id: "inside", fromNodeId: "leaf", toNodeId: "inner" }, nodes)).toBeNull();
        const expanded = [leaf, inner, outside, { ...outer, metadata: { frame: { collapsed: false, expandedWidth: 800, expandedHeight: 600 } } }];
        expect(createCollapsedFrameLookup(new Map(expanded.map((node) => [node.id, node])))(leaf)?.id).toBe("inner");
    });

    test("拖动和复制收集所有后代，禁止将分组放入自身后代", () => {
        const nodes = [text("leaf", "inner"), frame("inner", "outer"), frame("outer")];
        expect(getFrameChildIds("outer", nodes)).toEqual(new Set(["inner", "leaf"]));
        const selected = new Set(["outer"]);
        const index = buildCanvasFrameDropIndex(nodes);
        expect(findFrameDropTarget(nodes, selected)).toBeNull();
        expect(findFrameDropTargetFromIndex(index, nodes, selected, { x: 0, y: 0 })).toBeNull();
        expect(applyFrameDrop(nodes, selected, "inner")).toBe(nodes);
        const malformed = [frame("outer", "inner"), frame("inner", "outer"), text("leaf", "inner")];
        expect(getFrameChildIds("outer", malformed)).toEqual(new Set(["inner", "leaf"]));
        expect(createCollapsedFrameLookup(new Map(malformed.map((node) => [node.id, node])))(malformed[2])).toBeNull();
    });

    test("已有嵌套分组可以留在或拖入其他背板", () => {
        const outer = frame("outer");
        const inner = frame("inner", "outer");
        const leaf = text("leaf", "inner");
        const nodes = [outer, inner, leaf];
        const index = buildCanvasFrameDropIndex(nodes);
        expect(findFrameDropTargetFromIndex(index, [inner, leaf], new Set(["inner"]), { x: 10, y: 10 })).toBe("outer");
        const dropped = applyFrameDrop(nodes, new Set(["inner"]), "outer");
        expect(dropped.find((node) => node.id === "inner")?.parentId).toBe("outer");
        expect(dropped.find((node) => node.id === "leaf")?.parentId).toBe("inner");
    });

    test("分组节点顺序改变后，落点仍优先命中可见的最内层背板", () => {
        const outer = frame("outer");
        const inner = frame("inner", "outer");
        const dragged = text("dragged");
        const nodes = [dragged, inner, outer];
        const selected = new Set([dragged.id]);
        expect(findFrameDropTarget(nodes, selected)).toBe("inner");
        expect(findFrameDropTargetFromIndex(buildCanvasFrameDropIndex(nodes), [dragged], selected, { x: 0, y: 0 })).toBe("inner");

        const collapsed = [dragged, inner, { ...outer, metadata: { frame: { collapsed: true, expandedWidth: outer.width, expandedHeight: outer.height } } }];
        expect(findFrameDropTarget(collapsed, selected)).toBeNull();
        expect(findFrameDropTargetFromIndex(buildCanvasFrameDropIndex(collapsed), [dragged], selected, { x: 0, y: 0 })).toBeNull();
    });

    test("框选不能选中被折叠祖先隐藏的多层后代", () => {
        const outer = frame("outer", undefined, true);
        const inner = frame("inner", "outer");
        const leaf = text("leaf", "inner");
        const cache = createCanvasSelectionSpatialIndexCache();
        const bounds = { left: -1, top: -1, right: 1000, bottom: 1000 };
        expect(cache.get([leaf, inner, outer]).query(bounds).map((node) => node.id)).toEqual(["outer"]);
        const expanded = { ...outer, metadata: { frame: { collapsed: false, expandedWidth: 800, expandedHeight: 600 } } };
        expect(cache.get([leaf, inner, expanded]).query(bounds).map((node) => node.id)).toEqual(["leaf", "inner", "outer"]);
    });

    test("从嵌套文件夹取出或解散节点时保留外层分组", () => {
        const outer = frame("outer");
        const folder = { ...frame("folder", "outer", true), metadata: { frame: { collapsed: true, expandedWidth: 400, expandedHeight: 300 }, folder: { style: "glass" as const, createdAt: "2026-01-01" } } };
        const first = text("first", "folder");
        const second = text("second", "folder");
        const nodes = [outer, folder, first, second];
        const extracted = extractNodeFromCanvasFolder(nodes, first.id);
        expect(extracted?.nodes.find((node) => node.id === first.id)?.parentId).toBe("outer");
        expect(extracted?.nodes.find((node) => node.id === second.id)?.parentId).toBe("folder");
        const unpacked = unpackCanvasFolder(nodes, folder.id);
        expect(unpacked?.nodes.find((node) => node.id === first.id)?.parentId).toBe("outer");
        expect(unpacked?.nodes.find((node) => node.id === second.id)?.parentId).toBe("outer");
    });

    test("删除中间分组时内容归入最近的现存祖先", () => {
        const nodes = [frame("outer"), frame("inner", "outer"), text("leaf", "inner")];
        expect(removeCanvasNodes(nodes, new Set(["inner"])).nodes.find((node) => node.id === "leaf")?.parentId).toBe("outer");
        expect(removeCanvasNodes(nodes, new Set(["outer", "inner"])).nodes.find((node) => node.id === "leaf")?.parentId).toBeUndefined();
    });

    test("通过画布操作移动分组时移动所有后代", () => {
        const nodes = [frame("outer"), frame("inner", "outer"), text("leaf", "inner")];
        const snapshot: CanvasSnapshot = { projectId: "fixture", title: "fixture", nodes, connections: [], selectedNodeIds: [], viewport: { x: 0, y: 0, k: 1 } };
        const moved = applyCanvasOperations(snapshot, [{ type: "update_node", id: "outer", patch: { position: { x: 40, y: 30 } } }]);
        for (const before of nodes) {
            const after = moved.nodes.find((node) => node.id === before.id)!;
            expect(after.position).toEqual({ x: before.position.x + 40, y: before.position.y + 30 });
            expect(after.parentId).toBe(before.parentId);
        }
    });
});
