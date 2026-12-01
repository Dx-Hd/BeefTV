// Browser wasm export: compile via the local planning API, then lower the
// returned canonical plan. This module must not re-select content from the
// raw timeline if the endpoint fails.
import { compileTimelineRenderPlan } from "@/services/api/timeline-tasks";
import { getImageBlob } from "@/services/image-storage";
import { getMediaBlob } from "@/services/file-storage";
import { ownedResourceIdFromMediaRef } from "@/services/api/resources";
import { getTeamCanvasSession, isTeamCanvasContext, requireCurrentTeamCanvasSession, teamCanvasLifetimeSignal, type TeamCanvasSession } from "@/services/team-canvas-session";
import { readTeamResource } from "@/services/team-resource";
import { isWailsNativeShell, MAX_OWNED_ARTIFACT_BYTES, saveOwnedOrBrowserBlob, saveOwnedOrBrowserVideoBlob, type OwnedMediaSaveResult } from "@/services/desktop-media-save";
import { streamDesktopVideo } from "@/services/desktop-video-export";
import { sanitizeDownloadFileName } from "@/lib/canvas/canvas-media-download";
import { applySourceFacts, canonicalSourceIds, type CanonicalSourceFacts, type CanonicalSourceMeta } from "./timeline-canonical-plan";
import { rasterizeTimelineSubtitle } from "./timeline-subtitle-image";
import type { TimelineClip, TimelineProject } from "@/types/timeline";
import type { CanvasNodeData } from "@/types/canvas";
import { getVisibleMediaClips, lowerCanonicalPlan, type TimelineRenderContext, type TimelineRenderSource } from "./timeline-to-ffmpeg";
import { cleanupRenderFiles, executeTimelineRenderPlan, type TimelineRenderEngine } from "./timeline-render-service";

export type TimelineExportProgress = {
    phase: "loading" | "reading" | "encoding";
    percent: number;
    detail: string;
};

export type TimelineExportOptions = {
    onProgress?: (progress: TimelineExportProgress) => void;
    context?: Partial<TimelineRenderContext>;
    signal?: AbortSignal;
};

export function collectCanvasTimelineRenderSources(timeline: TimelineProject, nodes: CanvasNodeData[]): TimelineRenderSource[] {
    const clips = getVisibleMediaClips(timeline);
    if (!clips.length) throw new Error("时间线没有可渲染的媒体片段");
    const sources: TimelineRenderSource[] = [];
    for (const clip of clips) {
        const source = nodes.find((node) => node.id === clip.nodeId);
        const media = clip.directMedia;
        if (sources.some((item) => item.nodeId === clip.nodeId)) continue;
        if (!source && !media) throw new Error("找不到素材：" + (clip.title || clip.nodeId));
        sources.push({ nodeId: clip.nodeId, kind: clip.kind, fileName: `input-${sources.length}.mp4`, durationMs: clip.sourceDurationMs || clip.durationMs,
            storageKey: media ? media.storageKey : source?.metadata?.storageKey,
            url: media ? media.url || media.dataUrl || media.content : source?.metadata?.content || undefined });
    }
    return sources;
}

export function teamTimelinePreviewSources(clips: TimelineClip[], nodes: CanvasNodeData[]) {
    if (!isTeamCanvasContext()) return { clips, nodes };
    const session = getTeamCanvasSession();
    const safeKey = (storageKey?: string, url?: string) => {
        const id = session && ownedResourceIdFromMediaRef(storageKey, url);
        return id ? `resource:${id}` : undefined;
    };
    return {
        clips: clips.map((clip) => clip.directMedia ? { ...clip, directMedia: { ...clip.directMedia, storageKey: safeKey(clip.directMedia.storageKey, clip.directMedia.url || clip.directMedia.dataUrl || clip.directMedia.content), url: undefined, dataUrl: undefined, content: undefined } } : clip),
        nodes: nodes.map((node) => node.metadata ? { ...node, metadata: { ...node.metadata, storageKey: safeKey(node.metadata.storageKey, node.metadata.content), content: undefined } } : node),
    };
}

export function captureTimelineExportSession(): TeamCanvasSession | undefined {
    const session = getTeamCanvasSession();
    if (isTeamCanvasContext() && !session) throw new Error("团队画布尚未准备好，请重新进入");
    return session;
}

export function requireTimelineExportSession(session: TeamCanvasSession | undefined, signal?: AbortSignal) {
    signal?.throwIfAborted();
    if (session) requireCurrentTeamCanvasSession(session);
    else if (isTeamCanvasContext()) throw new Error("画布会话已切换，请重新打开");
}

