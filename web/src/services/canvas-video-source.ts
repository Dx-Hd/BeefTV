import { resolveResourceVideoPlayback } from "@/services/resource-video-playback";

export type CanvasVideoSource = { url: string; release: () => void };

/** Use the original for browser-compatible files and the existing H.264 copy for HEVC. */
export async function acquireCanvasVideoSource(storageKey?: string, fallback = "", signal?: AbortSignal, needsCompatible = false): Promise<CanvasVideoSource> {
    const lifetime = new AbortController();
    const requestSignal = signal ? AbortSignal.any([signal, lifetime.signal]) : lifetime.signal;
    const resolved = await resolveResourceVideoPlayback(storageKey || "", fallback, requestSignal, needsCompatible);
    requestSignal.throwIfAborted();
    if (typeof resolved === "string") return { url: resolved, release: () => lifetime.abort() };
    const url = URL.createObjectURL(resolved.blob);
    return { url, release: () => { lifetime.abort(); URL.revokeObjectURL(url); } };
}
