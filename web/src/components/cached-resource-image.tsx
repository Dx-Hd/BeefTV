import { useEffect, useRef, useState, type ImgHTMLAttributes, type ReactNode } from "react";

import { ownedResourceIdFromMediaRef, resourceIdFromStorageKey, resourceStorageKey, safeResourcePreviewFallback } from "@/services/api/resources";
import { cacheResourceObjectUrl } from "@/services/resource-blob-cache";
import { mediaRevision, readResourceThumbnail } from "@/services/resource-thumbnail";
import { resolveImageUrl } from "@/services/image-storage";
import { resolveMediaUrl } from "@/services/file-storage";
import { getTeamCanvasSession, isTeamCanvasContext, type TeamCanvasSession } from "@/services/team-canvas-session";

type CachedResourceImageProps = Omit<ImgHTMLAttributes<HTMLImageElement>, "src"> & {
    storageKey?: string;
    src?: string;
    fallback?: ReactNode;
    loadingFallback?: ReactNode;
    eager?: boolean;
    flattenShell?: boolean;
    thumbnail?: boolean;
    version?: string;
    onThumbnailError?: () => void;
};

export function CanvasResourceImage({ storageKey, src = "", fallback, loadingFallback, eager, ...props }: Omit<CachedResourceImageProps, "flattenShell">) {
    if (!props.thumbnail && !isTeamCanvasContext()) return <img {...props} src={src} />;
    return <CachedResourceImage {...props} src={src} storageKey={storageKey} fallback={fallback} loadingFallback={loadingFallback} eager={eager} flattenShell />;
}

export function useTeamCanvasMediaUrl(storageKey?: string, fallback = "") {
    const teamContext = isTeamCanvasContext();
    const session = getTeamCanvasSession();
    const [resolved, setResolved] = useState<{ session: TeamCanvasSession; storageKey?: string; fallback: string; url: string }>();
    useEffect(() => {
        if (!teamContext || !session || (!storageKey && !fallback)) return;
        let cancelled = false;
        void resolveMediaUrl(storageKey, fallback).then((url) => {
            if (!cancelled) setResolved({ session, storageKey, fallback, url });
        }).catch(() => {
            if (!cancelled) setResolved({ session, storageKey, fallback, url: "" });
        });
        return () => { cancelled = true; };
    }, [fallback, session, storageKey, teamContext]);
    if (!teamContext) return fallback;
    return session && resolved?.session === session && resolved.storageKey === storageKey && resolved.fallback === fallback ? resolved.url : "";
}

/** Keep the thumbnail visible while an explicitly opened zoom view loads the original. */
export function useExpandedResourceImage(preview?: string, storageKey?: string) {
    const session = getTeamCanvasSession();
    const [original, setOriginal] = useState<{ session?: TeamCanvasSession; storageKey: string; url: string }>();
    useEffect(() => {
        if (!preview || !storageKey || !resourceIdFromStorageKey(storageKey)) return;
        let active = true;
        void cacheResourceObjectUrl(storageKey, false, true).then((url) => {
            if (active && url) setOriginal({ session, storageKey, url });
        }).catch(() => { /* A failed optional upgrade keeps the usable preview. */ });
        return () => { active = false; };
    }, [preview, session, storageKey]);
    return preview && original && original.session === session && original.storageKey === storageKey ? original.url : preview;
}

/**
 * 资源图片优先读取按用户隔离的本地 Blob 缓存，避免刷新后再次从对象存储下载。
 * 任意本地图片 storageKey 都会自动从 LocalForage 恢复有效的 Object URL。
 */
