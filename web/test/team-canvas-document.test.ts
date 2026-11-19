import { expect, test } from "bun:test";
import { CanvasNodeType, type CanvasNodeData } from "../src/types/canvas";
import { createStoryboardRow } from "../src/lib/canvas/canvas-project-domain";
import { connectTeamCanvas, deleteTeamCanvasNodes, duplicateTeamCanvasNodes, expandTeamCanvasWorkflow, moveTeamCanvasNodes, reconcileTeamStoryboardDraft, sameTeamCanvasDocument, type TeamCanvasDraft } from "../src/pages/team/member-canvas-document";

const node = (id: string, type = CanvasNodeType.Image): CanvasNodeData => ({ id, type, title: id, width: 240, height: 160, position: { x: 20, y: 40 }, metadata: {} });
const draft = (): TeamCanvasDraft => ({ revision: 3, title: "团队", nodes: [node("a"), node("b", CanvasNodeType.Video), node("text", CanvasNodeType.Text)], connections: [{ id: "ab", fromNodeId: "a", toNodeId: "b" }, { id: "tb", fromNodeId: "text", toNodeId: "b" }] });

test("team connections reject cycles and missing nodes without changing the document", () => {
    const original = draft();
    expect(connectTeamCanvas(original, "a", "b")).toBe(original);
    expect(() => connectTeamCanvas(original, "b", "a")).toThrow("循环");
    expect(() => connectTeamCanvas(original, "a", "a")).toThrow("不同");
    expect(() => connectTeamCanvas(original, "a", "missing")).toThrow("现有");
    const next = connectTeamCanvas(original, "a", "text");
    expect(next.connections).toHaveLength(3);
    expect(original.connections).toHaveLength(2);
});

test("moving and deleting a selection preserve unrelated nodes and remove incident connections", () => {
    const original = draft();
    const moved = moveTeamCanvasNodes(original, { a: { x: 40, y: 60 }, b: { x: 40, y: 60 } });
    expect(moved.nodes[0].position).toEqual({ x: 40, y: 60 });
    expect(moved.nodes[1].position).toEqual({ x: 40, y: 60 });
    expect(moved.nodes[2]).toBe(original.nodes[2]);
    expect(moveTeamCanvasNodes(moved, { a: { x: 40, y: 60 } })).toBe(moved);
    const removed = deleteTeamCanvasNodes(moved, new Set(["a", "b"]));
    expect(removed.nodes.map(item => item.id)).toEqual(["text"]);
    expect(removed.connections).toEqual([]);
    expect(original.nodes).toHaveLength(3);
});

test("duplicated nodes receive new identities without task bindings and retain reference order", () => {
    const original = draft();
    original.nodes[0].metadata = { storageKey: "resource:image", taskId: "old-task", status: "success", generationEffectKeys: ["old-receipt"] };
    original.nodes[1].metadata = { model: "fixture::video", taskId: "old-video", status: "loading" };
    const next = duplicateTeamCanvasNodes(original, new Set(["a", "b"]));
    const [a, b] = next.nodes.slice(3);
    expect(a.id).not.toBe("a"); expect(b.id).not.toBe("b");
    expect(a.metadata?.storageKey).toBe("resource:image");
    expect(a.metadata?.taskId).toBeUndefined(); expect(b.metadata?.taskId).toBeUndefined();
    expect(a.metadata?.generationEffectKeys).toBeUndefined();
    expect(next.connections?.slice(2).map(edge => [edge.fromNodeId, edge.toNodeId])).toEqual([[a.id, b.id], ["text", b.id]]);
    expect(original.nodes[0].metadata.taskId).toBe("old-task");
});

test("copying a masked image remaps a copied mask and preserves an external mask", () => {
    const original: TeamCanvasDraft = { revision: 1, title: "蒙版", nodes: [node("mask"), { ...node("output"), metadata: { imageMaskNodeId: "mask", transparentBackground: "true" } }], connections: [] };
    const together = duplicateTeamCanvasNodes(original, new Set(["mask", "output"]));
    expect(together.nodes[3].metadata?.imageMaskNodeId).toBe(together.nodes[2].id);
    expect(together.nodes[3].metadata?.transparentBackground).toBe("true");
    const alone = duplicateTeamCanvasNodes(original, new Set(["output"]));
    expect(alone.nodes[2].metadata?.imageMaskNodeId).toBe("mask");
    expect(original.nodes[1].metadata?.imageMaskNodeId).toBe("mask");
});

