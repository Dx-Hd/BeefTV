import { useEffect, useRef, useState, type ReactNode } from "react";

import { CachedResourceImage } from "@/components/cached-resource-image";
import { useResourceVideoPlayback } from "@/hooks/use-resource-video-playback";
import { ownedResourceIdFromMediaRef, resourceStorageKey } from "@/services/api/resources";
import type { Asset } from "@/stores/use-asset-store";

type AssetMediaPreviewProps = {
    asset?: Asset | null;
    alt: string;
    className?: string;
    fallback?: ReactNode;
    hoverPlayDelayMs?: number;
    fullResolution?: boolean;
};

export function AssetMediaPreview({ asset, alt, className = "", fallback = null, hoverPlayDelayMs, fullResolution }: AssetMediaPreviewProps) {
    if (!asset) return fallback;
    if (asset.kind === "video") {
        return <VideoThumbnail key={JSON.stringify([asset.id, asset.data.storageKey, asset.updatedAt])}
            storageKey={asset.data.storageKey} url={asset.data.url} cover={asset.coverUrl} version={asset.updatedAt}
            alt={alt} className={className} fallback={fallback} hoverPlayDelayMs={hoverPlayDelayMs} />;
    }

    const storageKey = asset.kind === "image" ? asset.data.storageKey : undefined;
    const imageUrl = asset.coverUrl || (asset.kind === "image" ? asset.data.dataUrl : "");
    if (!imageUrl && !storageKey) return fallback;
    return <CachedResourceImage thumbnail={!fullResolution} version={asset.updatedAt} storageKey={storageKey} src={imageUrl}
        alt={alt} loading="lazy" decoding="async" className={className} fallback={fallback} />;
}

type VideoThumbnailProps = Omit<AssetMediaPreviewProps, "asset" | "fullResolution"> & {
    storageKey?: string; url: string; version?: string; cover?: string; coverKey?: string;
};

export function VideoThumbnail({ storageKey, url, version, cover, coverKey, alt, className, fallback, hoverPlayDelayMs }: VideoThumbnailProps) {
    const timer = useRef<number | undefined>(undefined);
    const [hover, setHover] = useState(false);
    const id = ownedResourceIdFromMediaRef(storageKey, url);
    const key = id ? resourceStorageKey(id) : storageKey;
    const poster = cover && cover !== url ? cover : "";
    const localStill = !id && !poster && !coverKey && Boolean(key || /^(blob:|data:video\/)/i.test(url));
    const playback = useResourceVideoPlayback(key || "", url, hover || localStill);
    const cancel = () => window.clearTimeout(timer.current);
    useEffect(() => cancel, []);
    return (
        <span className="cached-resource-image-shell"
            onMouseEnter={() => {
                if (hoverPlayDelayMs === undefined) return;
                cancel();
                timer.current = window.setTimeout(() => setHover(true), hoverPlayDelayMs);
            }}
            onMouseLeave={() => { cancel(); setHover(false); }}
        >
            {playback.url && !playback.error ? (
                <video key={String(hover)} src={playback.url} aria-label={alt} muted playsInline autoPlay={hover} preload="metadata" className={className}
                    onError={() => { if (!playback.requestCompatible()) playback.fail(); }}
                    onLoadedMetadata={({ currentTarget }) => {
                        if (!hover && localStill && currentTarget.duration > 0) currentTarget.currentTime = Math.min(0.001, currentTarget.duration);
                    }}
                />
            ) : id || poster || coverKey ? (
                <CachedResourceImage thumbnail version={version} storageKey={id ? key : coverKey} src={poster} alt={alt}
                    loading="lazy" decoding="async" className={className} flattenShell fallback={fallback} />
            ) : fallback}
        </span>
    );
}
