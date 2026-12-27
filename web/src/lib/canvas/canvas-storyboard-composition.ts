import { generationPromptFingerprint } from "@/lib/generation-error";
import { ownedResourceIdFromMediaRefForBase } from "@/lib/resource-reference";
import {
    CanvasNodeType,
    type CanvasCompositionShot,
    type CanvasCompositionVersion,
    type CanvasNodeData,
    type CanvasNodeMetadata,
    type CanvasVideoComposition,
    type StoryboardRow,
} from "@/types/canvas";

export type VideoCompositionPlan = Pick<CanvasVideoComposition, "storyboardNodeId" | "shots">;
export type StoryboardVideoChoice = {
    versions: CanvasNodeData[];
    selected?: CanvasNodeData;
};

function sourceKey(metadata: CanvasNodeMetadata) {
    const id = ownedResourceIdFromMediaRefForBase(metadata.storageKey, metadata.content, "/api");
    // A resolved blob URL can change at each reopen. Never persist playback
    // URLs, query signatures or embedded media data in a composition receipt.
    if (id && /^[a-z0-9_-]{1,128}$/i.test(id)) return "id:" + id;
    return generationPromptFingerprint(metadata.storageKey || metadata.content || "");
}

export function compositionVersion(metadata: CanvasNodeMetadata): CanvasCompositionVersion {
    const range = (startMs?: number, endMs?: number) => startMs == null && endMs == null ? null : { startMs: startMs ?? null, endMs: endMs ?? null };
    return {
        source: sourceKey(metadata),
        taskId: metadata.taskId || null,
        durationMs: metadata.durationMs ?? null,
        trim: range(metadata.videoTrimStartMs, metadata.videoTrimEndMs),
        segment: range(metadata.videoSegmentStartMs, metadata.videoSegmentEndMs),
        crop: metadata.videoCrop ? { ...metadata.videoCrop } : null,
        audio: { hasAudio: metadata.videoHasAudio ?? metadata.hasAudio ?? null, sourceNodeId: metadata.videoAudioSourceNodeId || null },
    };
}

function sameVersion(a: CanvasCompositionVersion | undefined, b: CanvasCompositionVersion) {
    // The server may serialize object keys in another order.
    return a?.source === b.source && a.taskId === b.taskId && a.durationMs === b.durationMs
        && a.trim?.startMs === b.trim?.startMs && a.trim?.endMs === b.trim?.endMs
        && a.segment?.startMs === b.segment?.startMs && a.segment?.endMs === b.segment?.endMs
        && a.crop?.x === b.crop?.x && a.crop?.y === b.crop?.y && a.crop?.width === b.crop?.width && a.crop?.height === b.crop?.height
        && a.audio?.hasAudio === b.audio.hasAudio && a.audio?.sourceNodeId === b.audio.sourceNodeId;
}

export function sameComposition(a: VideoCompositionPlan, b: VideoCompositionPlan) {
    return a.storyboardNodeId === b.storyboardNodeId && Array.isArray(a.shots) && a.shots.length === b.shots.length
        && b.shots.every((shot, index) => {
            const previous = a.shots[index];
            if (previous?.rowId !== shot.rowId || previous?.state !== shot.state) return false;
            return shot.state !== "included" || (previous.state === "included" && previous.nodeId === shot.nodeId && sameVersion(previous.media, shot.media));
        });
}

export function compositionMatches(receipt: CanvasVideoComposition, plan: VideoCompositionPlan, output: CanvasNodeMetadata) {
    return receipt.schemaVersion === 1 && sameComposition(receipt, plan) && sameVersion(receipt.output, compositionVersion(output));
}

function usable(node?: CanvasNodeData) {
    return node?.type === CanvasNodeType.Video && node.metadata?.status === "success" && Boolean(node.metadata.content || node.metadata.storageKey);
}

function familyId(node: CanvasNodeData) {
    return node.metadata?.versionOfNodeId || node.id;
}

function pinnedFamilyMember(row: StoryboardRow, byId: ReadonlyMap<string, CanvasNodeData>) {
    const anchor = row.videoNodeId && byId.get(row.videoNodeId);
    const pinned = row.finalVideoVersion && byId.get(row.finalVideoVersion.nodeId);
    return anchor && pinned && anchor.type === CanvasNodeType.Video && pinned.type === CanvasNodeType.Video
        && familyId(anchor) === familyId(pinned) ? pinned : undefined;
}

