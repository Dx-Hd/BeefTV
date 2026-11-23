import { useEffect, useRef, useState } from "react";
import { Button, InputNumber, Segmented, Select } from "antd";
import { Image as ImageIcon, Video } from "lucide-react";

import { createDefaultUpscaleSettings } from "@/lib/canvas/canvas-upscale";
import type { CanvasTheme } from "@/lib/canvas-theme";
import type { UpscaleMode } from "@/services/api/media-upscale";
import { teamUpscaleCapabilities } from "@/services/api/team-upscale";
import { getTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import { CanvasNodeType, type CanvasNodeData } from "@/types/canvas";
import { useCanvasNodeActions } from "../canvas-node-action-context";
import { useUpstreamNodes } from "../canvas-node-graph-context";

const modeLabels: Partial<Record<UpscaleMode, string>> = { precision: "保真增强", generative: "细节重建" };

type Props = {
    node: CanvasNodeData;
    theme: CanvasTheme;
    session: TeamCanvasSession;
    readOnly?: boolean;
    onStart?: (processor: CanvasNodeData, source: CanvasNodeData) => Promise<void>;
    onStartBatch?: (processor: CanvasNodeData, sources: CanvasNodeData[]) => Promise<void>;
};

export function TeamUpscaleNodeContent({ node, theme, session, readOnly = false, onStart, onStartBatch }: Props) {
    const actions = useCanvasNodeActions();
    const upstream = useUpstreamNodes(node.id);
    const inputs = upstream.filter((item, index) => (item.type === CanvasNodeType.Image || item.type === CanvasNodeType.Video) && upstream.findIndex(other => other.id === item.id) === index);
    const [capabilities, setCapabilities] = useState<Awaited<ReturnType<typeof teamUpscaleCapabilities>>>();
    const [notice, setNotice] = useState("");
    const [busy, setBusy] = useState<string>();
    const busyRef = useRef(false);
    const settings = node.metadata?.upscale || createDefaultUpscaleSettings();
    const editable = !readOnly && session.auth.member.active && session.auth.member.role !== "viewer";

    useEffect(() => {
        const controller = new AbortController();
        setCapabilities(undefined);
        setNotice("");
        void teamUpscaleCapabilities(session.auth.session, controller.signal).then(value => {
            if (!controller.signal.aborted && getTeamCanvasSession() === session) setCapabilities(value);
        }).catch((error: unknown) => {
            if (!controller.signal.aborted && getTeamCanvasSession() === session) setNotice(error instanceof Error ? error.message : "无法读取团队超分能力");
        });
        return () => controller.abort();
    }, [session]);

    const patch = (change: Partial<typeof settings>) => actions.updateMetadata?.(node.id, { upscale: { ...settings, channelId: "beeftv", ...change } });
    const imageModes = capabilities?.modes.filter(item => item.mediaType === "image") || [];
    const selected = imageModes.find(item => item.mode === settings.image.mode) || imageModes[0];
    const videoModes = capabilities?.videoAvailable ? capabilities.modes.filter(item => item.mediaType === "video") : [];
    const videoSettings = settings.video || createDefaultUpscaleSettings().video;
    const selectedVideo = videoModes.find(item => item.mode === videoSettings.mode) || videoModes[0];
    const start = async (source: CanvasNodeData) => {
        if (!editable || !onStart || busyRef.current || getTeamCanvasSession() !== session) return;
        busyRef.current = true;
        setBusy(source.id);
        setNotice("");
        try { await onStart(node, source); }
        catch (error) { if (getTeamCanvasSession() === session) setNotice(error instanceof Error ? error.message : "超分状态未确认，请核对原操作"); }
        finally { busyRef.current = false; if (getTeamCanvasSession() === session) setBusy(undefined); }
    };
    const startBatch = async () => {
        if (!editable || !onStartBatch || busyRef.current || getTeamCanvasSession() !== session) return;
        if (!capabilities?.videoAvailable && inputs.some(source => source.type === CanvasNodeType.Video)) {
            setNotice("批量超分暂不支持视频，请先断开视频素材后重试。");
            return;
        }
        busyRef.current = true;
        setBusy("batch");
        setNotice("");
        try { await onStartBatch(node, inputs); }
        catch (error) { if (getTeamCanvasSession() === session) setNotice(error instanceof Error ? error.message : "批量超分状态未确认，请核对原操作"); }
        finally { busyRef.current = false; if (getTeamCanvasSession() === session) setBusy(undefined); }
    };
    return <div className="relative flex h-full w-full min-h-0 min-w-0 flex-col gap-3 p-3 text-[var(--fs-tiny)]" style={{ color: theme.node.text }}>
        <div className="thin-scrollbar min-h-0 flex-1 space-y-2 overflow-y-auto" data-canvas-no-drag data-canvas-no-zoom>
            {!inputs.length ? <p style={{ color: theme.node.muted }}>连接图片或视频后，在此选择素材。</p> : inputs.map(source => <div key={source.id} className="flex min-w-0 items-center gap-2">
                {source.type === CanvasNodeType.Image ? <ImageIcon className="size-4 shrink-0" /> : <Video className="size-4 shrink-0" />}
                <span className="min-w-0 flex-1 truncate" title={source.title}>{source.title || "未命名素材"}</span>
                {editable ? <Button size="small" loading={busy === source.id} disabled={!onStart || !capabilities || Boolean(busy) || (source.type === CanvasNodeType.Video && !capabilities.videoAvailable)} onClick={() => void start(source)}>{source.type === CanvasNodeType.Video && !capabilities?.videoAvailable ? "暂不可用" : "超分"}</Button> : null}
            </div>)}
        </div>
        <div className="absolute inset-x-0 top-full z-20 mt-3 w-full space-y-4 rounded-[var(--r-lg)] border p-4 text-[var(--fs-tiny)] shadow-lg" style={{ background: theme.node.panel, borderColor: theme.node.edge }} data-canvas-no-drag data-canvas-no-zoom onPointerDown={event => event.stopPropagation()} onWheel={event => event.stopPropagation()}>
            <div className="flex items-center justify-between gap-3"><span>超分倍率</span><InputNumber aria-label="团队超分倍率" disabled={!editable || Boolean(busy)} min={1} max={4} step={1} precision={0} value={settings.scale} onChange={value => patch({ scale: value || 2 })} /></div>
            <Segmented block aria-label="团队图片超分模式" disabled={!editable || !selected || Boolean(busy)} value={selected?.mode || settings.image.mode} options={imageModes.map(item => ({ label: modeLabels[item.mode] || item.mode, value: item.mode }))} onChange={mode => { const next = imageModes.find(item => item.mode === mode); if (next) patch({ image: { ...settings.image, mode: next.mode, model: next.models[0], outputFormat: next.outputFormats[0] } }); }} />
            {selected ? <Select aria-label="团队图片输出格式" className="w-full" getPopupContainer={trigger => trigger.parentElement || document.body} disabled={!editable || Boolean(busy)} value={settings.image.outputFormat} options={selected.outputFormats.map(format => ({ label: format.toUpperCase(), value: format }))} onChange={outputFormat => patch({ image: { ...settings.image, outputFormat } })} /> : null}
            {inputs.some(source => source.type === CanvasNodeType.Video) && capabilities?.videoAvailable ? <Segmented block aria-label="团队视频超分模式" disabled={!editable || !selectedVideo || Boolean(busy)} value={selectedVideo?.mode || videoSettings.mode} options={videoModes.map(item => ({ label: modeLabels[item.mode] || item.mode, value: item.mode }))} onChange={mode => { const next = videoModes.find(item => item.mode === mode); if (next) patch({ video: { ...videoSettings, mode: next.mode, model: next.models[0] } }); }} /> : null}
            <p style={{ color: theme.node.muted }}>提交前将确认积分{capabilities?.videoAvailable ? "，视频按实际时长计费" : ""}。</p>
            {notice ? <p role="alert" className="break-words" style={{ color: "var(--status-error)" }}>{notice}</p> : null}
            {editable ? <Button type="primary" block loading={busy === "batch"} disabled={!onStartBatch || !capabilities || !inputs.length || Boolean(busy)} onClick={() => void startBatch()}>批量超分</Button> : null}
        </div>
    </div>;
}
