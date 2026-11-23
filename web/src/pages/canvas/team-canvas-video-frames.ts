import { resourceIdFromStorageKey } from "@/lib/resource-reference";
import type { TeamGenerationQuote } from "@/services/api/team-member";
import type { CanvasNodeData, CanvasNodeMetadata } from "@/types/canvas";

type References = Record<"image" | "video" | "audio", string[]>;

function teamVideoFrameSelections(metadata: CanvasNodeMetadata) {
    return [
        { id: metadata.videoStartFrameNodeId, name: "first", role: "first_frame" },
        { id: metadata.videoEndFrameNodeId, name: "last", role: "last_frame" },
        { id: metadata.videoMiddleFrameNodeId, name: "middle", role: "middle_frame" },
    ] as const;
}

export function teamVideoFrameRoles(metadata: CanvasNodeMetadata) {
    return teamVideoFrameSelections(metadata).filter((item) => item.id).map((item) => item.name).join(",");
}

export function remapTeamVideoReferenceOrder(order: string[] | undefined, references: References, nodes: CanvasNodeData[]) {
    if (!order) return undefined;
    const available = new Set([...references.image, ...references.video, ...references.audio]);
    const mapped = order.map((id) => {
        if (available.has(id)) return id;
        const matches = nodes.filter((node) => available.has(node.id) && (node.metadata as { teamGenerationAssetId?: string } | undefined)?.teamGenerationAssetId === id);
        if (matches.length !== 1) throw new Error("视频参考素材顺序无法核对，请重新选择");
        return matches[0].id;
    });
    if (new Set(mapped).size !== mapped.length) throw new Error("视频参考素材顺序重复，请重新选择");
    return mapped;
}

export function remapTeamVideoPromptReferences(prompt: string, references: References, metadata: CanvasNodeMetadata) {
    const original = [...references.image, ...references.video, ...references.audio];
    const order = metadata.videoReferenceOrder || [];
    if (new Set(original).size !== original.length || new Set(order).size !== order.length || order.some((id) => !original.includes(id))) throw new Error("视频参考素材顺序无法核对，请重新选择");
    const ordered = [...order, ...original.filter((id) => !order.includes(id))];
    const frames = [metadata.videoStartFrameNodeId, metadata.videoEndFrameNodeId, metadata.videoMiddleFrameNodeId];
    const emitted = ordered.flatMap((id) => Array(Math.max(1, frames.filter((frame) => frame === id).length)).fill(id) as string[]);
    const kinds = { 图片: "image", 视频: "video", 音频: "audio" } as const;
    return prompt.replace(/@(图片|视频|音频)(\d+)/gu, (_token, label: keyof typeof kinds, number: string) => {
        const kind = kinds[label];
        const id = references[kind][Number(number) - 1];
        const position = emitted.filter((item) => references[kind].includes(item)).indexOf(id);
        if (!id || position < 0) throw new Error(`提示词中的 @${label}${number} 没有对应的参考素材`);
        return `@${label}${position + 1}`;
    });
}

export function teamVideoFrameSummary(quote: Pick<TeamGenerationQuote, "videoFramePlan">, nodes: CanvasNodeData[]) {
    const plan = quote.videoFramePlan;
    if (!plan) return "";
    const labels = { first_frame: "首帧", last_frame: "尾帧", middle_frame: "中间帧" } as const;
    const mediaLabels = { image: "角色补充图", audio: "角色声音", video: "视频" } as const;
    const order = `参考顺序：${plan.references.map((item, index) => `${index + 1}. ${nodes.find((node) => node.id === item.nodeId)?.title || mediaLabels[item.kind]}${item.role === "reference" ? "" : `（${labels[item.role]}）`}`).join("，")}`;
    const frames = plan.references.flatMap((item) => {
        if (item.role === "reference") return [];
        const name = nodes.find((node) => node.id === item.nodeId)?.title || "图片";
        const time = item.role === "middle_frame" && plan.middleFrameTime != null ? `（${plan.middleFrameTime} 秒）` : "";
        return [`${labels[item.role]}：${name}${time}`];
    });
    return [order, ...frames].join("，");
}

