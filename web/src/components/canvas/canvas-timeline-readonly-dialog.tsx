import { Alert, Button, Progress, Slider } from "antd";
import { Download } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";

import { AppModal } from "@/components/ui/product/app-modal";
import { canvasThemes } from "@/lib/canvas-theme";
import { buildTimelineFromNodes } from "@/lib/timeline/timeline-build";
import { captureTimelineExportSession, collectCanvasTimelineRenderSources, exportTimelineToMp4, requireTimelineExportSession, saveTimelineExportBlob, teamTimelinePreviewSources } from "@/lib/timeline/timeline-export";
import { getVisibleMediaClips } from "@/lib/timeline/timeline-to-ffmpeg";
import { normalizeTimelineProject } from "@/lib/timeline/timeline-tracks";
import { formatTimelineTime, getTimelineClipTitle } from "@/lib/timeline/timeline-view";
import { useActiveTheme } from "@/stores/canvas/use-canvas-theme-store";
import type { CanvasNodeData } from "@/types/canvas";
import type { TimelineProject } from "@/types/timeline";
import { CanvasTimelinePreview } from "./canvas-timeline-preview";

export function CanvasTimelineReadOnlyDialog({ open, title, nodes, timeline, onClose }: {
    open: boolean;
    title: string;
    nodes: CanvasNodeData[];
    timeline: TimelineProject | null;
    onClose: () => void;
}) {
    const theme = canvasThemes[useActiveTheme()];
    const project = useMemo(() => timeline ? normalizeTimelineProject(timeline) : buildTimelineFromNodes(nodes), [timeline, nodes]);
    const session = captureViewerSession();
    const previewMedia = useMemo(() => teamTimelinePreviewSources(project.clips, nodes), [project.clips, nodes, session]);
    const [playhead, setPlayhead] = useState(0);
    const [playing, setPlaying] = useState(false);
    const [progress, setProgress] = useState<{ percent: number; detail: string } | null>(null);
    const [notice, setNotice] = useState<{ type: "error" | "success"; text: string } | null>(null);
    const controllerRef = useRef<AbortController | null>(null);
    useEffect(() => {
        if (!open) { controllerRef.current?.abort(); setPlaying(false); }
        return () => controllerRef.current?.abort();
    }, [open]);
    const duration = Math.max(1, project.durationMs);
    const canExport = getVisibleMediaClips(project).some((clip) => clip.kind === "video" || clip.kind === "image");
    const close = () => { controllerRef.current?.abort(); onClose(); };
    const exportVideo = async () => {
        if (controllerRef.current) return;
        const controller = new AbortController();
        controllerRef.current = controller;
        setNotice(null);
        try {
            const origin = captureTimelineExportSession();
            if (!origin || origin.auth.member.role !== "viewer" || !origin.auth.member.active) throw new Error("只读时间线需要有效的团队查看成员会话");
            const sources = collectCanvasTimelineRenderSources(project, nodes);
            setProgress({ percent: 0, detail: "准备导出" });
            const blob = await exportTimelineToMp4(project, sources, { signal: controller.signal, onProgress: ({ percent, detail }) => setProgress({ percent, detail }) });
            requireTimelineExportSession(origin, controller.signal);
            if (origin.auth.member.role !== "viewer" || !origin.auth.member.active) throw new Error("团队成员权限已变化，请重新打开画布");
            setProgress({ percent: 100, detail: "正在保存成片" });
            const result = await saveTimelineExportBlob(`${title || "成片"}.mp4`, blob, origin, controller.signal);
            if (result === "saved") setNotice({ type: "success", text: "成片已导出" });
        } catch (error) {
            if (!(error instanceof DOMException && error.name === "AbortError")) setNotice({ type: "error", text: error instanceof Error ? error.message : "导出失败" });
        } finally {
            if (controllerRef.current === controller) controllerRef.current = null;
            setProgress(null);
        }
    };
    return (
        <AppModal open={open} title="时间线（只读）" footer={null} onCancel={close} width={960} destroyOnHidden>
            <div className="flex flex-col gap-3" data-team-readonly-timeline>
                <p>查看团队时间线并下载成片。</p>
                <CanvasTimelinePreview clips={previewMedia.clips} tracks={project.tracks} output={project.output} nodes={previewMedia.nodes} playheadMs={playhead} playing={playing} theme={theme} onTogglePlay={() => setPlaying((value) => !value)} onRequestPause={() => setPlaying(false)} onPlayheadChange={setPlayhead} />
                <div className="flex items-center gap-3">
                    <span>{formatTimelineTime(playhead)}</span>
                    <Slider className="flex-1" min={0} max={duration} value={Math.min(playhead, duration)} onChange={(value) => setPlayhead(value)} ariaLabelForHandle="播放位置" />
                    <span>{formatTimelineTime(duration)}</span>
                </div>
                <div className="max-h-64 overflow-auto" aria-label="时间线轨道">
                    {project.tracks.slice().sort((a, b) => a.order - b.order).map((track) => (
                        <div key={track.id} className="border-t py-2">
                            <strong>{track.label}</strong>{track.visible === false ? "（已隐藏）" : ""}
                            <ul className="ml-4 mt-1 space-y-1">
                                {project.clips.filter((clip) => clip.trackId === track.id).slice().sort((a, b) => a.startMs - b.startMs).map((clip) => <li key={clip.id}>{getTimelineClipTitle(clip, nodes)} · {formatTimelineTime(clip.startMs)}–{formatTimelineTime(clip.startMs + clip.durationMs)}{clip.text ? ` · ${clip.text}` : ""}</li>)}
                            </ul>
                        </div>
                    ))}
                    {!project.clips.length ? <p>时间线暂无片段。</p> : null}
                </div>
                {notice ? <Alert type={notice.type} showIcon title={notice.text} /> : null}
                {progress ? <div role="status"><Progress percent={progress.percent} size="small" /><span>{progress.detail}</span></div> : null}
                <div className="flex justify-end gap-2">
                    {progress ? <Button onClick={() => controllerRef.current?.abort()}>取消导出</Button> : null}
                    <Button onClick={close}>关闭</Button>
                    <Button type="primary" icon={<Download className="size-3.5" />} disabled={!canExport || Boolean(progress)} onClick={() => void exportVideo()}>导出成片</Button>
                </div>
            </div>
        </AppModal>
    );
}

function captureViewerSession() {
    try { return captureTimelineExportSession(); } catch { return undefined; }
}
