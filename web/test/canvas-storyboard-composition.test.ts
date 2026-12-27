import { expect, test } from "bun:test";
import {
    compositionInputs, compositionVersion, includedVideoIds, pinVideoVersion,
    resolveComposition, selectionComposition, type VideoCompositionPlan,
} from "@/lib/canvas/canvas-storyboard-composition";
import { deriveStoryboardPipelineProgress, pipelineStatusLabel, storyboardMergeAction } from "@/lib/canvas/canvas-storyboard-progress";
import { createStoryboardRow, removeCanvasNodes } from "@/lib/canvas/canvas-project-domain";
import { prepareInPlaceMediaVersion } from "@/lib/canvas/canvas-media-versions";
import { deriveShortDramaProgress } from "@/lib/canvas/canvas-short-drama";
import { CanvasNodeType, type CanvasNodeData, type CanvasNodeMetadata, type StoryboardRow } from "@/types/canvas";

function clip(id: string, metadata: CanvasNodeMetadata = {}): CanvasNodeData {
    return {
        id, type: CanvasNodeType.Video, title: id, position: { x: 0, y: 0 }, width: 100, height: 60,
        metadata: { content: "blob:" + id, storageKey: "resource:" + id, status: "success", ...metadata },
    };
}

function script(rows: StoryboardRow[]): CanvasNodeData {
    return {
        ...clip("script"), type: CanvasNodeType.Script,
        metadata: { workflowKind: "storyboard", storyboard: { rows, referenceNodeIds: [], visibleColumns: [] } },
    };
}

function scene(total = 3) {
    const videos = Array.from({ length: total }, (_, i) => clip("v" + i, { taskId: "t" + i, shotIndex: total - i }));
    const rows = videos.map((v, i) => createStoryboardRow(i + 1, {
        id: "r" + i, videoNodeId: v.id, videoMotionPrompt: "人工调整镜头 " + i,
    }));
    return { videos, rows };
}

function progress(rows: StoryboardRow[], nodes: CanvasNodeData[]) {
    const board = script(rows);
    const connections = nodes.flatMap((node) => (node.metadata?.videoMergeSourceNodeIds || []).map((fromNodeId) => ({
        id: node.id + "-" + fromNodeId, fromNodeId, toNodeId: node.id,
    })));
    return deriveStoryboardPipelineProgress(board, [board, ...nodes], connections);
}

function receipt(plan: VideoCompositionPlan, id = "result") {
    const output = clip(id, { workflowKind: "final", videoEditOperation: "concat", videoMergeSourceNodeIds: includedVideoIds(plan) });
    output.metadata!.videoComposition = { schemaVersion: 1, ...plan, output: compositionVersion(output.metadata!) };
    return output;
}

test("a 98-shot preview never completes a 100-shot board and remains available after a full recut", () => {
    const { rows, videos } = scene(100);
    const partial = videos.map((v, i) => i < 98 ? v : clip(v.id, { content: "", storageKey: "", status: "error" }));
    const draft = progress(rows, partial);
    expect(draft.videos.success).toBe(98);
    expect(storyboardMergeAction(draft.final)).toEqual({ disabled: false, label: "合成部分预览（98/100 镜）" });
    const old = receipt(draft.composition, "preview");
    const previous = progress(rows, [...partial, old]);
    expect(pipelineStatusLabel(previous.final)).toBe("部分预览");
    expect(previous.final.success).toBe(0);
    const filled = progress(rows, [...videos, old]);
    expect(pipelineStatusLabel(filled.final)).toBe("待更新");
    expect(storyboardMergeAction(filled.final)).toEqual({ disabled: false, label: "重新合成正式成片（100 镜）" });
    expect(filled.successfulVideoNodeIds).toEqual(videos.map((n) => n.id));
    const final = receipt(filled.composition, "full");
    const saved = JSON.parse(JSON.stringify([final, old, ...videos], (_, item) =>
        item && typeof item === "object" && !Array.isArray(item) ? Object.fromEntries(Object.entries(item).reverse()) : item));
    const current = progress(rows, saved);
    expect(current.final.success).toBe(1);
    expect(pipelineStatusLabel(current.final)).toBe("正式成片");
    expect(current.final.currentNodeId).toBe("full");
    expect(current.finalNodeIds).toEqual(["full", "preview"]);
    expect(storyboardMergeAction(current.final).disabled).toBeTrue();
    expect(old.metadata!.videoMergeSourceNodeIds).toHaveLength(98);
});