function verifyOrderedCharacterVideoQuote(quote: TeamGenerationQuote, metadata: CanvasNodeMetadata, references: References, nodes: Map<string, CanvasNodeData>) {
    const mismatch = () => new Error("团队报价的角色视频参考顺序或素材与画布不一致，请重新报价");
    const plan = quote.videoFramePlan;
    const roles = teamVideoFrameSelections(metadata);
    const frameRoles = teamVideoFrameRoles(metadata);
    if (!plan || (plan.operation !== "reference_to_video" && plan.operation !== "image_to_video") || metadata.videoEditOperation !== plan.operation || quote.firstFrameNodeId || plan.frameRoles !== frameRoles || plan.middleFrameTime !== metadata.videoMiddleFrameTime || !Array.isArray(plan.references)) throw mismatch();
    if ((!frameRoles && plan.operation !== "reference_to_video") || Boolean(metadata.videoMiddleFrameNodeId) !== (metadata.videoMiddleFrameTime != null)) throw mismatch();
    for (const { id } of roles) {
        if (!id) continue;
        const node = nodes.get(id);
        if (!references.image.includes(id) || node?.type !== "image" || node.metadata?.workflowKind === "character" || !resourceIdFromStorageKey(node.metadata?.storageKey)?.trim()) throw mismatch();
    }
    const visible = new Map<string, keyof References>();
    for (const kind of ["image", "video", "audio"] as const) {
        for (const id of references[kind]) {
            if (visible.has(id) || !nodes.has(id)) throw mismatch();
            visible.set(id, kind);
        }
    }
    const order = metadata.videoReferenceOrder || [];
    const selected = new Set(order);
    if (selected.size !== order.length || order.some((id) => !visible.has(id))) throw mismatch();
    const seen = new Set<string>();
    const counts: Record<keyof References, number> = { image: 0, video: 0, audio: 0 };
    const extraImages: string[] = [];
    const extraAudio: string[] = [];
    for (const item of plan.references) {
        if (!item || !resourceIdFromStorageKey(item.storageKey)?.trim()) throw mismatch();
        const kind = visible.get(item.nodeId);
        const selectedRoles = roles.filter((role) => role.id === item.nodeId);
        if (kind) {
            const node = nodes.get(item.nodeId)!;
            if (item.kind !== kind || (node.metadata?.workflowKind !== "character" && node.metadata?.storageKey !== item.storageKey)) throw mismatch();
            if (selectedRoles.length ? !selectedRoles.some((role) => role.role === item.role) : item.role !== "reference" || seen.has(item.nodeId)) throw mismatch();
        } else {
            if (item.role !== "reference" || seen.has(item.nodeId) || nodes.has(item.nodeId) || !/^[a-f0-9]{64}$/u.test(item.nodeId) || (item.kind !== "image" && item.kind !== "audio")) throw mismatch();
            (item.kind === "image" ? extraImages : extraAudio).push(item.nodeId);
        }
        seen.add(item.nodeId);
        counts[item.kind]++;
    }
    const base = [...references.image, ...extraImages, ...references.video, ...references.audio, ...extraAudio];
    const ordered = [...order, ...base.filter((id) => !selected.has(id))];
    const expected = ordered.flatMap((id) => {
        const selectedRoles = roles.filter((role) => role.id === id);
        return (selectedRoles.length ? selectedRoles.map((role) => role.role) : ["reference"]).map((role) => ({ nodeId: id, role }));
    });
    if (plan.references.length !== expected.length || plan.references.some((item, index) => item.nodeId !== expected[index].nodeId || item.role !== expected[index].role) || JSON.stringify(quote.referenceNodeIds || []) !== JSON.stringify(ordered.filter((id) => visible.has(id)))) throw mismatch();
    if (counts.image !== (quote.pricing.referenceImages ?? 0) || counts.video !== (quote.pricing.referenceVideos ?? 0) || counts.audio !== (quote.pricing.referenceAudios ?? 0)) throw new Error("团队报价的角色视频参考数量与发送计划不一致，请重新报价");
    return counts.image;
}