export async function saveTimelineExportBlob(fileName: string, blob: Blob, session: TeamCanvasSession | undefined, signal?: AbortSignal): Promise<OwnedMediaSaveResult> {
    requireTimelineExportSession(session, signal);
    if (!session) return saveOwnedOrBrowserVideoBlob(fileName, blob);
    if (!isWailsNativeShell() && !hasDesktopTeamHost()) return saveOwnedOrBrowserBlob(fileName, blob);
    const save = window.go?.main?.DesktopApp?.SaveOwnedArtifact;
    if (blob.size > MAX_OWNED_ARTIFACT_BYTES || !save) {
        const lifetime = teamCanvasLifetimeSignal(session);
        return streamDesktopVideo(fileName, blob, signal ? AbortSignal.any([signal, lifetime]) : lifetime);
    }
    const bytes = new Uint8Array(await blob.arrayBuffer());
    requireTimelineExportSession(session, signal);
    let binary = "";
    for (let offset = 0; offset < bytes.length; offset += 0x8000) binary += String.fromCharCode(...bytes.subarray(offset, offset + 0x8000));
    const saved = await save(sanitizeDownloadFileName(fileName, "成片.mp4"), btoa(binary));
    requireTimelineExportSession(session, signal);
    return saved ? "saved" : "cancelled";
}

function hasDesktopTeamHost() {
    if (typeof window === "undefined" || window.parent === window) return false;
    try { return Boolean(window.parent?.go?.main?.DesktopApp?.SaveOwnedArtifact); } catch { return false; }
}

async function fetchSourceBlob(source: TimelineRenderSource, session: TeamCanvasSession | undefined, signal?: AbortSignal): Promise<Blob> {
    if (session) {
        const resourceId = ownedResourceIdFromMediaRef(source.storageKey, source.url);
        if (!resourceId) throw new Error("团队素材尚未确认保存：" + source.nodeId);
        return readTeamResource(session, resourceId, { signal });
    }
    if (source.storageKey) {
        const stored = await (source.kind === "image" ? getImageBlob(source.storageKey) : getMediaBlob(source.storageKey));
        if (stored) return stored;
    }
    if (source.url) {
        const response = await fetch(source.url, { signal });
        if (!response.ok) throw new Error("视频资源请求失败（" + response.status + "）");
        return response.blob();
    }
    throw new Error("找不到素材 " + source.nodeId + " 的媒体文件");
}

function createWasmEngine(ffmpeg: import("@ffmpeg/ffmpeg").FFmpeg, assertCurrent: () => void): TimelineRenderEngine {
    let logBuffer = "";
    ffmpeg.on("log", ({ message }) => {
        logBuffer += message + "\n";
    });
    return {
        async writeFile(name, data) {
            assertCurrent();
            await ffmpeg.writeFile(name, typeof data === "string" ? new TextEncoder().encode(data) : data);
            assertCurrent();
        },
        async readFile(name) {
            assertCurrent();
            const result = await ffmpeg.readFile(name);
            assertCurrent();
            return result;
        },
        async deleteFile(name) {
            await ffmpeg.deleteFile(name);
        },
        async exec(args) {
            assertCurrent();
            const exitCode = await ffmpeg.exec(["-y", ...args]);
            assertCurrent();
            const log = logBuffer;
            logBuffer = "";
            return { exitCode, log };
        },
    };
}

function toCompileSources(sources: TimelineRenderSource[]): CanonicalSourceMeta[] {
    return sources.map((source) => ({
        id: source.nodeId,
        kind: source.kind,
        hasAudio: source.hasAudio,
        durationMs: source.durationMs,
    }));
}

