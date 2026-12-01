import { createClientId } from "@/lib/client-id";
import { sanitizeDownloadFileName } from "@/lib/canvas/canvas-media-download";
import type { OwnedMediaSaveResult } from "./desktop-media-save";

/** The embedded asset server writes to the destination chosen in the native dialog. */
export async function streamDesktopVideo(fileName: string, blob: Blob, signal: AbortSignal): Promise<OwnedMediaSaveResult> {
    signal.throwIfAborted();
    const id = createClientId();
    const abort = () => {
        void fetch("/__desktop/cancel-video-save", { method: "POST", headers: { "X-BeefTV-Video-Save": id }, keepalive: true, redirect: "error", credentials: "same-origin" }).catch(() => {});
    };
    signal.addEventListener("abort", abort, { once: true });
    window.addEventListener("pagehide", abort, { once: true });
    try {
        const response = await fetch("/__desktop/save-video", {
            method: "POST",
            body: blob,
            credentials: "same-origin",
            redirect: "error",
            signal,
            headers: {
                "Content-Type": "video/mp4",
                "X-BeefTV-Video-Save": id,
                "X-BeefTV-Video-Name": encodeURIComponent(sanitizeDownloadFileName(fileName, "成片.mp4")),
                "X-BeefTV-Video-Size": String(blob.size),
            },
        });
        signal.throwIfAborted();
        if (!response.ok) throw new Error("成片保存未完成，请检查目标位置并重试");
        const result = await response.json();
        signal.throwIfAborted();
        if (typeof result?.saved !== "boolean") throw new Error("未收到桌面保存结果");
        return result.saved ? "saved" : "cancelled";
    } finally {
        signal.removeEventListener("abort", abort);
        window.removeEventListener("pagehide", abort);
    }
}
