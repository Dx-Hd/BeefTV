import { expect, test } from "bun:test";

import { replaceCanvasNodeReference } from "../src/lib/canvas/canvas-reference-replace";
import { numberedCanvasResourceReferences, splitMentionText } from "../src/components/canvas/canvas-mention-editable-dom";
import { CanvasNodeType, type CanvasConnection, type CanvasNodeData } from "../src/types/canvas";

const node = (id: string, type: CanvasNodeType, extra: Partial<CanvasNodeData> = {}): CanvasNodeData => ({
    id, type, title: id, position: { x: 0, y: 0 }, width: 8, height: 8,
    ...(type === CanvasNodeType.Image ? { metadata: { content: `https://example.test/${id}.png` } } : {}),
    ...extra,
});
const edge = (id: string, fromNodeId: string, toNodeId: string): CanvasConnection => ({ id, fromNodeId, toNodeId });
const prompt = (nodes: CanvasNodeData[], id: string) => nodes.find((item) => item.id === id)?.metadata?.composerContent;

test("rewires the edge, replaces every old mention with a stable identity, and keeps other references", () => {
    const nodes = [
        node("old", CanvasNodeType.Image, { title: "旧图", metadata: { content: "old.png" } }),
        node("other", CanvasNodeType.Image),
        node("next", CanvasNodeType.Image, { title: "新图", metadata: { content: "next.png" } }),
        node("shot", CanvasNodeType.Video, { metadata: { prompt: "用 @图片1 和 @[node:old]，保留 @图片2 与 @旧图。" } }),
    ];
    const connections = [edge("e1", "old", "shot"), edge("e2", "other", "shot")];
    const result = replaceCanvasNodeReference(nodes, connections, "shot", { id: "old", nodeId: "old", label: "图片1", title: "旧图" }, "next");
    expect(result.connections).toEqual([edge("e1", "next", "shot"), edge("e2", "other", "shot")]);
    expect(prompt(result.nodes, "shot")).toBe("用 @[node:next] 和 @[node:next]，保留 @图片2 与 @[node:next]。");
    expect(result.notice).toContain("替换");
    expect(connections[0]?.fromNodeId).toBe("old");
    expect(nodes[3].metadata?.prompt).toContain("@[node:old]");
});

test("replacing with an already connected node removes the old edge without duplicating the new one and renumbers other slots", () => {
    const nodes = [node("old", CanvasNodeType.Image), node("next", CanvasNodeType.Image), node("third", CanvasNodeType.Image),
        node("shot", CanvasNodeType.Video, { metadata: { composerContent: "@图片1 @[node:old] @图片2 @图片3" } })];
    const connections = [edge("a", "old", "shot"), edge("b", "next", "shot"), edge("c", "third", "shot")];
    const result = replaceCanvasNodeReference(nodes, connections, "shot", { id: "old", nodeId: "old", label: "图片1" }, "next");
    expect(result.connections).toEqual(connections.slice(1));
    expect(prompt(result.nodes, "shot")).toBe("@[node:next] @[node:next] @图片1 @图片2");
});

test("rewiring a shared config updates all affected prompts and frame metadata while preserving committed snapshots", () => {
    const nodes = [node("old", CanvasNodeType.Image), node("next", CanvasNodeType.Image),
        node("shot", CanvasNodeType.Video, { metadata: { content: "existing.mp4", prompt: "已生成快照", composerContent: "@[node:old] @图片1", videoStartFrameNodeId: "old", videoReferenceOrder: ["old"], referenceAssetNodeIds: ["old"] } }),
        node("other-shot", CanvasNodeType.Video, { metadata: { composerContent: "other @图片1" } }),
        node("config", CanvasNodeType.Config, { metadata: { composerContent: "config @图片1", videoEndFrameNodeId: "old" } }),
        node("unrelated", CanvasNodeType.Video, { metadata: { composerContent: "unrelated @图片1" } }),
    ];
    const connections = [edge("main", "shot", "config"), edge("other-main", "other-shot", "config"), edge("old", "old", "config"), edge("unrelated", "old", "unrelated")];
    const result = replaceCanvasNodeReference(nodes, connections, "shot", { id: "old", nodeId: "old", label: "图片1" }, "next");
    expect(result.connections).toEqual([connections[0], connections[1], edge("old", "next", "config"), connections[3]]);
    expect(prompt(result.nodes, "shot")).toBe("@[node:next] @[node:next]");
    expect(prompt(result.nodes, "other-shot")).toBe("other @[node:next]");
    expect(prompt(result.nodes, "config")).toBe("config @[node:next]");
    expect(prompt(result.nodes, "unrelated")).toBe("unrelated @图片1");
    const shot = result.nodes.find((item) => item.id === "shot")!;
    expect(shot.metadata?.prompt).toBe("已生成快照");
    expect(shot.metadata?.videoStartFrameNodeId).toBe("next");
    expect(shot.metadata?.videoReferenceOrder).toEqual(["next"]);
    expect(shot.metadata?.referenceAssetNodeIds).toEqual(["next"]);
    expect(result.nodes.find((item) => item.id === "config")?.metadata?.videoEndFrameNodeId).toBe("next");
});

