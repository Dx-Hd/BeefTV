import { useEffect, useRef, useState, type ReactNode, type RefObject } from "react";
import { createPortal } from "react-dom";
import { Settings2 } from "lucide-react";
import { Button } from "antd";

import { VideoSettingsPanel, videoResolutionLabel, videoSecondsLabel, videoSizeLabel } from "@/components/video-settings-panel";
import { canvasThemes } from "@/lib/canvas-theme";
import { canvasPopoverLayer } from "@/lib/canvas/canvas-popover-layer";
import { modelCapabilityConfigFor, resolveVideoRatioValue, resolveVideoResolutionValue } from "@/lib/model-capabilities";
import { isVideoResolutionMatch } from "@/lib/video-generation-options";
import { useActiveTheme } from "@/stores/canvas/use-canvas-theme-store";
import { useCreationPreferencesStore } from "@/stores/use-creation-preferences-store";
import type { AiConfig } from "@/stores/use-config-store";
import type { VideoSettingsConstraints } from "@/lib/video-settings-constraints";

type CanvasVideoSettingsPopoverProps = {
    children?: ReactNode;
    taskConstraints?: VideoSettingsConstraints;
    config: AiConfig;
    onConfigChange: (key: keyof AiConfig, value: string) => void;
    buttonClassName?: string;
    placement?: "topLeft" | "top" | "topRight" | "bottomLeft" | "bottom" | "bottomRight";
    summaryOverride?: string;
    outputCount?: 1 | 2 | 4;
    onOutputCountChange?: (count: 1 | 2 | 4) => void;
};

export function CanvasVideoSettingsPopover({ config, onConfigChange, buttonClassName, placement = "topLeft", summaryOverride, taskConstraints, children, outputCount, onOutputCountChange }: CanvasVideoSettingsPopoverProps) {
    const theme = canvasThemes[useActiveTheme()];
    const buttonRef = useRef<HTMLSpanElement>(null);
    const panelRef = useRef<HTMLDivElement>(null);
    const [open, setOpen] = useState(false);
    const [buttonRect, setButtonRect] = useState<DOMRect | null>(null);
    const capabilityConfig = modelCapabilityConfigFor(config, config.model);
    const videoProfile = capabilityConfig.video;
    const resolutionSupported = Boolean(videoProfile?.resolutions.length);
    const sizeSupported = Boolean(videoProfile?.ratios.length);
    const resolution = videoProfile ? resolveVideoResolutionValue(videoProfile, config.vquality) : "";
    const size = videoProfile ? resolveVideoRatioValue(videoProfile, config.size) : "";
    const draftActive = Boolean(videoProfile?.draft?.supported && config.videoDraft === "true" && (!resolution || isVideoResolutionMatch(resolution, "480p")));
    const summary = [
        ...(sizeSupported ? [taskConstraints?.ratioLabel || videoSizeLabel(size)] : []),
        ...(resolutionSupported ? [videoResolutionLabel(resolution)] : []),
        ...(draftActive ? ["样片"] : []),
        taskConstraints?.durationLocked ? "随原视频时长" : videoSecondsLabel(config.videoSeconds, videoProfile),
        ...(outputCount ? [`${outputCount}个`] : []),
    ].join(" · ");
    const displaySummary = summaryOverride || summary;

    useEffect(() => {
        if (!open) return;
        const syncPosition = () => setButtonRect(buttonRef.current?.getBoundingClientRect() || null);
        const closeOnOutsidePointer = (event: PointerEvent) => {
            const target = event.target;
            if (!(target instanceof Node)) return;
            if (buttonRef.current?.contains(target) || panelRef.current?.contains(target)) return;
            if (target instanceof Element && target.closest(".canvas-h3-option-popup")) return;
            setOpen(false);
        };
        const closeOnEscape = (event: KeyboardEvent) => {
            if (event.key !== "Escape") return;
            event.preventDefault();
            event.stopPropagation();
            setOpen(false);
        };

        syncPosition();
        window.addEventListener("resize", syncPosition);
        window.addEventListener("scroll", syncPosition, true);
        window.addEventListener("pointerdown", closeOnOutsidePointer, true);
        window.addEventListener("keydown", closeOnEscape, true);
        return () => {
            window.removeEventListener("resize", syncPosition);
            window.removeEventListener("scroll", syncPosition, true);
            window.removeEventListener("pointerdown", closeOnOutsidePointer, true);
            window.removeEventListener("keydown", closeOnEscape, true);
        };
    }, [open]);

    const panel = open && buttonRect ? <VideoSettingsPortal layer={canvasPopoverLayer(buttonRef.current)} buttonRect={buttonRect} panelRef={panelRef} placement={placement} theme={theme} config={config} onConfigChange={onConfigChange} taskConstraints={taskConstraints} outputCount={outputCount} onOutputCountChange={onOutputCountChange}>{children}</VideoSettingsPortal> : null;

    return (
        <>
            <span ref={buttonRef} className="inline-flex min-w-0">
                <Button size="small" type="text" className={`canvas-generation-settings-trigger ${buttonClassName || "!h-8 !max-w-[170px] !justify-start !rounded-full !px-2.5"}`} style={{ background: theme.node.fill, color: theme.node.text }} icon={<Settings2 className="size-3.5" />} aria-expanded={open} aria-label={`高级设置：${displaySummary}`} title={`高级设置 · ${displaySummary}`} onClick={() => setOpen((current) => !current)}>
                    <span className="truncate">{displaySummary}</span>
                </Button>
            </span>
            {panel}
        </>
    );
}