/** 导出时间线为 MP4：取语义计划 → 写媒体 → 按计划逐步执行 → 返回 Blob（下载由调用方处理） */
export async function exportTimelineToMp4(timeline: TimelineProject, sources: TimelineRenderSource[], options: TimelineExportOptions = {}): Promise<Blob> {
    const { onProgress, context, signal } = options;
    const session = captureTimelineExportSession();
    const assertCurrent = () => requireTimelineExportSession(session, signal);
    assertCurrent();
    onProgress?.({ phase: "loading", percent: 0, detail: "生成渲染计划" });
    assertCurrent();
    const canonical = await compileTimelineRenderPlan({
        timeline,
        sources: toCompileSources(sources),
        options: {
            width: context?.width,
            height: context?.height,
            fps: context?.fps,
            sampleRate: context?.sampleRate,
            burnSubtitles: context?.burnSubtitles,
        },
    }, signal);
    assertCurrent();
    const sourceById = new Map(sources.map((item) => [item.nodeId, item]));
    for (const sourceId of canonicalSourceIds(canonical)) {
        if (!sourceById.has(sourceId)) throw new Error("找不到素材：" + sourceId);
    }
    if (!__BEEFTV_HEAVY_MEDIA_ENABLED__) throw new Error("精简版未包含 FFmpeg 本地媒体工具，请安装完整媒体包");
    onProgress?.({ phase: "loading", percent: 0, detail: "加载 FFmpeg" });
    const [{ FFmpeg }, { default: coreURL }, { default: wasmURL }, { fetchFile }] = await Promise.all([import("@ffmpeg/ffmpeg"), import("@ffmpeg/core?url"), import("@ffmpeg/core/wasm?url"), import("@ffmpeg/util")]);
    assertCurrent();
    // Each export owns its worker: cancellation cannot interrupt video merge or another dialog.
    const ffmpeg = new FFmpeg();
    const abort = () => ffmpeg.terminate();
    signal?.addEventListener("abort", abort, { once: true });
    const writtenFiles = new Set<string>();
    const preparedSources: TimelineRenderSource[] = [];
    const facts: Record<string, CanonicalSourceFacts> = {};
    const engine = createWasmEngine(ffmpeg, assertCurrent);
    const width = canonical.output.width;
    const height = canonical.output.height;

    try {
        await ffmpeg.load({ coreURL, wasmURL });
        assertCurrent();
        for (const sourceId of canonicalSourceIds(canonical)) {
            const source = sourceById.get(sourceId)!;
            assertCurrent();
            onProgress?.({ phase: "reading", percent: 5, detail: "读取素材 " + source.fileName });
            assertCurrent();
            const blob = await fetchSourceBlob(source, session, signal);
            assertCurrent();
            const bytes = await fetchFile(blob);
            assertCurrent();
            writtenFiles.add(source.fileName);
            await ffmpeg.writeFile(source.fileName, bytes);
            assertCurrent();
            writtenFiles.add("probe.json");
            await ffmpeg.writeFile("probe.json", new Uint8Array());
            assertCurrent();
            const probeCode = await ffmpeg.ffprobe(["-v", "error", "-show_entries", "stream=codec_type:format=duration", "-of", "json", source.fileName, "-o", "probe.json"]);
            assertCurrent();
            // Shipped core 0.12.10 returns -1 after a successful ffprobe write. Require fresh valid metadata below.
            if (probeCode !== 0 && probeCode !== -1) throw new Error("无法解析素材：" + source.nodeId);
            const probe = JSON.parse(await ffmpeg.readFile("probe.json", "utf8") as string) as { streams?: { codec_type: string }[]; format?: { duration?: string } };
            assertCurrent();
            const hasAudio = probe.streams?.some((stream) => stream.codec_type === "audio") ?? false;
            const hasVideo = probe.streams?.some((stream) => stream.codec_type === "video") ?? false;
            const durationMs = Number(probe.format?.duration) * 1000;
            facts[source.nodeId] = { hasAudio, hasVideo, durationMs: Number.isFinite(durationMs) ? durationMs : 0 };
            preparedSources.push({ ...source, hasAudio });
        }
        applySourceFacts(canonical, facts);

        const subtitleImages: string[] = [];
        if (canonical.output.burnSubtitles !== false) {
            for (const clip of canonical.subtitles || []) {
                assertCurrent();
                const name = `subtitle-${subtitleImages.length}.png`;
                const bytes = await rasterizeTimelineSubtitle(clip.text, width, height);
                assertCurrent();
                writtenFiles.add(name);
                await ffmpeg.writeFile(name, bytes);
                assertCurrent();
                subtitleImages.push(name);
            }
        }
        const plan = lowerCanonicalPlan(canonical, preparedSources, { outputName: context?.outputName, subtitleImages });
        onProgress?.({ phase: "encoding", percent: 10, detail: "开始编码" });
        const execution = await executeTimelineRenderPlan({
            plan,
            engine,
            signal,
            writtenFiles,
            onProgress: (progress) => onProgress?.({ phase: "encoding", percent: progress.percent, detail: progress.detail }),
        });
        assertCurrent();
        onProgress?.({ phase: "encoding", percent: 100, detail: "导出完成" });
        assertCurrent();
        return new Blob([execution.output as BlobPart], { type: "video/mp4" });
    } catch (error) {
        assertCurrent();
        throw error;
    } finally {
        signal?.removeEventListener("abort", abort);
        if (!signal?.aborted) await cleanupRenderFiles(engine, [...writtenFiles, "concat.txt"]);
        ffmpeg.terminate();
        assertCurrent();
    }
}