test("legacy outputs lack version evidence and unrelated selections cannot count as a final", () => {
    const { rows, videos } = scene(100);
    const partial = videos.slice(0, 98);
    const old = clip("old", { workflowKind: "final", videoMergeSourceNodeIds: partial.map((v) => v.id) });
    expect(progress(rows, [...partial, old]).final.state).toBe("preview");
    expect(progress(rows, [...videos, old]).final.state).toBe("stale");
    old.metadata!.videoMergeSourceNodeIds = videos.map((v) => v.id);
    expect(progress(rows, [...videos, old]).final.state).toBe("stale");
    const selected = receipt(selectionComposition(videos.map((v) => v.id), videos));
    expect(progress(rows, [...videos, selected]).final.state).toBe("none");
    selected.metadata!.videoComposition!.storyboardNodeId = "elsewhere";
    expect(progress(rows, [...videos, selected]).final.state).toBe("none");
});

test("only confirmed edit order matters, and repeated uses of the same take survive", () => {
    const { rows, videos } = scene();
    const ordered = [rows[2], rows[0], rows[1], { ...rows[0], id: "again" }];
    const draft = progress(ordered, videos);
    const final = receipt(draft.composition);
    const moved = videos.map((v, i) => ({ ...v, position: { x: -200 * i, y: i * 500 }, title: "人工改名" })).reverse();
    const current = progress(ordered, [final, ...moved]);
    expect(current.final.state).toBe("complete");
    expect(current.successfulVideoNodeIds).toEqual(["v2", "v0", "v1", "v0"]);
    expect(includedVideoIds(selectionComposition(["v2", "v1", "v0"], videos))).toEqual(["v2", "v1", "v0"]);
    for (const changed of [ordered.slice(1), [...ordered].reverse(), [{ ...rows[2], id: "other-row" }, ...ordered.slice(1)]]) {
        expect(progress(changed, [final, ...videos]).final.state).toBe("stale");
        expect(() => resolveComposition(draft.composition, [script(changed), ...videos])).toThrow("重新合成");
    }
    expect(() => resolveComposition(draft.composition, videos)).toThrow("重新合成");
    expect(progress(ordered, [final, ...videos.slice(1)]).final.state).toBe("stale");
});

test("source revisions, crop, time edits, sound and output edits invalidate a saved final", () => {
    const { rows, videos } = scene();
    const edited = clip("v0", {
        taskId: "original", durationMs: 3200, videoTrimStartMs: 410, videoTrimEndMs: 3610,
        videoSegmentStartMs: 100, videoSegmentEndMs: 5000, videoCrop: { x: 1, y: 2, width: 3, height: 4 },
        hasAudio: true, videoAudioSourceNodeId: "audio",
    });
    const plan = progress(rows, [edited, ...videos.slice(1)]).composition;
    const final = receipt(plan);
    expect(plan.shots[0]).toMatchObject({ state: "included", rowId: "r0", nodeId: "v0", media: {
        source: "id:v0", taskId: "original", durationMs: 3200, trim: { startMs: 410, endMs: 3610 },
        segment: { startMs: 100, endMs: 5000 }, crop: { x: 1, y: 2, width: 3, height: 4 }, audio: { hasAudio: true, sourceNodeId: "audio" },
    } });
    expect(compositionInputs([edited])).toEqual([{ id: "v0", url: "blob:v0", storageKey: "resource:v0", durationMs: 3200, hasAudio: true }]);
    const status = (patch: CanvasNodeMetadata) => progress(rows, [final, clip("v0", { ...edited.metadata, ...patch }), ...videos.slice(1)]).final.state;
    expect(status({ content: "blob:refreshed", prompt: "人工修改提示词", assetId: "asset-bound-later" })).toBe("complete");
    for (const patch of [
        { storageKey: "resource:other" }, { taskId: "retry" }, { videoTrimEndMs: 2700 }, { videoSegmentStartMs: 200 },
        { videoCrop: { x: 0, y: 2, width: 3, height: 4 } }, { durationMs: 2500 }, { hasAudio: false },
        { videoAudioSourceNodeId: "audio-v2" }, { videoHasAudio: false }, { status: "loading" as const },
    ]) expect(status(patch)).toBe("stale");
    final.metadata!.storageKey = "resource:replacement";
    expect(status({})).toBe("stale");
    expect(JSON.stringify(compositionVersion({ content: "https://example.invalid/signed?token=never-save" }))).not.toContain("never-save");
});

