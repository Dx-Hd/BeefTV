import { useEffect, useState } from "react";

import { ApiError } from "@/services/api/request";
import { readTeamMedia } from "@/services/api/team-member";

function useTeamMediaPreview(session: string, storageKey: string | undefined, onExpired: () => void) {
    const [url, setUrl] = useState("");
    const [error, setError] = useState("");
    useEffect(() => {
        const controller = new AbortController();
        let objectUrl = "";
        setUrl(""); setError("");
        if (storageKey?.startsWith("resource:")) {
            void readTeamMedia(session, storageKey.slice("resource:".length), controller.signal).then(blob => {
                if (!controller.signal.aborted) { objectUrl = URL.createObjectURL(blob); setUrl(objectUrl); }
            }).catch((cause: unknown) => {
                if (controller.signal.aborted) return;
                if (cause instanceof ApiError && cause.status === 401) onExpired();
                else setError("素材读取失败，请重新打开画布。");
            });
        }
        return () => { controller.abort(); if (objectUrl) URL.revokeObjectURL(objectUrl); };
    }, [session, storageKey, onExpired]);
    return { url, error };
}

export function TeamVideoPreview({ session, storageKey, onExpired }: { session: string; storageKey?: string; onExpired: () => void }) {
    const { url, error } = useTeamMediaPreview(session, storageKey, onExpired);
    if (error) return <p role="alert">{error}</p>;
    return url ? <video controls playsInline aria-label="团队视频" src={url} /> : null;
}

export function TeamAudioPreview({ session, storageKey, onExpired }: { session: string; storageKey?: string; onExpired: () => void }) {
    const { url, error } = useTeamMediaPreview(session, storageKey, onExpired);
    if (error) return <p role="alert">{error}</p>;
    return url ? <audio controls aria-label="团队音频" src={url} /> : null;
}

export function TeamImagePreview({ session, storageKey, onExpired }: { session: string; storageKey?: string; onExpired: () => void }) {
    const { url, error } = useTeamMediaPreview(session, storageKey, onExpired);
    if (error) return <p role="alert">{error}</p>;
    return url ? <img src={url} alt="团队图片" /> : null;
}