test("adds a new edge for an unconnected old identity and routes it through an empty config", () => {
    const nodes = [node("next", CanvasNodeType.Image), node("shot", CanvasNodeType.Video, { metadata: { composerContent: "@[node:missing]", videoStartFrameNodeId: "missing" } }), node("config", CanvasNodeType.Config)];
    const connections = [edge("main", "shot", "config")];
    const result = replaceCanvasNodeReference(nodes, connections, "shot", { id: "missing", nodeId: "missing" }, "next", () => "added");
    expect(result.connections).toEqual([connections[0], edge("added", "next", "config")]);
    expect(prompt(result.nodes, "shot")).toBe("@[node:next]");
    expect(result.nodes.find((item) => item.id === "shot")?.metadata?.videoStartFrameNodeId).toBe("next");
});

test("replacing a frame with an already selected frame does not retain duplicate roles", () => {
    const nodes = [node("old", CanvasNodeType.Image), node("next", CanvasNodeType.Image),
        node("shot", CanvasNodeType.Video, { metadata: { composerContent: "@[node:old]", videoStartFrameNodeId: "old", videoEndFrameNodeId: "next", videoMiddleFrameNodeId: "next", videoMiddleFrameTime: 3 } })];
    const connections = [edge("a", "old", "shot"), edge("b", "next", "shot")];
    const result = replaceCanvasNodeReference(nodes, connections, "shot", { id: "old", nodeId: "old" }, "next");
    const metadata = result.nodes.find((item) => item.id === "shot")?.metadata;
    expect(metadata?.videoStartFrameNodeId).toBe("next");
    expect(metadata?.videoEndFrameNodeId).toBeUndefined();
    expect(metadata?.videoMiddleFrameNodeId).toBeUndefined();
    expect(metadata?.videoMiddleFrameTime).toBeUndefined();
});

test("an empty config does not hide existing direct inputs when adding a replacement", () => {
    const nodes = [node("other", CanvasNodeType.Image), node("next", CanvasNodeType.Image), node("shot", CanvasNodeType.Video, { metadata: { composerContent: "@[node:missing] @图片1" } }), node("config", CanvasNodeType.Config)];
    const connections = [edge("main", "shot", "config"), edge("old-input", "other", "shot")];
    const result = replaceCanvasNodeReference(nodes, connections, "shot", { id: "missing", nodeId: "missing" }, "next", () => "added");
    expect(result.connections.at(-1)).toEqual(edge("added", "next", "shot"));
    expect(prompt(result.nodes, "shot")).toBe("@[node:next] @图片1");
});

test("node to library removes the edge, replaces related prompts, and clears frame identities", () => {
    const nodes = [node("old", CanvasNodeType.Image), node("other", CanvasNodeType.Image),
        node("shot", CanvasNodeType.Video, { metadata: { composerContent: "@图片1 @[node:old] @图片2", videoStartFrameNodeId: "old", videoMiddleFrameNodeId: "old", videoMiddleFrameTime: 3, videoReferenceOrder: ["old", "other"] } }),
        node("config", CanvasNodeType.Config, { metadata: { composerContent: "@[node:old]" } })];
    const connections = [edge("main", "shot", "config"), edge("a", "old", "config"), edge("b", "other", "config")];
    const result = replaceCanvasNodeReference(nodes, connections, "shot", { id: "old", nodeId: "old", label: "图片1" }, "@[asset:library]");
    expect(result.connections).toEqual([connections[0], connections[2]]);
    expect(prompt(result.nodes, "shot")).toBe("@[asset:library] @[asset:library] @图片1");
    expect(prompt(result.nodes, "config")).toBe("@[asset:library]");
    expect(result.nodes.find((item) => item.id === "shot")?.metadata?.videoStartFrameNodeId).toBeUndefined();
    expect(result.nodes.find((item) => item.id === "shot")?.metadata?.videoMiddleFrameNodeId).toBeUndefined();
    expect(result.nodes.find((item) => item.id === "shot")?.metadata?.videoMiddleFrameTime).toBeUndefined();
    expect(result.nodes.find((item) => item.id === "shot")?.metadata?.videoReferenceOrder).toEqual(["other"]);
});

