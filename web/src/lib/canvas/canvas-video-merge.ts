import type { FFFSType } from "@ffmpeg/ffmpeg";
import { prepareClipTracks, probeClip, verifyMergedTracks } from "./canvas-video-merge-tracks";
import { getMediaBlob } from "@/services/file-storage";
import { assertUsableSegmentOutput } from "./canvas-video-segment-args";
import { prewarmFFmpeg, withFFmpegLease, type CanvasFFmpegProgress } from "./canvas-ffmpeg-session";

export type MergeVideoInput = { id: string; url?: string; storageKey?: string; durationMs?: number; hasAudio?: boolean };
export type MergeVideoProgress = CanvasFFmpegProgress | { phase: "saving" | "binding" | "done"; progress: number };

// ffmpeg 只在用户明确合并视频时加载，避免把 wasm 和 worker 放进画布首屏包体。
export async function loadFFmpeg(onProgress?: (progress: MergeVideoProgress) => void) {
    if (typeof __BEEFTV_HEAVY_MEDIA_ENABLED__ !== "undefined" && !__BEEFTV_HEAVY_MEDIA_ENABLED__) {
        throw new Error("精简版未包含 FFmpeg 本地媒体工具；请安装完整媒体包或使用模型生成与原素材编排");
    }
    return prewarmFFmpeg(onProgress);
}

/**
 * Start the shared browser worker before a user confirms a media operation.
 * The promise and worker are identical to `loadFFmpeg`, so this only moves
 * first-use initialization out of the blocking submit path.
 */
export function warmFFmpeg() {
    return loadFFmpeg();
}

export async function mergeVideos(inputs: MergeVideoInput[], onProgress?: (progress: MergeVideoProgress) => void, signal?: AbortSignal) {
    if (!inputs.length) throw new Error("请先选择要合成的视频");
    signal?.throwIfAborted();
    return withFFmpegLease(async ({ ffmpeg, filePrefix }) => {
        const { fetchFile } = await import("@ffmpeg/util");
        const temporary: string[] = [];
        const sources: Array<{ name: string; data: Blob }> = [];
        const sourceDir = filePrefix + "clips";
        let mounted = false;
        let created = false;
        const concatName = `${filePrefix}concat.txt`;
        const mergedName = `${filePrefix}merged.mp4`;
        try {
            for (let index = 0; index < inputs.length; index += 1) {
                signal?.throwIfAborted();
                const input = inputs[index];
                const storedBlob = input.storageKey ? await getMediaBlob(input.storageKey) : null;
                const remoteBlob = !storedBlob && input.url ? await fetch(input.url, { signal }).then((response) => {
                    if (!response.ok) throw new Error(`视频资源请求失败（${response.status}）`);
                    return response.blob();
                }) : null;
                const blob = storedBlob || remoteBlob;
                if (!blob) throw new Error(`无法读取第 ${index + 1} 个视频`);
                sources.push({ name: `${filePrefix}input-${index}.mp4`, data: blob });
                onProgress?.({ phase: "reading", progress: Math.round(((index + 1) / inputs.length) * 45) });
            }
            // For a full storyboard keep the original Blobs out of the WASM heap.
            if (sources.length > 2 || sources.some(s => s.data.size >= 4 * 1024 * 1024)) {
                await ffmpeg.createDir(sourceDir);
                created = true;
                mounted = await ffmpeg.mount("WORKERFS" as FFFSType, { blobs: sources }, sourceDir);
            }
            const clips: Awaited<ReturnType<typeof probeClip>>[] = [];
            for (const source of sources) {
                signal?.throwIfAborted();
                if (!mounted) {
                    temporary.push(source.name);
                    await ffmpeg.writeFile(source.name, await fetchFile(source.data));
                }
                const file = mounted ? sourceDir + "/" + source.name : source.name;
                clips.push(await probeClip(ffmpeg, file, signal));
            }
            sources.length = 0;
            const { files, audio } = await prepareClipTracks(ffmpeg, clips, filePrefix, temporary, signal);
            const concatList = files.map((file, index) => `file '${file}'\nduration ${clips[index].seconds.toFixed(6)}`).join("\n");
            await ffmpeg.writeFile(concatName, concatList);
            onProgress?.({ phase: "encoding", progress: 55 });
            // 先尝试无损拼接；不同模型输出的编码参数不一致时再回退到统一转码。
            const source = ["-fflags", "+genpts", "-f", "concat", "-safe", "0", "-i", concatName, ...audio];
            const outputOptions = ["-movflags", "+faststart", mergedName];
            let exitCode = await ffmpeg.exec([...source, audio.length ? "-c:v" : "-c", "copy", ...outputOptions]);
            if (exitCode !== 0) {
                signal?.throwIfAborted();
                exitCode = await ffmpeg.exec([...source, "-c:v", "libx264", "-crf", "18", ...(audio.length ? [] : ["-c:a", "aac"]), ...outputOptions]);
            }
            if (exitCode !== 0) throw new Error("视频编码失败，请确认视频编码格式兼容");
            signal?.throwIfAborted();
            verifyMergedTracks(clips, await probeClip(ffmpeg, mergedName, signal));
            const output = await ffmpeg.readFile(mergedName);
            assertUsableSegmentOutput(output, "video");
            onProgress?.({ phase: "encoding", progress: 100 });
            return new Blob([output as BlobPart], { type: "video/mp4" });
        } catch (error) {
            signal?.throwIfAborted();
            throw error;
        } finally {
            if (!signal?.aborted) {
                if (mounted) await ffmpeg.unmount(sourceDir);
                if (created) await ffmpeg.deleteDir(sourceDir);
                await Promise.all([...temporary, concatName, mergedName].map((file) => ffmpeg.deleteFile(file).catch(() => undefined)));
            }
        }
    }, { signal, onProgress });
}