test("document equality ignores server revision and JSON property ordering", () => {
    const a = draft();
    const b = { nodes: a.nodes.map(item => ({ metadata: item.metadata, position: item.position, height: item.height, width: item.width, title: item.title, type: item.type, id: item.id })), title: a.title, connections: a.connections, revision: 99 };
    expect(sameTeamCanvasDocument(a, b)).toBe(true);
    b.nodes[0] = { ...b.nodes[0], title: "编辑" };
    expect(sameTeamCanvasDocument(a, b)).toBe(false);
});

test("storyboard edits clear changed templates and remove only deleted row connections", () => {
    const one = { ...createStoryboardRow(1), id: "one", imageGenerationPrompt: "old", imagePromptTemplateVariables: { character: "old" }, videoPromptTemplateVariables: { motion: "keep" } };
    const two = { ...createStoryboardRow(2), id: "two" };
    const script = node("script", CanvasNodeType.Script);
    script.metadata = { storyboard: { rows: [one, two], visibleColumns: [], referenceNodeIds: [] } };
    const before: TeamCanvasDraft = { revision: 1, title: "分镜", nodes: [script, node("other")], connections: [
        { id: "out", fromNodeId: "script", toNodeId: "other", fromHandleId: "row:one" },
        { id: "in", fromNodeId: "other", toNodeId: "script", toHandleId: "row:one" },
        { id: "tag", fromNodeId: "script", toNodeId: "other", storyboardRowId: "one" },
        { id: "keep", fromNodeId: "script", toNodeId: "other", fromHandleId: "row:two" },
        { id: "unrelated", fromNodeId: "other", toNodeId: "other", storyboardRowId: "one" },
    ] };
    const editedScript = { ...script, metadata: { ...script.metadata, storyboard: { ...script.metadata.storyboard!, rows: [{ ...one, imageGenerationPrompt: "new" }] } } };
    const edited = reconcileTeamStoryboardDraft(before, { ...before, nodes: [editedScript, before.nodes[1]] });
    const row = edited.nodes[0].metadata!.storyboard!.rows[0];
    expect(row.imagePromptTemplateVariables).toBeUndefined();
    expect(row.videoPromptTemplateVariables).toEqual({ motion: "keep" });
    expect(edited.connections!.map(edge => edge.id)).toEqual(["out", "in", "tag", "unrelated"]);
    expect(one.imagePromptTemplateVariables).toEqual({ character: "old" });
    const restored = reconcileTeamStoryboardDraft(before, { ...before, nodes: [{ ...script, metadata: { ...script.metadata, storyboard: { ...script.metadata.storyboard!, rows: [two] } } }, before.nodes[1]] });
    expect(restored.nodes[0].metadata!.storyboard!.rows[0].shotNumber).toBe(1);
    expect(restored.connections!.map(edge => edge.id)).toEqual(["keep", "unrelated"]);
});

test("workflow expansion materializes input and priced generation nodes without copying private config", () => {
    const source = node("workflow", CanvasNodeType.Workflow);
    source.metadata = { reusableWorkflow: { templateId: "", definition: { version: 1, nodes: [{ id: "input", role: "input", mediaType: "image", title: "参考", resourceId: "owned-image" }, { id: "output", role: "generation", mediaType: "video", title: "视频", config: { modelOption: "fixture::video", prompt: "镜头", seconds: 5, apiKey: "fixture-not-a-real-secret" } }], edges: [{ fromNodeId: "input", toNodeId: "output" }], outputNodeIds: ["output"] } } };
    const original = { revision: 1, title: "流程", nodes: [source], connections: [] };
    let parameters: Record<string, string> = {};
    const next = expandTeamCanvasWorkflow(original, "workflow", (kind, prompt, position, options) => { parameters = options; return { ...node("generated", kind), position, metadata: { prompt, model: options.model } }; });
    expect(next.nodes).toHaveLength(3);
    expect(next.nodes[1].metadata?.storageKey).toBe("resource:owned-image");
    expect(next.nodes[2].metadata?.prompt).toBe("镜头");
    expect(parameters).toEqual({ model: "fixture::video", seconds: "5" });
    expect(next.connections?.[0]).toMatchObject({ fromNodeId: next.nodes[1].id, toNodeId: "generated" });
    expect(original.nodes).toHaveLength(1);
    source.metadata.reusableWorkflow!.definition.edges.push({ fromNodeId: "output", toNodeId: "input" });
    expect(() => expandTeamCanvasWorkflow(original, "workflow", () => node("unused"))).toThrow("循环");
});
