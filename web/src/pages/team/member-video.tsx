import { useEffect, useMemo, useState } from "react";
import { Play } from "lucide-react";

import { ApiError } from "@/services/api/request";
import { readTeamMedia } from "@/services/api/team-member";
import { readTeamLibraryThumbnail } from "@/services/resource-thumbnail";
import { resolveTeamLibraryVideo } from "@/services/resource-video-playback";
import { useCanvasCoverVisible } from "@/components/canvas/use-canvas-cover-visible";

type MediaProps = { session: string; storageKey?: string; onExpired: () => void; version?: string };
type Variant = "file" | "thumbnail" | "video" | "compatible";

function useTeamMediaPreview(session: string, storageKey: string | undefined, onExpired: () => void, variant: Variant = "file", version?: string) {
    const target = useMemo(() => ({ session, storageKey, variant, version }), [session, storageKey, variant, version]);
    const [result, setResult] = useState<{ target: typeof target; url: string; error: string }>();
    useEffect(() => {
        const controller = new AbortController();
        let objectUrl = "";
        if (storageKey?.startsWith("resource:")) {
            const id = storageKey.slice("resource:".length);
            const load = variant === "video" || variant === "compatible"
                ? resolveTeamLibraryVideo(session, id, controller.signal, variant === "compatible")
                : variant === "thumbnail"
                    ? readTeamLibraryThumbnail(session, id, version, controller.signal)
                    : readTeamMedia(session, id, controller.signal);
            void load.then((value) => {
                if (controller.signal.aborted) return;
                if (typeof value !== "string") objectUrl = URL.createObjectURL(value);
                setResult({ target, url: typeof value === "string" ? value : objectUrl, error: "" });
            }).catch((cause: unknown) => {
                if (controller.signal.aborted) return;
                controller.abort();
                if (cause instanceof ApiError && cause.status === 401) onExpired();
                else setResult({ target, url: "", error: "素材读取失败，请重新打开画布。" });
            });
        }
        return () => { controller.abort(); if (objectUrl) URL.revokeObjectURL(objectUrl); };
    }, [target, session, storageKey, variant, version, onExpired]);
    return result?.target === target ? result : { url: "", error: "" };
}

export function TeamVideoPreview({ session, storageKey, onExpired, version, open = false }: MediaProps & { open?: boolean }) {
    const cover = useCanvasCoverVisible();
    const [selection, setSelection] = useState<{ target?: string; compatible: boolean; failed?: boolean }>();
    const selected = selection?.target === storageKey ? selection : undefined;
    const playing = open || Boolean(selected);
    const variant = playing ? selected?.compatible ? "compatible" : "video" : "thumbnail";
    const { url, error } = useTeamMediaPreview(session, playing || cover.visible ? storageKey : undefined, onExpired, variant, version);
    if (!playing) return <div ref={cover.ref} className="size-full">
        <button type="button" className="relative size-full" aria-label="播放团队视频" onClick={() => setSelection({ target: storageKey, compatible: false })}>
            {url ? <img src={url} alt="团队视频封面" /> : null}
            <span className="absolute inset-0 grid place-items-center"><Play aria-hidden="true" /></span>
        </button>
    </div>;
    if (error || selected?.failed) return <p role="alert">{error || "无法播放当前视频，可下载原文件查看。"}</p>;
    return url ? <video controls playsInline autoPlay={!open} preload="metadata" aria-label="团队视频" src={url}
        onError={() => setSelection({ target: storageKey, compatible: true, failed: Boolean(selected?.compatible) })} /> : null;
}

export function TeamAudioPreview({ session, storageKey, onExpired }: { session: string; storageKey?: string; onExpired: () => void }) {
    const { url, error } = useTeamMediaPreview(session, storageKey, onExpired);
    if (error) return <p role="alert">{error}</p>;
    return url ? <audio controls aria-label="团队音频" src={url} /> : null;
}

export function TeamImagePreview({ session, storageKey, onExpired, version, thumbnail }: MediaProps & { thumbnail?: boolean }) {
    const cover = useCanvasCoverVisible();
    const { url, error } = useTeamMediaPreview(session, !thumbnail || cover.visible ? storageKey : undefined, onExpired, thumbnail ? "thumbnail" : "file", version);
    if (thumbnail && !cover.visible) return <div ref={cover.ref} className="size-full" />;
    if (error) return <p role="alert">{error}</p>;
    return url ? <img src={url} alt="团队图片" /> : null;
}
