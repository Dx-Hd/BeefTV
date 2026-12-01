import { Button, Select } from "antd";
import { useEffect, useRef, useState, type RefObject } from "react";
import { useResourceVideoPlayback } from "@/hooks/use-resource-video-playback";
import type { CanvasNodeData } from "@/types/canvas";

type Pair = [CanvasNodeData, CanvasNodeData];
const label = (node: CanvasNodeData) => [node.metadata?.versionLabel, node.title].filter(Boolean).join(" · ") || "未命名视频";

export function CanvasVideoVersionCompare({ videos, onSetPrimary, onFocus }: { videos: CanvasNodeData[]; onSetPrimary(id: string): void; onFocus(id: string): void }) {
    const [picks, setPicks] = useState<string[]>([]);
    const left = videos.find((node) => node.id === picks[0]) ?? videos[0];
    const right = videos.find((node) => node.id === picks[1] && node.id !== left.id) ?? videos.find((node) => node.id !== left.id)!;
    const pair: Pair = [left, right];
    return (
        <section aria-label="同步对比视频">
            <div className="grid grid-cols-2 gap-3">
                {pair.map((node, index) => (
                    <div className="min-w-0" key={index}>
                        <Select
                            className="w-full"
                            aria-label={index === 0 ? "左侧版本" : "右侧版本"}
                            value={node.id}
                            options={videos.map((video) => ({ value: video.id, label: label(video) }))}
                            onChange={(id) => {
                                const other = pair[1 - index];
                                const otherId = id === other.id ? node.id : other.id;
                                setPicks(index === 0 ? [id, otherId] : [otherId, id]);
                            }}
                        />
                    </div>
                ))}
            </div>
            <PlaybackPair key={JSON.stringify(pair.map((node) => [node.id, node.metadata?.storageKey, node.metadata?.content]))} pair={pair} />
            <div className="grid grid-cols-2 gap-3">
                {pair.map((node) => (
                    <div key={node.id} className="flex flex-wrap items-center gap-2">
                        <Button size="small" onClick={() => onFocus(node.id)}>
                            定位节点
                        </Button>
                        <Button size="small" disabled={node.metadata?.versionPrimary} onClick={() => onSetPrimary(node.id)}>
                            {node.metadata?.versionPrimary ? "当前主版本" : "设为主版本"}
                        </Button>
                        <span className="text-xs">
                            {node.metadata?.model} {node.metadata?.size}
                        </span>
                        {node.metadata?.composerContent || node.metadata?.prompt ? (
                            <details className="w-full text-xs">
                                <summary>提示词</summary>
                                {node.metadata.composerContent || node.metadata.prompt}
                            </details>
                        ) : null}
                    </div>
                ))}
            </div>
        </section>
    );
}

function ComparisonVideo({ node, element, onReady, onProgress, onBuffer, onStop, onEnd }: { node: CanvasNodeData; element: RefObject<HTMLVideoElement | null>; onReady(): void; onProgress?(): void; onBuffer(): void; onStop(): void; onEnd(): void }) {
    const source = useResourceVideoPlayback(node.metadata?.storageKey || "", node.metadata?.content || "");
    return (
        <div className="grid h-52 place-items-center bg-black text-white">
            {source.error ? (
                <Button size="small" onClick={source.retry}>
                    重新加载视频
                </Button>
            ) : source.url ? (
                <video
                    ref={element}
                    aria-label={label(node)}
                    className="h-full w-full object-contain"
                    src={source.url}
                    preload="auto"
                    muted
                    playsInline
                    onLoadedMetadata={onReady}
                    onCanPlay={onReady}
                    onSeeked={onReady}
                    onTimeUpdate={onProgress}
                    onEnded={onEnd}
                    onWaiting={onBuffer}
                    onError={() => {
                        onStop();
                        if (!source.requestCompatible()) source.fail();
                    }}
                />
            ) : (
                <span role="status">正在读取视频…</span>
            )}
        </div>
    );
}

function PlaybackPair({ pair }: { pair: Pair }) {
    const left = useRef<HTMLVideoElement>(null),
        right = useRef<HTMLVideoElement>(null);
    const [limit, setLimit] = useState(0);
    const [position, setPosition] = useState(0);
    const [playing, setPlaying] = useState(false);
    const [notice, setNotice] = useState("");
    const operation = useRef(0);
    const wantsPlay = useRef(false);
    const pause = () => {
        operation.current++;
        wantsPlay.current = false;
        left.current?.pause();
        right.current?.pause();
        setPlaying(false);
    };
    useEffect(() => {
        return () => {
            operation.current++;
            wantsPlay.current = false;
        };
    }, []);
    const seek = (value: number) => {
        pause();
        const time = Math.min(limit, Math.max(0, value));
        if (left.current) left.current.currentTime = time;
        if (right.current) right.current.currentTime = time;
        setPosition(time);
        setNotice("");
    };
    const finish = () => {
        seek(limit);
        setNotice("已到两版共同播放区间的末尾");
    };
    const resume = () => {
        const a = left.current,
            b = right.current;
        if (!wantsPlay.current || !a || !b || a.seeking || b.seeking || a.readyState < 2 || b.readyState < 2) return;
        const attempt = operation.current;
        setNotice("");
        void Promise.all([a, b].map((video) => (video.paused ? video.play() : undefined))).catch((cause: unknown) => {
            if (attempt !== operation.current || (cause instanceof DOMException && cause.name === "AbortError")) return;
            pause();
            setNotice("播放未能开始，请重试");
        });
    };
    const buffer = () => {
        if (!wantsPlay.current) return;
        left.current?.pause();
        right.current?.pause();
        setNotice("正在缓冲…");
    };
    const toggle = () => {
        if (wantsPlay.current) {
            pause();
            return;
        }
        if (!left.current || !right.current || !limit) return;
        if (position >= limit) seek(0);
        wantsPlay.current = true;
        setPlaying(true);
        resume();
    };
    const ready = () => {
        const seconds = Math.min(left.current?.duration ?? 0, right.current?.duration ?? 0);
        setLimit(Number.isFinite(seconds) ? seconds : 0);
        resume();
    };
    const progress = () => {
        if (!left.current || !right.current || !limit || left.current.paused) return;
        const time = left.current.currentTime;
        if (time >= limit) {
            finish();
            return;
        }
        if (Math.abs(right.current.currentTime - time) > 0.09) right.current.currentTime = time;
        setPosition(time);
    };
    return (
        <>
            <div className="mt-2 grid grid-cols-2 gap-3">
                <ComparisonVideo node={pair[0]} element={left} onReady={ready} onProgress={progress} onBuffer={buffer} onStop={pause} onEnd={finish} />
                <ComparisonVideo node={pair[1]} element={right} onReady={ready} onBuffer={buffer} onStop={pause} onEnd={finish} />
            </div>
            <div className="my-3 flex flex-wrap items-center gap-3">
                <Button disabled={!limit} onClick={() => void toggle()}>
                    {playing ? "同步暂停" : "同步播放"}
                </Button>
                <input className="min-w-0 flex-1" aria-label="同步播放位置" type="range" min={0} max={limit || 0} step={0.01} value={position} disabled={!limit} onChange={(event) => seek(Number(event.currentTarget.value))} />
                <span className="tabular-nums">
                    {position.toFixed(2)} / {limit.toFixed(2)} 秒
                </span>
                {notice && <span role="status">{notice}</span>}
            </div>
        </>
    );
}
