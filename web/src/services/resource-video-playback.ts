import { createFFmpegSession } from "@/lib/canvas/canvas-ffmpeg-session";
import { isEmbeddedRuntime } from "@/lib/embedded-runtime";
import { isNativeDesktopRuntime } from "@/lib/runtime-mode";
import { getActiveUserScope, onStorageNamespaceChange } from "@/lib/user-scope";
import { ApiError, http } from "@/services/api/request";
import { refreshResource, prepareResourcePlayback, getResourceBlob, getResourcePlayback, ownedResourceIdFromMediaRef, playbackVariantUrl, resourceStorageKey, type ResourcePlayback } from "@/services/api/resources";
import { resolveMediaUrl } from "@/services/file-storage";
import { getTeamCanvasSession, isTeamCanvasContext, requireCurrentTeamCanvasSession, teamCanvasLifetimeSignal } from "@/services/team-canvas-session";

function browserPlaybackUrl(id: string, team = isTeamCanvasContext()) {
    if (!id || typeof window === "undefined" || !window.location?.origin || isNativeDesktopRuntime() || isEmbeddedRuntime()) return "";
    const url = playbackVariantUrl(id, team);
    const target = new URL(url, window.location.href);
    return target.origin === window.location.origin && /^https?:$/.test(target.protocol) ? url : "";
}

// HTMLMediaElement cannot send a Bearer header. The server exchanges the
// current member session for a short-lived HttpOnly cookie scoped to one file.
async function grantPlayback(token: string, id: string, requestSignal: AbortSignal) {
    const grant = async () => {
        requestSignal.throwIfAborted();
        const data = await http.post<{ expiresIn: number }>(`/team/resources/${encodeURIComponent(id)}/playback-access`, {}, {
            signal: requestSignal, headers: { Authorization: `Bearer ${token}` },
        });
        requestSignal.throwIfAborted();
        if (!Number.isSafeInteger(data?.expiresIn) || data.expiresIn <= 0 || data.expiresIn > 86400) throw new Error("团队播放授权无效");
        return data.expiresIn;
    };
    let ttl: number;
    try {
        ttl = await grant();
    } catch (error) {
        // Older servers have no cookie exchange. Their file route still
        // requires the member's exact credentials; never try an anonymous URL.
        if (error instanceof ApiError && [404, 405].includes(error.status || 0)) return false;
        throw error;
    }
    const renew = (seconds: number) => {
        if (requestSignal.aborted) return;
        timer = setTimeout(() => { void grant().then(renew).catch(() => clearTimeout(timer)); }, seconds * 800);
    };
    let timer: ReturnType<typeof setTimeout>;
    requestSignal.addEventListener("abort", () => clearTimeout(timer), { once: true });
    renew(ttl);
    return true;
}

async function waitForReady<T extends { playbackStatus?: string }>(initial: T, read: () => Promise<T>, signal: AbortSignal) {
    let resource = initial;
    for (let attempt = 0; resource.playbackStatus === "processing"; attempt += 1) {
        if (attempt >= 120) throw new Error("视频预览仍在准备中，请稍后重新打开");
        await waitForPlaybackPoll(signal);
        resource = await read();
    }
    return resource.playbackStatus === "ready";
}

export async function resolveTeamLibraryVideo(token: string, id: string, signal: AbortSignal, compatible = false) {
    if (!token.trim() || !id || /^(?:\.{1,2})$|[\\/]/.test(id)) throw new Error("请重新打开团队视频");
    const direct = browserPlaybackUrl(id, true);
    if (!direct || !await grantPlayback(token, id, signal)) {
        const { readTeamMedia } = await import("@/services/api/team-member");
        const blob = await readTeamMedia(token, id, signal);
        const check = () => signal.throwIfAborted();
        check();
        return compatible ? transcodeTeamPlayback(blob, check, signal) : blob;
    }
    if (compatible) {
        const path = "/team/resources/" + encodeURIComponent(id);
        const options = { signal, headers: { Authorization: "Bearer " + token } };
        type Status = { id: string; playbackStatus?: string };
        const checked = (resource: Status) => {
            if (resource?.id !== id) throw new Error("播放回执与素材不匹配");
            return resource;
        };
        const { resource } = await http.post<{ resource: Status }>(path + "/playback", {}, options);
        const ready = await waitForReady(checked(resource), async () => checked(await http.get<Status>(path, options)), signal);
        if (!ready) throw new Error("视频暂时无法播放，可以下载原文件");
    }
    return direct;
}

export async function resolveResourceVideoPlayback(storageKey: string, fallback: string, signal: AbortSignal, needsCompatible = false): Promise<string | ResourcePlayback> {
    signal.throwIfAborted();
    const id = ownedResourceIdFromMediaRef(storageKey, fallback);
    if (id && /^(?:\.{1,2})$|[\\/]/.test(id)) throw new Error("无效的视频资源编号");
    if (id) storageKey = resourceStorageKey(id);
    const team = getTeamCanvasSession();
    if (isTeamCanvasContext() && !team) throw new Error("请重新进入团队");
    const direct = browserPlaybackUrl(id);
    if (team) signal = AbortSignal.any([signal, teamCanvasLifetimeSignal(team)]);
    const nativePlayback = direct && (!team || await grantPlayback(team.auth.session, id, signal));
    if (nativePlayback && !needsCompatible) return direct;
    if (id && team && !nativePlayback) {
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
        if (await waitForReady(resource, () => refreshResource(id, { signal }), signal)) {
            if (nativePlayback) {
                if (team) requireCurrentTeamCanvasSession(team);
                signal.throwIfAborted();
                return direct;
            }
            const playback = await getResourcePlayback(storageKey, { signal });
            if (!playback) throw new Error("视频预览不可用，请重试");
            return playback;
        }
        if (needsCompatible) throw new Error("视频已导入，暂时无法准备预览，请重试。原文件仍可下载。");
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
