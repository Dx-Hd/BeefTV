// 资产到时间线片段的纯转换：只做类型映射和结构组装，不读取网络或修改编辑器状态。
// 资产是"仅时间线作用域"的直连媒体：nodeId 用 `asset:<id>` 前缀（不指向画布节点），
// 预览/导出从 directMedia 解析媒体，不回画布查节点。

import type { ProjectAsset } from "@/services/api/projects";
import type { TimelineClip, TimelineClipKind, TimelineDirectMedia } from "@/types/timeline";

const MEDIA_TYPE_TO_KIND: Record<string, TimelineClipKind | undefined> = {
    video: "video",
    audio: "audio",
    image: "image",
    text: "text",
};

export function assetToClipKind(mediaType: string): TimelineClipKind | null {
    return MEDIA_TYPE_TO_KIND[mediaType] ?? null;
}

export type MakeClipFromAssetOptions = {
    /** 目标轨道 id（调用方已按 kind 选好轨道）。 */
    trackId: string;
    /** 时间线起点（毫秒，通常为该轨道当前末尾）。 */
    startMs: number;
    /** 默认时长（毫秒）；资产无时长元数据时使用。 */
    defaultDurationMs?: number;
    /** 时间线内唯一 id（调用方负责去重，通常 `asset:<id>:<n>`）。 */
    id?: string;
};

export function makeClipFromAsset(asset: ProjectAsset, options: MakeClipFromAssetOptions): TimelineClip | null {
    const kind = assetToClipKind(asset.mediaType);
    if (!kind) return null;
    if (kind === "text") return null; // 文本资产不直接入轨（走字幕/文字工具）
    return {
        id: options.id ?? `asset:${asset.id}`,
        kind,
        nodeId: `asset:${asset.id}`,
        trackId: options.trackId,
        startMs: options.startMs,
        durationMs: asset.durationMs && asset.durationMs > 0 ? asset.durationMs : (options.defaultDurationMs ?? 3_000),
        title: asset.title,
        directMedia: {
            id: asset.id,
            kind: kind === "subtitle" ? "text" : kind,
            title: asset.title,
            storageKey: asset.storageKey,
        },
    };
}

/** 同一批选择从最新草稿找空位，保证同轨片段按选择顺序落在播放头右侧。 */
export function insertDirectTimelineClip(clips: TimelineClip[], media: TimelineDirectMedia, id: string, trackId: string, playheadMs: number): TimelineClip[] {
    if (media.kind === "text") return clips;
    const durationMs = media.durationMs && media.durationMs > 0 ? Math.round(media.durationMs) : 4000;
    let startMs = playheadMs;
    for (const other of clips.filter(item => item.trackId === trackId).sort((a, b) => a.startMs - b.startMs)) {
        if (startMs + durationMs <= other.startMs) break;
        startMs = Math.max(startMs, other.startMs + other.durationMs);
    }
    return [...clips, { id, nodeId: id, kind: media.kind, trackId, title: media.title, startMs, durationMs, directMedia: media,
        ...(media.kind !== "image" ? { sourceStartMs: 0, sourceDurationMs: durationMs } : {}),
        ...(media.kind === "audio" ? { volume: 1, fadeInMs: 0, fadeOutMs: 0 } : {}) }];
}

/** 延长静帧只挪动实际被压到的同轨后续镜头。 */
export function resizeTimelineStill(clips: TimelineClip[], image: TimelineClip, durationMs: number): TimelineClip[] {
    let end = image.startMs + durationMs;
    const offsets = new Map<string, number>();
    for (const clip of clips.filter(item => item.trackId === image.trackId && item.id !== image.id && item.startMs >= image.startMs).sort((a, b) => a.startMs - b.startMs)) {
        if (clip.startMs >= end) break;
        offsets.set(clip.id, end);
        end += clip.durationMs;
    }
    return clips.map(clip => clip.id === image.id ? { ...clip, durationMs } : offsets.has(clip.id) ? { ...clip, startMs: offsets.get(clip.id)! } : clip);
}
