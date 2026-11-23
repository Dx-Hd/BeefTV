import { useCallback, useEffect, useMemo, useRef, useSyncExternalStore } from "react";
import { AlertCircle, LoaderCircle, Pause, Play } from "lucide-react";

import type { CanvasTheme } from "@/lib/canvas-theme";
import { useCanvasNodeActions } from "./canvas-node-action-context";
import { getCanvasAudioPlaybackSnapshot, seekCanvasAudio, stopCanvasAudio, subscribeCanvasAudioNode, toggleCanvasAudio } from "@/services/canvas-audio-playback";
import type { CanvasNodeData } from "@/types/canvas";

type CanvasAudioPlayerProps = {
    node: CanvasNodeData;
    theme: CanvasTheme;
};

export function CanvasAudioPlayer({ node, theme }: CanvasAudioPlayerProps) {
    const { updateMetadata } = useCanvasNodeActions();
    const subscribe = useCallback((listener: () => void) => subscribeCanvasAudioNode(node.id, listener), [node.id]);
    const getSnapshot = useCallback(() => getCanvasAudioPlaybackSnapshot(node.id), [node.id]);
    const snapshot = useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
    const source = useMemo(
        () => ({
            nodeId: node.id,
            content: node.metadata?.content || "",
            storageKey: node.metadata?.storageKey,
            mimeType: node.metadata?.mimeType,
            durationMs: node.metadata?.durationMs,
        }),
        [node.id, node.metadata?.content, node.metadata?.durationMs, node.metadata?.mimeType, node.metadata?.storageKey],
    );
    const waveform = useMemo(() => createStableWaveform(node.id), [node.id]);
    const syncedDurationRef = useRef(0);
    const durationMs = snapshot.durationMs || node.metadata?.durationMs || 0;
    const progress = durationMs > 0 ? Math.min(1, Math.max(0, snapshot.currentTimeMs / durationMs)) : 0;

    useEffect(() => {
        if (!updateMetadata || !snapshot.durationMs || snapshot.durationMs === node.metadata?.durationMs || syncedDurationRef.current === snapshot.durationMs) return;
        syncedDurationRef.current = snapshot.durationMs;
        updateMetadata(node.id, { durationMs: snapshot.durationMs });
    }, [node.id, node.metadata?.durationMs, snapshot.durationMs, updateMetadata]);

    useEffect(() => () => stopCanvasAudio(node.id), [node.id]);

    const stopCanvasEvent = (event: React.SyntheticEvent) => event.stopPropagation();
    const togglePlayback = () => {
        void toggleCanvasAudio(source);
    };
    const seek = (event: React.ChangeEvent<HTMLInputElement>) => {
        seekCanvasAudio(node.id, Number(event.target.value), source);
    };
    const label = node.title || "音频";
    const isPlaying = snapshot.phase === "playing";
    const isLoading = snapshot.phase === "loading";
    const isError = snapshot.phase === "error";

    return (
        <div role="group" aria-label={`${label}播放控件`} className="flex h-full w-full min-w-0 flex-col gap-2 p-3" style={{ color: theme.node.text }}>
            <div className="relative min-h-8 flex-1 overflow-hidden rounded-[10px] focus-within:outline focus-within:outline-2 focus-within:outline-offset-2" style={{ background: `color-mix(in srgb, ${theme.node.text} 6%, ${theme.node.fill})`, outlineColor: theme.node.activeStroke }}>
                <div className="absolute inset-x-3 inset-y-1">
                    <div className="flex h-full min-w-0 items-center gap-[2px] overflow-hidden" aria-hidden="true">
                        {waveform.map((height, index) => (
                            <span
                                key={`${node.id}-${index}`}
                                className="min-w-0 flex-1 rounded-full"
                                style={{ height: `${Math.max(3, Math.round(height * 28))}px`, background: theme.node.muted, opacity: index / waveform.length < progress ? 0.9 : 0.55 }}
                            />
                        ))}
                    </div>
                    <div className="pointer-events-none absolute inset-y-0 w-0.5 -translate-x-1/2" style={{ left: `${progress * 100}%`, background: "var(--status-error)" }} aria-hidden="true" />
                    <input
                        type="range"
                        min={0}
                        max={Math.max(1, durationMs)}
                        step={1}
                        value={Math.min(Math.max(0, snapshot.currentTimeMs), Math.max(1, durationMs))}
                        aria-label={`${label}播放进度`}
                        aria-valuetext={`${formatAudioTime(snapshot.currentTimeMs, true)} / ${durationMs ? formatAudioTime(durationMs, true) : "--:--"}`}
                        className="absolute inset-0 h-full w-full cursor-pointer opacity-0 disabled:cursor-not-allowed"
                        disabled={!durationMs || isError}
                        onPointerDown={stopCanvasEvent}
                        onMouseDown={stopCanvasEvent}
                        onClick={stopCanvasEvent}
                        onWheel={stopCanvasEvent}
                        onChange={seek}
                    />
                </div>
            </div>
            <div className="grid h-7 shrink-0 grid-cols-3 items-center text-xs tabular-nums" style={{ color: theme.node.muted }}>
                <span>{formatAudioTime(snapshot.currentTimeMs, true)}</span>
                <button
                    type="button"
                    aria-label={isPlaying ? `暂停${label}` : `播放${label}`}
                    className="grid size-8 place-self-center place-items-center rounded-full transition-colors hover:bg-white/10 focus-visible:outline focus-visible:outline-2 disabled:cursor-not-allowed disabled:opacity-45"
                    style={{ color: theme.node.text, outlineColor: theme.node.activeStroke }}
                    disabled={isLoading || (!source.content && !source.storageKey)}
                    onPointerDown={stopCanvasEvent}
                    onMouseDown={stopCanvasEvent}
                    onClick={(event) => {
                        event.stopPropagation();
                        togglePlayback();
                    }}
                >
                    {isLoading ? <LoaderCircle className="size-4 animate-spin" aria-hidden="true" /> : isPlaying ? <Pause className="size-4 fill-current" aria-hidden="true" /> : <Play className="ml-0.5 size-4 fill-current" aria-hidden="true" />}
                </button>
                <span className="text-right">{durationMs ? formatAudioTime(durationMs, true) : "--:--"}</span>
            </div>
            {isError ? (
                <div role="status" className="flex min-w-0 items-center gap-1.5 text-xs" style={{ color: theme.accent.danger || theme.node.muted }}>
                    <AlertCircle className="size-3.5 shrink-0" aria-hidden="true" />
                    <span>{snapshot.error || "音频播放失败"}</span>
                </div>
            ) : null}
        </div>
    );
}

function createStableWaveform(nodeId: string) {
    let seed = 2166136261;
    for (let index = 0; index < nodeId.length; index += 1) {
        seed ^= nodeId.charCodeAt(index);
        seed = Math.imul(seed, 16777619);
    }
    return Array.from({ length: 60 }, (_, index) => {
        seed = Math.imul(seed ^ index, 16777619);
        const normalized = ((seed >>> 0) % 100) / 100;
        return 0.1 + normalized * 0.7;
    });
}

export function formatAudioTime(timeMs: number, padMinutes = false) {
    const totalSeconds = Math.max(0, Math.floor(timeMs / 1000));
    const minutes = Math.floor(totalSeconds / 60);
    const seconds = totalSeconds % 60;
    return `${padMinutes ? String(minutes).padStart(2, "0") : minutes}:${seconds.toString().padStart(2, "0")}`;
}