function VideoSettingsPortal({
    layer,
    buttonRect,
    panelRef,
    placement,
    theme,
    config,
    onConfigChange,
    taskConstraints,
    children,
    outputCount,
    onOutputCountChange,
}: {
    layer: number | string;
    children?: ReactNode;
    outputCount?: 1 | 2 | 4;
    onOutputCountChange?: (count: 1 | 2 | 4) => void;
    taskConstraints?: VideoSettingsConstraints;
    buttonRect: DOMRect;
    panelRef: RefObject<HTMLDivElement | null>;
    placement: CanvasVideoSettingsPopoverProps["placement"];
    theme: (typeof canvasThemes)[keyof typeof canvasThemes];
    config: AiConfig;
    onConfigChange: (key: keyof AiConfig, value: string) => void;
}) {
    const resetVideoSettings = useCreationPreferencesStore((state) => state.resetVideoSettings);
    const gap = 8;
    const topSafeMargin = 64;
    const bottomSafeMargin = 16;
    const sideMargin = 12;
    const width = Math.max(0, Math.min(352, window.innerWidth - sideMargin * 2));
    const alignRight = placement?.endsWith("Right");
    const alignCenter = placement === "top" || placement === "bottom";
    const left = alignCenter ? buttonRect.left + buttonRect.width / 2 - width / 2 : alignRight ? buttonRect.right - width : buttonRect.left;
    const topPlacement = placement?.startsWith("top");
    const estimatedHeight = 460;
    const topSpace = Math.max(160, buttonRect.top - gap - topSafeMargin);
    const bottomSpace = Math.max(160, window.innerHeight - buttonRect.bottom - gap - bottomSafeMargin);
    const placeAbove = topPlacement ? topSpace >= estimatedHeight || topSpace >= bottomSpace : bottomSpace < estimatedHeight && topSpace > bottomSpace;
    const maxHeight = Math.min(placeAbove ? topSpace : bottomSpace, Math.max(180, window.innerHeight - topSafeMargin - bottomSafeMargin));
    const style = {
        position: "fixed",
        zIndex: layer,
        width,
        left: Math.max(sideMargin, Math.min(window.innerWidth - width - sideMargin, left)),
        ...(placeAbove ? { bottom: window.innerHeight - buttonRect.top + gap, maxHeight } : { top: buttonRect.bottom + gap, maxHeight }),
        background: theme.node.panel,
        border: `1px solid ${theme.toolbar.border}`,
        borderRadius: 18,
        boxShadow: `0 24px 72px ${theme.spatial.shadow}`,
        padding: 12,
        overflowY: "auto",
        color: theme.node.text,
    } as const;

    return createPortal(
        <div
            ref={panelRef}
            className="canvas-image-settings-popover aceternity-floating-panel backdrop-blur-2xl"
            style={style}
            onPointerDown={(event) => event.stopPropagation()}
            onMouseDown={(event) => event.stopPropagation()}
            onClick={(event) => event.stopPropagation()}
        >
            <VideoSettingsPanel config={config} onConfigChange={(key, value) => onConfigChange(key, value)} theme={theme} showTitle={false} className="space-y-3" taskConstraints={taskConstraints} />
            {outputCount && onOutputCountChange ? <div className="mt-3 space-y-1.5" role="group" aria-label="视频生成数量">
                <div className="text-[13px] font-semibold leading-none">生成数量</div>
                <div className="grid grid-cols-3 gap-2">{([1, 2, 4] as const).map((count) => <button key={count} type="button" aria-pressed={outputCount === count} onClick={() => onOutputCountChange(count)} className="h-8 cursor-pointer rounded-[10px] border text-[13px] font-medium transition-colors hover:brightness-110" style={{ background: outputCount === count ? theme.toolbar.activeBg : "transparent", borderColor: outputCount === count ? theme.node.activeStroke : theme.toolbar.border, color: theme.node.text }}>{count}个</button>)}</div>
                {outputCount > 1 ? <p className="text-xs" style={{ color: theme.node.muted }}>每个视频单独提交并计费</p> : null}
            </div> : null}
            {children ? <div className="mt-3">{children}</div> : null}
            <div className="mt-3 flex items-center justify-between gap-2 border-t pt-2.5 text-[var(--fs-micro)]" style={{ borderColor: theme.toolbar.border, color: theme.node.muted }}>
                <span className="truncate">当前参数已自动设为默认</span>
                <button
                    type="button"
                    className="shrink-0 cursor-pointer font-medium transition-opacity hover:opacity-80"
                    style={{ color: theme.accent.primary }}
                    onClick={() => resetVideoSettings()}
                >
                    恢复初始默认
                </button>
            </div>
        </div>,
        document.body,
    );
}