test("exclusions, unavailable pinned versions, primary changes and in-place regeneration remain explicit", () => {
    const { rows, videos } = scene();
    const original = clip("v0", { versionOfNodeId: "v0", versionLabel: "A", versionPrimary: true });
    const sibling = clip("alt", { versionOfNodeId: "v0", versionLabel: "B" });
    const all = [original, sibling, ...videos.slice(1)];
    const initial = progress(rows, all);
    const old = receipt(initial.composition);
    const otherPrimary = all.map((v) => ({ ...v, metadata: { ...v.metadata, versionPrimary: v.id === sibling.id } }));
    expect(progress(rows, [...otherPrimary, old]).final.state).toBe("stale");
    expect(progress(rows, otherPrimary).successfulVideoNodeIds[0]).toBe("alt");
    const pinned = { ...rows[0], finalVideoVersion: pinVideoVersion(original) };
    const only = [pinned, ...rows.slice(1).map((r) => ({ ...r, excludeFromFinal: true }))];
    const one = progress(only, otherPrimary);
    expect(one.successfulVideoNodeIds).toEqual(["v0"]);
    expect(one.final.required).toBe(1);
    expect(storyboardMergeAction(one.final).disabled).toBeFalse();
    const single = receipt(one.composition);
    expect(progress(only, [...otherPrimary, single]).final.state).toBe("complete");
    const regenerated = prepareInPlaceMediaVersion(otherPrimary, "v0");
    const changed = regenerated.map((v) => v.id === "v0" ? clip("v0", { storageKey: "resource:another" }) : v);
    const selected = progress(only, changed);
    expect(selected.successfulVideoNodeIds).toEqual([regenerated.at(-1)!.id]);
    expect(selected.rows[0].composition.selected?.metadata?.storageKey).toBe("resource:v0");
    const missing = progress(only, [single, ...changed.slice(0, -1)]);
    expect(missing.final.state).toBe("stale");
    expect(missing.successfulVideoNodeIds).toEqual([]);
    expect(storyboardMergeAction(missing.final).disabled).toBeTrue();
    expect(progress(only.map((r) => ({ ...r, excludeFromFinal: true })), all).final.required).toBe(0);
});

test("deleting an unused version keeps the pinned take and the original final cut", () => {
    const a = clip("a", { versionPrimary: true });
    const b = clip("b", { versionOfNodeId: a.id, versionLabel: "B", taskId: "take-b" });
    const row = createStoryboardRow(1, { videoNodeId: a.id, finalVideoVersion: pinVideoVersion(b) });
    const before = progress([row], [a,b]);
    const final = receipt(before.composition);
    const removed = removeCanvasNodes([script([row]),a,b,final], new Set([a.id]));
    const board = removed.nodes.find(n => n.id === "script")!;
    const current = deriveStoryboardPipelineProgress(board, removed.nodes, []);
    expect(current.rows[0].row.videoNodeId).toBe(b.id);
    expect(current.rows[0].row.finalVideoVersion).toEqual(row.finalVideoVersion);
    expect(current.successfulVideoNodeIds).toEqual([b.id]);
    expect(current.final.state).toBe("complete");
    expect(resolveComposition(before.composition, removed.nodes)).toEqual([b]);
});

test("deletion never infers a new anchor from a different family, replacement source or a removed pin", () => {
    const a = clip("a", { versionOfNodeId: "root" });
    const b = clip("b", { versionOfNodeId: "root" });
    const row = createStoryboardRow(1, { videoNodeId: a.id, finalVideoVersion: pinVideoVersion(b) });
    const alias = clip("same-file", { versionOfNodeId: "root", storageKey: b.metadata!.storageKey });
    const final = receipt(progress([row], [a,b]).composition);
    for (const [nodes, ids] of [
        [[a,clip("b", { versionOfNodeId: "other" }),alias], ["a"]],
        [[a,clip("b", { versionOfNodeId: "root", storageKey: "resource:new" }),alias], ["a"]],
        [[a,b,alias], ["b"]],
        [[a,b,alias], ["a","b"]],
        [[b,alias], ["another-node"]],
    ] as const) {
        const removed = removeCanvasNodes([script([row]),...nodes,final], new Set(ids));
        const current = deriveStoryboardPipelineProgress(removed.nodes[0], removed.nodes, []);
        expect(current.successfulVideoNodeIds).toEqual([]);
        expect(current.rows[0].row.finalVideoVersion).toEqual(row.finalVideoVersion);
        expect(current.final.state).toBe("stale");
        expect(storyboardMergeAction(current.final).disabled).toBeTrue();
    }
});

test("short drama guide uses the selected storyboard and cannot skip a stale cut", () => {
    const { rows, videos } = scene();
    const preview = receipt(progress(rows, videos.slice(0, 2)).composition, "partial");
    const stale = deriveShortDramaProgress([script(rows), preview, ...videos], []);
    expect(stale.completed).toBeFalse();
    expect(stale.steps.find((s) => s.id === "final")).toMatchObject({ status: "pending", label: "待更新", nodeId: "script" });
    const final = receipt(progress(rows, videos).composition);
    const current = deriveShortDramaProgress([script(rows), preview, ...videos, final], []);
    expect(current.steps.find((s) => s.id === "final")).toMatchObject({ status: "completed", label: "正式成片", nodeId: "result" });
});
