import { createFFmpegSession } from "@/lib/canvas/canvas-ffmpeg-session";
import { isEmbeddedRuntime } from "@/lib/embedded-runtime";
import { getActiveUserScope, onStorageNamespaceChange } from "@/lib/user-scope";
import { refreshResource, prepareResourcePlayback, getResourceBlob, getResourcePlayback, resourceIdFromStorageKey, type ResourcePlayback } from "@/services/api/resources";
import { resolveMediaUrl } from "@/services/file-storage";
import { getTeamCanvasSession, requireCurrentTeamCanvasSession } from "@/services/team-canvas-session";

export async function resolveResourceVideoPlayback(storageKey: string, fallback: string, signal: AbortSignal, needsCompatible = false): Promise<string | ResourcePlayback> {
    const id = resourceIdFromStorageKey(storageKey);
    const team = getTeamCanvasSession();
    if (id && team) {
        const scope = isEmbeddedRuntime() ? `embedded-workspace-v1:${team.scope}` : team.scope;
        const controller = new AbortController();
        const abort = () => controller.abort(signal.reason);
        signal.addEventListener("abort", abort, { once: true });
        const stopWatching = onStorageNamespaceChange(() => controller.abort());
        const assertCurrent = () => {
            signal.throwIfAborted();
            controller.signal.throwIfAborted();
            requireCurrentTeamCanvasSession(team);
            if (getActiveUserScope() !== scope) throw new Error("团队画布作用域已切换，请重新打开视频");
        };
        try {
            assertCurrent();
            const blob = await getResourceBlob(storageKey, { signal: controller.signal });
            assertCurrent();
            if (!blob) throw new Error("团队视频读取失败，请重试");
            if (!needsCompatible) return { blob, compatible: false };
            return { blob: await transcodeTeamPlayback(blob, assertCurrent, controller.signal), compatible: true };
        } finally {
            stopWatching();
            signal.removeEventListener("abort", abort);
        }
    }
    if (id) {
        let resource = await refreshResource(id, { signal });
        if (needsCompatible && resource.playbackStatus !== "processing") {
            resource = await prepareResourcePlayback(id, { signal });
        }
        for (let attempt = 0; resource.playbackStatus === "processing"; attempt += 1) {
            if (attempt >= 120) throw new Error("视频预览仍在准备中，请稍后重新打开");
            await waitForPlaybackPoll(signal);
            resource = await refreshResource(id, { signal });
        }
        if (resource.playbackStatus === "ready") {
            const playback = await getResourcePlayback(storageKey, { signal });
            if (!playback) throw new Error("视频预览不可用，请重试");
            return playback;
        }
        if (needsCompatible && resource.playbackStatus !== "ready") throw new Error("视频已导入，暂时无法准备预览，请重试。原文件仍可下载。");
    }
    const url = await resolveMediaUrl(storageKey, fallback);
    if (signal.aborted) throw signal.reason;
    return url;
}

async function transcodeTeamPlayback(blob: Blob, assertCurrent: () => void, signal: AbortSignal) {
    const session = createFFmpegSession();
    try {
        return await session.withLease(async ({ ffmpeg, filePrefix }) => {
            const input = `${filePrefix}input.bin`;
            const output = `${filePrefix}preview.mp4`;
            try {
                const bytes = new Uint8Array(await blob.arrayBuffer());
                assertCurrent();
                await ffmpeg.writeFile(input, bytes);
                assertCurrent();
                const code = await ffmpeg.exec([
                    "-y", "-protocol_whitelist", "file", "-i", input, "-map", "0:v:0", "-map", "0:a:0?",
                    "-c:v", "libx264", "-preset", "veryfast", "-crf", "23", "-pix_fmt", "yuv420p",
                    "-vf", "scale=w='min(1920,iw)':h='min(1080,ih)':force_original_aspect_ratio=decrease:force_divisible_by=2",
                    "-c:a", "aac", "-b:a", "128k", "-movflags", "+faststart", output,
                ]);
                assertCurrent();
                if (code !== 0) throw new Error("当前浏览器无法转换该视频，请下载原文件查看");
                const converted = await ffmpeg.readFile(output);
                assertCurrent();
                if (!(converted instanceof Uint8Array) || converted.byteLength === 0) throw new Error("视频预览转换失败，请下载原文件查看");
                return new Blob([converted as BlobPart], { type: "video/mp4" });
            } finally {
                await Promise.all([input, output].map((file) => ffmpeg.deleteFile(file).catch(() => undefined)));
            }
        }, { signal });
    } finally {
        session.dispose();
    }
}

function waitForPlaybackPoll(signal: AbortSignal) {
    return new Promise<void>((resolve, reject) => {
        if (signal.aborted) { reject(signal.reason); return; }
        const cleanup = () => { clearTimeout(timer); signal.removeEventListener("abort", abort); };
        const abort = () => { cleanup(); reject(signal.reason); };
        const timer = setTimeout(() => { cleanup(); resolve(); }, 2500);
        signal.addEventListener("abort", abort, { once: true });
    });
}