export function CachedResourceImage({ storageKey, src = "", fallback = null, loadingFallback = fallback, eager = false, flattenShell = false, onError, thumbnail, version, onThumbnailError, ...props }: CachedResourceImageProps) {
    const teamContext = isTeamCanvasContext();
    const teamSession = getTeamCanvasSession();
    const legacyId = (teamContext || thumbnail) && !storageKey ? ownedResourceIdFromMediaRef(undefined, src) : "";
    const effectiveKey = storageKey || (legacyId ? resourceStorageKey(legacyId) : undefined);
    const remoteResource = Boolean(resourceIdFromStorageKey(effectiveKey));
    const localImageResource = Boolean(effectiveKey && !remoteResource);
    const storageBackedImage = remoteResource || localImageResource;
    version = mediaRevision(src) || version;
    const safeSrc = safeResourcePreviewFallback(src);
    const targetRef = useRef<HTMLSpanElement>(null);
    const [nearViewport, setNearViewport] = useState(eager || !remoteResource);
    const sourceKey = thumbnail && remoteResource ? JSON.stringify([effectiveKey, version]) : effectiveKey;
    const [cached, setCached] = useState(() => ({ src: storageBackedImage ? "" : safeSrc, session: teamSession, sourceKey }));
    const cachedSrc = cached.session === teamSession && cached.sourceKey === sourceKey ? cached.src : "";
    const setCachedSrc = (url: string) => setCached({ src: url, session: teamSession, sourceKey });
    const notifyFailure = useRef(onThumbnailError);
    notifyFailure.current = onThumbnailError;
    const [cacheFailed, setCacheFailed] = useState(false);

    useEffect(() => {
        if (!remoteResource || eager) {
            setNearViewport(true);
            return;
        }
        const image = targetRef.current;
        if (!image || typeof IntersectionObserver === "undefined") {
            setNearViewport(true);
            return;
        }
        let zoomWaitTimer: ReturnType<typeof setTimeout> | null = null;
        const observer = new IntersectionObserver(
            (entries) => {
                if (!entries.some((entry) => entry.isIntersecting)) return;
                if (image.closest('[data-canvas-viewport-zooming="true"]')) {
                    if (!zoomWaitTimer) {
                        const retryWhenZoomIdle = () => {
                            zoomWaitTimer = null;
                            if (!image.isConnected) return;
                            if (image.closest('[data-canvas-viewport-zooming="true"]')) {
                                zoomWaitTimer = setTimeout(retryWhenZoomIdle, 80);
                                return;
                            }
                            observer.unobserve(image);
                            observer.observe(image);
                        };
                        zoomWaitTimer = setTimeout(retryWhenZoomIdle, 80);
                    }
                    return;
                }
                setNearViewport(true);
                observer.disconnect();
            },
            { rootMargin: "240px" },
        );
        observer.observe(image);
        return () => {
            if (zoomWaitTimer) clearTimeout(zoomWaitTimer);
            observer.disconnect();
        };
    }, [eager, remoteResource]);

    useEffect(() => {
        let cancelled = false;
        setCacheFailed(false);

        if (remoteResource && effectiveKey) {
            if (!nearViewport) {
                setCachedSrc("");
                return () => {
                    cancelled = true;
                };
            }
            setCachedSrc("");
            if (thumbnail) {
                const controller = new AbortController();
                let objectUrl = "";
                void readResourceThumbnail(resourceIdFromStorageKey(effectiveKey), version, controller.signal).then((blob) => {
                    if (controller.signal.aborted) return;
                    objectUrl = URL.createObjectURL(blob);
                    setCachedSrc(objectUrl);
                }).catch(() => {
                    if (controller.signal.aborted) return;
                    setCacheFailed(true);
                    notifyFailure.current?.();
                });
                return () => {
                    controller.abort();
                    if (objectUrl) URL.revokeObjectURL(objectUrl);
                };
            }
            const resolve = cacheResourceObjectUrl(effectiveKey);
            void resolve
                .then((url) => {
                    if (!cancelled) {
                        const fallbackUrl = safeResourcePreviewFallback(src);
                        setCachedSrc(url || fallbackUrl);
                        setCacheFailed(!url && !fallbackUrl);
                    }
                })
                .catch(() => {
                    if (!cancelled) {
                        const fallbackUrl = safeResourcePreviewFallback(src);
                        setCacheFailed(!fallbackUrl);
                        setCachedSrc(fallbackUrl);
                    }
                });
            return () => {
                cancelled = true;
            };
        }

        if (localImageResource && effectiveKey) {
            void resolveImageUrl(effectiveKey, safeSrc)
                .then((url) => {
                    if (!cancelled) setCachedSrc(url || safeResourcePreviewFallback(src));
                })
                .catch(() => {
                    if (!cancelled) setCachedSrc(safeResourcePreviewFallback(src));
                });
            return () => {
                cancelled = true;
            };
        }

        setCachedSrc(safeSrc);
        return () => {
            cancelled = true;
        };
    }, [effectiveKey, localImageResource, nearViewport, remoteResource, safeSrc, src, teamSession, thumbnail, version]);

    const handleImgError = (e: React.SyntheticEvent<HTMLImageElement, Event>) => {
        if (localImageResource && effectiveKey && cachedSrc.startsWith("blob:")) {
            void resolveImageUrl(effectiveKey)
                .then((url) => {
                    if (url && url !== cachedSrc) {
                        setCachedSrc(url);
                        return;
                    }
                    setCacheFailed(true);
                    onError?.(e);
                })
                .catch(() => {
                    setCacheFailed(true);
                    onError?.(e);
                });
            return;
        }
        setCacheFailed(true);
        onError?.(e);
    };

    const displayedSrc = safeResourcePreviewFallback(cachedSrc);
    if (!storageBackedImage) {
        if ((cacheFailed && fallback) || (teamContext && !displayedSrc)) return <>{fallback}</>;
        return <img {...props} src={displayedSrc} onError={handleImgError} />;
    }
    return (
        <span ref={targetRef} className="cached-resource-image-shell" style={flattenShell && nearViewport ? { display: "contents" } : undefined}>
            {displayedSrc && !cacheFailed ? <img {...props} src={displayedSrc} onError={handleImgError} /> : cacheFailed ? fallback : loadingFallback}
        </span>
    );
}