// 只有删除发生前同时看得见原锚点和手选版本，才能证明它们属于同一组。
export function remainingStoryboardVideo(row: StoryboardRow, byId: ReadonlyMap<string, CanvasNodeData>, removed: ReadonlySet<string>) {
    if (!row.videoNodeId || !removed.has(row.videoNodeId)) return row.videoNodeId;
    const pinned = pinnedFamilyMember(row, byId);
    if (!pinned || removed.has(pinned.id) || !usable(pinned)) return undefined;
    return sourceKey(pinned.metadata!) === row.finalVideoVersion?.source ? pinned.id : undefined;
}

export function pinVideoVersion(node: CanvasNodeData): StoryboardRow["finalVideoVersion"] {
    return usable(node) ? { nodeId: node.id, source: sourceKey(node.metadata!) } : undefined;
}

function choice(row: StoryboardRow, byId: Map<string, CanvasNodeData>, families: Map<string, CanvasNodeData[]>): StoryboardVideoChoice {
    const target = row.videoNodeId ? byId.get(row.videoNodeId) : undefined;
    if (!target || target.type !== CanvasNodeType.Video) return { versions: [] };
    const family = families.get(familyId(target)) || [];
    const versions = family.filter(usable);
    const pin = row.finalVideoVersion;
    if (pin) {
        if (!pinnedFamilyMember(row, byId)) return { versions };
        // In-place regeneration moves the previous take into a sibling node.
        // Never silently substitute the newly generated take for a pinned one.
        const matches = versions.filter((node) => sourceKey(node.metadata!) === pin.source);
        return { versions, selected: matches.find((node) => node.id === pin.nodeId) || (matches.length === 1 ? matches[0] : undefined) };
    }
    const preferred = family.find((node) => node.metadata?.versionPrimary) || target;
    return { versions, selected: usable(preferred) ? preferred : undefined };
}

export function storyboardComposition(script: CanvasNodeData, byId: Map<string, CanvasNodeData>) {
    const families = new Map<string, CanvasNodeData[]>();
    for (const node of byId.values()) {
        if (node.type !== CanvasNodeType.Video) continue;
        const root = familyId(node);
        const group = families.get(root) || [];
        group.push(node);
        families.set(root, group);
    }
    const rows = script.metadata?.storyboard?.rows || [];
    const choices = rows.map((row) => choice(row, byId, families));
    const shots = rows.map((row, index): CanvasCompositionShot => {
        if (row.excludeFromFinal === true) return { rowId: row.id, state: "excluded" };
        const video = choices[index].selected;
        return video
            ? { rowId: row.id, state: "included", nodeId: video.id, media: compositionVersion(video.metadata!) }
            : { rowId: row.id, state: "missing" };
    });
    return { plan: { storyboardNodeId: script.id, shots }, choices };
}

export function includedVideoIds(plan: VideoCompositionPlan) {
    return plan.shots.flatMap((shot) => shot.state === "included" ? [shot.nodeId] : []);
}

export function requiredShotCount(plan: VideoCompositionPlan) {
    return plan.shots.filter((shot) => shot.state !== "excluded").length;
}

// Free selection has its own explicit order. The storyboard path uses the
// confirmed row order, including repeated takes. Neither uses canvas position.
export function selectionComposition(ids: string[], nodes: CanvasNodeData[]): VideoCompositionPlan {
    const byId = new Map(nodes.map((node) => [node.id, node]));
    const shots: CanvasCompositionShot[] = [];
    for (const id of ids) {
        const node = byId.get(id);
        if (node?.type === CanvasNodeType.Video && (node.metadata?.content || node.metadata?.storageKey)) {
            shots.push({ state: "included", nodeId: id, media: compositionVersion(node.metadata) });
        }
    }
    return { shots };
}

export function resolveComposition(plan: VideoCompositionPlan, nodes: CanvasNodeData[]) {
    const byId = new Map(nodes.map((node) => [node.id, node]));
    const script = plan.storyboardNodeId ? byId.get(plan.storyboardNodeId) : undefined;
    const ids = includedVideoIds(plan);
    const current = script?.type === CanvasNodeType.Script ? storyboardComposition(script, byId).plan : selectionComposition(ids, nodes);
    if (!sameComposition(plan, current)) throw new Error("分镜顺序或素材已变化，请核对后重新合成");
    return ids.map((id) => byId.get(id)!);
}

export function compositionInputs(videos: CanvasNodeData[]) {
    return videos.map(({ id, metadata: m }) => ({
        id, url: m?.content, storageKey: m?.storageKey,
        durationMs: m?.durationMs, hasAudio: m?.videoHasAudio ?? m?.hasAudio,
    }));
}