export function verifyTeamVideoFrameQuote(quote: TeamGenerationQuote, target: CanvasNodeData, references: References, nodes: CanvasNodeData[]) {
    const metadata = target.metadata || {};
    const nodesById = new Map(nodes.map((node) => [node.id, node]));
    const hasCharacters = references.image.some((id) => nodesById.get(id)?.metadata?.workflowKind === "character");
    const advanced = Boolean(metadata.videoEndFrameNodeId || metadata.videoMiddleFrameNodeId || metadata.videoMiddleFrameTime != null || metadata.videoReferenceOrder != null || metadata.videoEditOperation === "reference_to_video" || (hasCharacters && metadata.videoStartFrameNodeId));
    if (!advanced) {
        const first = metadata.videoEditOperation === "image_to_video" ? metadata.videoStartFrameNodeId : undefined;
        if (quote.videoFramePlan || ((first || quote.firstFrameNodeId) && (!first || quote.firstFrameNodeId !== first))) throw new Error("团队报价的首帧与画布不一致，请重新报价");
        return references.image.length;
    }
    if (hasCharacters) return verifyOrderedCharacterVideoQuote(quote, metadata, references, nodesById);
    const plan = quote.videoFramePlan;
    const roles = teamVideoFrameSelections(metadata);
    const sourceOrder = [...references.image, ...references.video, ...references.audio];
    const requested = metadata.videoReferenceOrder || [];
    if (!plan || quote.firstFrameNodeId || new Set(sourceOrder).size !== sourceOrder.length || new Set(requested).size !== requested.length || requested.some((id) => !sourceOrder.includes(id)) || roles.some((item) => item.id && !references.image.includes(item.id))) throw new Error("团队报价的关键帧与画布不一致，请重新报价");
    const ordered = [...requested, ...sourceOrder.filter((id) => !requested.includes(id))];
    const expected = ordered.flatMap((id) => {
        const node = nodes.find((item) => item.id === id);
        const kind = references.image.includes(id) ? "image" : references.video.includes(id) ? "video" : "audio";
        const storageKey = node?.metadata?.storageKey;
        const selected = roles.filter((item) => item.id === id);
        if (!storageKey || (selected.length && kind !== "image")) throw new Error("团队报价的关键帧素材无法核对，请重新报价");
        return (selected.length ? selected.map((item) => item.role) : ["reference"]).map((role) => ({ nodeId: id, kind, storageKey, role }));
    });
    const expectedRoles = roles.filter((item) => item.id).map((item) => item.name).join(",");
    if (plan.operation !== metadata.videoEditOperation || plan.frameRoles !== expectedRoles || plan.middleFrameTime !== metadata.videoMiddleFrameTime || !Array.isArray(plan.references) || plan.references.length !== expected.length || plan.references.some((item, index) => item.nodeId !== expected[index].nodeId || item.kind !== expected[index].kind || item.storageKey !== expected[index].storageKey || item.role !== expected[index].role)) throw new Error("团队报价的关键帧顺序或时间与画布不一致，请重新报价");
    for (const kind of ["image", "video", "audio"] as const) {
        const count = expected.filter((item) => item.kind === kind).length;
        const priced = kind === "image" ? quote.pricing.referenceImages : kind === "video" ? quote.pricing.referenceVideos : quote.pricing.referenceAudios;
        if ((priced ?? 0) !== count) throw new Error("团队报价的关键帧数量与画布不一致，请重新报价");
    }
    return expected.filter((item) => item.kind === "image").length;
}
