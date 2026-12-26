import { useEffect, useRef } from "react";

import { useNearViewport } from "./use-near-viewport";

// 画风库包含多张大图，给画风保存、任务轮询和画布同步保留连接。
const pending = new Set<() => void>();
let loading = 0;

function startWaitingCovers() {
    for (const start of pending) {
        if (loading >= 2) break;
        pending.delete(start);
        start();
    }
}

export function StyleCoverImage({ src, title }: { src: string; title: string }) {
    const ref = useRef<HTMLImageElement>(null);
    const visible = useNearViewport(ref);
    useEffect(() => {
        const image = ref.current;
        if (!visible || !image || !src) return;
        let active = false;
        const finish = () => {
            if (!active) return;
            active = false;
            loading -= 1;
            image.removeEventListener("load", finish);
            image.removeEventListener("error", finish);
            queueMicrotask(startWaitingCovers);
        };
        const start = () => {
            active = true;
            loading += 1;
            image.addEventListener("load", finish);
            image.addEventListener("error", finish);
            image.src = src;
        };
        pending.add(start);
        startWaitingCovers();
        return () => {
            pending.delete(start);
            finish();
            image.removeAttribute("src");
        };
    }, [src, visible]);
    return <img ref={ref} fetchPriority="low" decoding="async" width="640" height="360" alt={`${title}画风示意`} className="h-full w-full object-cover transition-transform" />;
}