test("library references replace by asset identity, or connect a canvas node when selected", () => {
    const nodes = [node("next", CanvasNodeType.Image), node("shot", CanvasNodeType.Video, { metadata: { composerContent: "@[asset:old]和@[asset:old] @[asset:other]" } })];
    const old = { id: "asset:old", assetId: "old", nodeId: "", label: "图片1" };
    const library = replaceCanvasNodeReference(nodes, [], "shot", old, "@[asset:new]");
    expect(library.connections).toEqual([]);
    expect(prompt(library.nodes, "shot")).toBe("@[asset:new]和@[asset:new] @[asset:other]");
    const canvas = replaceCanvasNodeReference(nodes, [], "shot", old, "next", () => "added");
    expect(canvas.connections).toEqual([edge("added", "next", "shot")]);
    expect(prompt(canvas.nodes, "shot")).toBe("@[node:next]和@[node:next] @[asset:other]");
});

test("library replacement synchronizes a shared config and its targets without touching unrelated prompts", () => {
    const nodes = [node("next", CanvasNodeType.Image),
        node("shot", CanvasNodeType.Video, { metadata: { composerContent: "@[asset:old]" } }),
        node("peer", CanvasNodeType.Video, { metadata: { composerContent: "@[asset:old]" } }),
        node("config", CanvasNodeType.Config, { metadata: { composerContent: "@[asset:old]" } }),
        node("unrelated", CanvasNodeType.Video, { metadata: { composerContent: "@[asset:old]" } })];
    const connections = [edge("main", "shot", "config"), edge("peer", "peer", "config")];
    const old = { id: "asset:old", assetId: "old", nodeId: "", label: "图片1" };
    const result = replaceCanvasNodeReference(nodes, connections, "shot", old, "next", () => "added");
    expect(result.connections.at(-1)).toEqual(edge("added", "next", "config"));
    expect(prompt(result.nodes, "shot")).toBe("@[node:next]");
    expect(prompt(result.nodes, "peer")).toBe("@[node:next]");
    expect(prompt(result.nodes, "config")).toBe("@[node:next]");
    expect(prompt(result.nodes, "unrelated")).toBe("@[asset:old]");
});

test("numbered rendering keeps library identities distinct from connected nodes", () => {
    const references = numberedCanvasResourceReferences([
        { id: "image", nodeId: "image", kind: "image", label: "图片1", title: "封面", active: true },
        { id: "audio", nodeId: "audio", kind: "audio", label: "音频1", title: "声音", active: true },
        { id: "asset:a", nodeId: "", assetId: "a", kind: "image", label: "素材文件名", title: "素材文件名", active: true },
        { id: "asset:b", nodeId: "", assetId: "b", kind: "audio", label: "配乐", title: "配乐", active: true },
    ]);
    expect(references.map((reference) => reference.label)).toEqual(["图片1", "音频1", "图片2", "音频2"]);
    expect(references.map((reference) => reference.title)).toEqual(["封面", "声音", "素材文件名", "配乐"]);
});

test("inline parsing recognizes identifiers next to prose and skips partial numbered references", () => {
    const references = [{ id: "old", nodeId: "old", kind: "image" as const, label: "图片1", title: "旧图", active: true }];
    const parts = splitMentionText("@图片1abc @图片10 @[node:old]和@图片1的人物", references);
    expect(parts.filter((part) => part.type === "mention").map((part) => part.token)).toEqual(["@[node:old]", "@图片1"]);
    expect(parts.filter((part) => part.type === "text").map((part) => part.text).join("")).toBe("@图片1abc @图片10 和的人物");
});

test("same identities, missing nodes, locked targets and cycles leave the graph untouched", () => {
    const nodes = [node("old", CanvasNodeType.Image), node("next", CanvasNodeType.Image), node("shot", CanvasNodeType.Video)];
    const connections = [edge("a", "old", "shot")];
    const old = { id: "old", nodeId: "old" };
    for (const source of ["old", "shot", "missing"]) {
        const result = replaceCanvasNodeReference(nodes, connections, "shot", old, source);
        expect(result.nodes).toBe(nodes);
        expect(result.connections).toBe(connections);
        expect(result.notice).toBeNull();
    }
    const sameAsset = replaceCanvasNodeReference(nodes, connections, "shot", { id: "asset:x", assetId: "x" }, "@[asset:x]");
    expect(sameAsset.nodes).toBe(nodes);
    const locked = nodes.map((item) => item.id === "shot" ? { ...item, metadata: { locked: true } } : item);
    expect(replaceCanvasNodeReference(locked, connections, "shot", old, "next").nodes).toBe(locked);
    const cyclic = [...connections, edge("reverse", "shot", "next")];
    expect(replaceCanvasNodeReference(nodes, cyclic, "shot", old, "next").connections).toBe(cyclic);
});
