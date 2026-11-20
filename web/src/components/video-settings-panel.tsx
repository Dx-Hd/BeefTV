import { type ReactNode } from "react";
import { Info } from "lucide-react";
import type { VideoSettingsConstraints } from "@/lib/video-settings-constraints";
import { Switch } from "@/components/ui/base/switch";

import { ImageSettingsTheme } from "@/components/image-settings-panel";
import { boolConfig, isSeedanceVideoConfig, normalizeSeedanceDuration, normalizeSeedanceRatio, normalizeSeedanceResolution } from "@/lib/seedance-video";
import { isVolcengineArkVideoProtocol } from "@/lib/model-protocols";
import { type CanvasTheme } from "@/lib/canvas-theme";
import { formatVideoResolutionLabel, isVideoResolutionMatch, normalizeVideoDuration, sortVideoResolutionOptions, videoDimensionsForRatioAndResolution, VIDEO_DURATION_MIN } from "@/lib/video-generation-options";
import { modelCapabilityConfigFor, normalizeVideoValue, resolveVideoRatioValue, resolveVideoResolutionValue, videoDurationOptions, videoSupportsTaskTypeConstraints, type VideoCapabilityConfig } from "@/lib/model-capabilities";
import { modelOptionName, resolveModelChannel, resolveModelRequestConfig, type AiConfig } from "@/stores/use-config-store";
import { teamCanvasModel, teamFixedVideoAudio } from "@/services/team-canvas-models";
import { getTeamCanvasSession } from "@/services/team-canvas-session";

const sizeOptions = [
    { value: "1280x720", label: "横屏", width: 1280, height: 720 },
    { value: "720x1280", label: "竖屏", width: 720, height: 1280 },
    { value: "1024x1024", label: "方形", width: 1024, height: 1024 },
    { value: "1792x1024", label: "宽屏", width: 1792, height: 1024 },
    { value: "1024x1792", label: "长图", width: 1024, height: 1792 },
    { value: "auto", label: "auto", width: 0, height: 0 },
];

type VideoSettingsPanelProps = {
    taskConstraints?: VideoSettingsConstraints;
    config: AiConfig;
    onConfigChange: (key: "vquality" | "size" | "videoSeconds" | "videoGenerateAudio" | "videoWatermark" | "videoDraft" | "videoReturnLastFrame" | "videoArkPrivateAssetUpload", value: string) => void;
    theme: CanvasTheme;
    showTitle?: boolean;
    className?: string;
};

export function VideoSettingsPanel({ config, onConfigChange, theme, showTitle = true, className = "w-[292px] space-y-3", taskConstraints }: VideoSettingsPanelProps) {
    const capabilityConfig = modelCapabilityConfigFor(config, config.model);
    const profile = capabilityConfig.video!;
    const serverOwned = Boolean(resolveModelChannel(config, config.model).modelProfiles?.find((item) => item.model === modelOptionName(config.model))?.videoCapabilitiesVersion?.trim());
    const team = getTeamCanvasSession();
    const fixedTeamAudio = team ? teamFixedVideoAudio(teamCanvasModel(team, config.model)) : undefined;
    if (!serverOwned && resolveModelRequestConfig(config, config.model).interfaceType === "volcengine-jimeng-video") {
        return <JiMengVideoSettingsPanel config={config} profile={profile} onConfigChange={onConfigChange} theme={theme} showTitle={showTitle} className={className} />;
    }
    if (!serverOwned && isSeedanceVideoConfig(config)) {
        return <SeedanceVideoSettingsPanel config={config} profile={profile} onConfigChange={onConfigChange} theme={theme} showTitle={showTitle} className={className} taskConstraints={taskConstraints} />;
    }

    const seconds = normalizeVideoValue(profile, { seconds: config.videoSeconds }).seconds;
    const resolution = resolveVideoResolutionValue(profile, config.vquality);
    const ratio = resolveVideoRatioValue(profile, config.size);
    const dimensions = videoDimensionsForRatioAndResolution(ratio, resolution);
    const sizeSupported = profile.ratios.length > 0;
    const configuredResolutions = sortVideoResolutionOptions(profile.resolutions).map((value) => ({ value, label: formatVideoResolutionLabel(value) }));
    const generateAudio = boolConfig(config.videoGenerateAudio, profile.generateAudio.default);
    const watermark = boolConfig(config.videoWatermark, profile.watermark.default);
    const draftSupported = Boolean(profile.draft?.supported);
    const draft = draftSupported && boolConfig(config.videoDraft, profile.draft?.default ?? false) && (!resolution || isVideoResolutionMatch(resolution, "480p"));
    const returnLastFrameSupported = Boolean(profile.returnLastFrame?.supported);
    const returnLastFrame = returnLastFrameSupported && boolConfig(config.videoReturnLastFrame, profile.returnLastFrame?.default ?? false);

    return (
        <ImageSettingsTheme theme={theme}>
            <div className={className} style={{ color: theme.node.text }} onMouseDown={(event) => event.stopPropagation()}>
                {showTitle ? <div className="text-sm font-semibold">视频设置</div> : null}
                {sizeSupported ? (
                    <SettingGroup title="比例" color={theme.node.text}>
                        {taskConstraints?.ratioLabel ? (
                            <div className="rounded-xl px-3 py-2.5" style={{ background: theme.toolbar.itemHover }}>
                                <p className="text-[length:var(--fs-body)] font-medium">{taskConstraints.ratioLabel}</p>
                                {taskConstraints.ratioHelp ? <p className="mt-1 text-[length:var(--fs-caption)] leading-relaxed" style={{ color: theme.node.muted }}>{taskConstraints.ratioHelp}</p> : null}
                            </div>
                        ) : <>
                        {taskConstraints?.ratioHelp ? <p className="text-[length:var(--fs-caption)] leading-relaxed" style={{ color: theme.node.muted }}>{taskConstraints.ratioHelp}</p> : null}
                        {dimensions ? (
                            <div className="grid grid-cols-[1fr_auto_1fr] items-center gap-1.5">
                                <DimensionValue prefix="W" value={dimensions.width} theme={theme} />
                                <span className="text-xs opacity-45">×</span>
                                <DimensionValue prefix="H" value={dimensions.height} theme={theme} />
                            </div>
                        ) : null}
                        <div className="grid grid-cols-5 gap-2">
                            {orderRatioOptions(profile.ratios).map((value) => (
                                <RatioOption key={value} value={value} selected={ratio === value} theme={theme} onClick={() => onConfigChange("size", value)} />
                            ))}
                        </div>
                        </>}
                    </SettingGroup>
                ) : null}
                {configuredResolutions.length ? (
                    <SettingGroup title="清晰度" color={theme.node.text}>
                        <div className="grid grid-cols-2 gap-2">
                            {configuredResolutions.map((item) => (
                                <OptionPill key={item.value} selected={isVideoResolutionMatch(resolution, item.value)} theme={theme} onClick={() => {
                                    onConfigChange("vquality", item.value);
                                    if (draft && !isVideoResolutionMatch(item.value, "480p")) onConfigChange("videoDraft", "false");
                                }}>
                                    {item.label}
                                </OptionPill>
                            ))}
                        </div>
                    </SettingGroup>
                ) : null}
                {profile.durationSupported !== false ? (
                    <VideoDurationSection
                        profile={profile}
                        value={Number(seconds)}
                        theme={theme}
                        locked={Boolean(taskConstraints?.durationLocked)}
                        onChange={(value) => onConfigChange("videoSeconds", String(value))}
                    />
                ) : null}
                {profile.generateAudio.supported ? <AudioControl checked={generateAudio} theme={theme} onChange={(checked) => onConfigChange("videoGenerateAudio", String(checked))} /> : fixedTeamAudio !== undefined ? <SettingGroup title="生成音频" color={theme.node.text}><p className="text-sm">{fixedTeamAudio ? "开启" : "关闭"}（模型固定）</p></SettingGroup> : null}
                {profile.watermark.supported || draftSupported || returnLastFrameSupported ? (
                    <SettingGroup title="输出" color={theme.node.text}>
                        <div className="divide-y rounded-xl px-3" style={{ background: theme.toolbar.itemHover, borderColor: theme.toolbar.border }}>
                            {profile.watermark.supported ? <SwitchRow label="添加水印" checked={watermark} theme={theme} onChange={(checked) => onConfigChange("videoWatermark", String(checked))} /> : null}
                            {draftSupported ? <SwitchRow label="样片预览 (480P)" checked={draft} theme={theme} onChange={(checked) => {
                                onConfigChange("videoDraft", String(checked));
                                if (checked && !isVideoResolutionMatch(resolution, "480p")) onConfigChange("vquality", "480p");
                            }} /> : null}
                            {returnLastFrameSupported ? <SwitchRow label="返回无损尾帧" checked={returnLastFrame} theme={theme} onChange={(checked) => onConfigChange("videoReturnLastFrame", String(checked))} /> : null}
                        </div>
                    </SettingGroup>
                ) : null}
            </div>
        </ImageSettingsTheme>
    );
}

function JiMengVideoSettingsPanel({ config, profile, onConfigChange, theme, showTitle, className }: VideoSettingsPanelProps & { profile: VideoCapabilityConfig }) {
    const seconds = normalizeVideoDuration(config.videoSeconds);
    return (
        <ImageSettingsTheme theme={theme}>
            <div className={className} style={{ color: theme.node.text }} onMouseDown={(event) => event.stopPropagation()}>
                {showTitle ? <div className="text-sm font-semibold">视频设置</div> : null}
                <SettingGroup title="比例" color={theme.node.text}>
                    <div className="grid grid-cols-5 gap-2">
                        {orderRatioOptions(profile.ratios).map((value) => (
                            <RatioOption key={value} value={value} selected={config.size === value} theme={theme} onClick={() => onConfigChange("size", value)} />
                        ))}
                    </div>
                </SettingGroup>
                <VideoDurationSection
                    profile={profile}
                    value={Number(seconds)}
                    theme={theme}
                    onChange={(value) => onConfigChange("videoSeconds", String(value))}
                />
            </div>
        </ImageSettingsTheme>
    );
}

function SeedanceVideoSettingsPanel({ config, profile, onConfigChange, theme, showTitle, className, taskConstraints }: VideoSettingsPanelProps & { profile: VideoCapabilityConfig }) {
    const model = modelOptionName(config.model || config.videoModel);
    const resolution = normalizeSeedanceResolution(config.vquality, model);
    const ratio = taskConstraints?.ratioLabel ? "adaptive" : normalizeSeedanceRatio(config.size);
    const duration = normalizeSeedanceDuration(config.videoSeconds);
    const generateAudio = boolConfig(config.videoGenerateAudio, profile.generateAudio.default);
    const watermark = boolConfig(config.videoWatermark, profile.watermark.default);
    const draftSupported = Boolean(profile.draft?.supported);
    const draft = draftSupported && boolConfig(config.videoDraft, profile.draft?.default ?? false) && (!resolution || isVideoResolutionMatch(resolution, "480p"));
    const returnLastFrameSupported = Boolean(profile.returnLastFrame?.supported);
    const returnLastFrame = returnLastFrameSupported && boolConfig(config.videoReturnLastFrame, profile.returnLastFrame?.default ?? false);
    const useArkPrivateAssets = boolConfig(config.videoArkPrivateAssetUpload, true);
    const isArkSeedance = isVolcengineArkVideoProtocol(resolveModelRequestConfig(config, config.model).interfaceType);

    return (
        <ImageSettingsTheme theme={theme}>
            <div className={className} style={{ color: theme.node.text }} onMouseDown={(event) => event.stopPropagation()}>
                {showTitle ? <div className="text-sm font-semibold">视频设置</div> : null}
                <SettingGroup title="比例" color={theme.node.text}>
                    {taskConstraints?.ratioLabel ? (
                        <div className="rounded-xl px-3 py-2.5" style={{ background: theme.toolbar.itemHover }}>
                            <p className="text-[length:var(--fs-body)] font-medium">{taskConstraints.ratioLabel}</p>
                            {taskConstraints.ratioHelp ? <p className="mt-1 text-[length:var(--fs-caption)] leading-relaxed" style={{ color: theme.node.muted }}>{taskConstraints.ratioHelp}</p> : null}
                        </div>
                    ) : <>
                        {taskConstraints?.ratioHelp ? <p className="text-[length:var(--fs-caption)] leading-relaxed" style={{ color: theme.node.muted }}>{taskConstraints.ratioHelp}</p> : null}
                        <div className="grid grid-cols-5 gap-2">
                            {orderRatioOptions(profile.ratios).map((value) => <RatioOption key={value} value={value} selected={ratio === value} theme={theme} onClick={() => onConfigChange("size", value)} />)}
                        </div>
                    </>}
                </SettingGroup>
                <SettingGroup title="清晰度" color={theme.node.text}>
                    <div className="grid grid-cols-2 gap-2">
                        {sortVideoResolutionOptions(profile.resolutions).map((value) => (
                            <OptionPill key={value} selected={resolution === value} theme={theme} onClick={() => {
                                onConfigChange("vquality", value);
                                if (draft && !isVideoResolutionMatch(value, "480p")) onConfigChange("videoDraft", "false");
                            }}>
                                {value.toUpperCase()}
                            </OptionPill>
                        ))}
                    </div>
                </SettingGroup>
                <VideoDurationSection
                    profile={profile}
                    value={duration}
                    theme={theme}
                    locked={Boolean(taskConstraints?.durationLocked)}
                    onChange={(value) => onConfigChange("videoSeconds", String(value))}
                />
                {profile.generateAudio.supported ? <AudioControl checked={generateAudio} theme={theme} onChange={(checked) => onConfigChange("videoGenerateAudio", String(checked))} /> : null}
                {profile.watermark.supported || draftSupported || returnLastFrameSupported ? <SettingGroup title="输出" color={theme.node.text}>
                    <div className="divide-y rounded-xl px-3" style={{ background: theme.toolbar.itemHover, borderColor: theme.toolbar.border }}>
                        {profile.watermark.supported ? <SwitchRow label="添加水印" checked={watermark} theme={theme} onChange={(checked) => onConfigChange("videoWatermark", String(checked))} /> : null}
                        {draftSupported ? <SwitchRow label="样片预览 (480P)" checked={draft} theme={theme} onChange={(checked) => {
                            onConfigChange("videoDraft", String(checked));
                            if (checked && !isVideoResolutionMatch(resolution, "480p")) onConfigChange("vquality", "480p");
                        }} /> : null}
                        {returnLastFrameSupported ? <SwitchRow label="返回无损尾帧" checked={returnLastFrame} theme={theme} onChange={(checked) => onConfigChange("videoReturnLastFrame", String(checked))} /> : null}
                    </div>
                </SettingGroup> : null}
                {isArkSeedance ? (
                    <SettingGroup title="参考图" color={theme.node.muted}>
                        <div className="rounded-xl px-3" style={{ background: theme.toolbar.itemHover }}>
                            <SwitchRow label="自动同步可信素材（确认拥有使用权）" checked={useArkPrivateAssets} theme={theme} onChange={(checked) => onConfigChange("videoArkPrivateAssetUpload", String(checked))} />
                        </div>
                    </SettingGroup>
                ) : null}
                {videoSupportsTaskTypeConstraints(profile) && !taskConstraints?.ratioLabel ? (
                    <p className="text-[11px] leading-relaxed" style={{ color: theme.node.muted }}>
                        首尾帧和延长模式的比例跟随素材；编辑模式还会跟随原视频时长。
                    </p>
                ) : null}
            </div>
        </ImageSettingsTheme>
    );
}

export function videoResolutionLabel(value: string) {
    return formatVideoResolutionLabel(value);
}

export function videoSizeLabel(value: string) {
    const ratio = normalizeSeedanceRatio(value);
    if (value === "adaptive" || value === "auto") return "自适应";
    // The compact summary must mirror the selected value (for example 16:9),
    // while the settings panel can still use semantic labels such as 横屏.
    if (ratio === value) return ratio;
    const size = normalizeVideoSizeValue(value);
    return sizeOptions.find((item) => item.value === size)?.label || size;
}

export function videoSecondsLabel(value: string, profile?: VideoCapabilityConfig) {
    const normalized = profile ? normalizeVideoValue(profile, { seconds: value }).seconds : normalizeVideoDuration(value);
    return normalized === "-1" ? "自动" : `${normalized}s`;
}

export function normalizeVideoSizeValue(value: string) {
    if (value === "auto") return "auto";
    if (/^\d+x\d+$/.test(value || "")) return value;
    return ["9:16", "2:3", "3:4"].includes(value) ? "720x1280" : "1280x720";
}

function isDarkCanvasTheme(theme: CanvasTheme) {
    return theme.node.panel.toLowerCase() === "#1c1c1c" || theme.canvas.background.toLowerCase() === "#111111";
}

function orderRatioOptions(ratios: string[]) {
    const auto: string[] = [];
    const rest: string[] = [];
    for (const ratio of ratios) {
        if (ratio === "adaptive" || ratio === "auto") auto.push(ratio);
        else rest.push(ratio);
    }
    return [...auto, ...rest];
}

function RatioOption({ value, selected, theme, onClick }: { value: string; selected: boolean; theme: CanvasTheme; onClick: () => void }) {
    const preview = ratioPreview(value);
    const isAuto = value === "adaptive" || value === "auto";
    const label = isAuto ? "Auto" : value;
    return (
        <button
            type="button"
            aria-pressed={selected}
            className="flex h-[62px] min-w-0 cursor-pointer flex-col items-center justify-center gap-1.5 rounded-xl border px-1 text-xs font-medium transition-colors hover:brightness-110 focus-visible:outline focus-visible:outline-1 focus-visible:outline-offset-2"
            style={{ background: selected ? theme.toolbar.activeBg : "transparent", borderColor: selected ? theme.node.activeStroke : theme.toolbar.border, color: theme.node.text, outlineColor: theme.node.activeStroke }}
            onMouseDown={(event) => event.stopPropagation()}
            onClick={onClick}
        >
            <span className="grid h-4 place-items-center" aria-hidden="true">
                {preview.width && preview.height ? (
                    <SizePreview width={preview.width} height={preview.height} color={theme.node.text} />
                ) : (
                    <AutoRatioIcon color={theme.node.text} />
                )}
            </span>
            <span className="max-w-full truncate leading-none" title={isAuto ? "自适应" : value}>{label}</span>
        </button>
    );
}

function AutoRatioIcon({ color }: { color: string }) {
    return (
        <svg width="14" height="14" viewBox="0 0 14 14" fill="none" aria-hidden="true">
            <rect x="1.5" y="1.5" width="11" height="11" rx="2.5" stroke={color} strokeWidth="1.4" strokeOpacity="0.9" />
            <path d="M5 10.5V8.5C5 7.95 5.45 7.5 6 7.5H8" stroke={color} strokeWidth="1.2" strokeLinecap="round" strokeOpacity="0.65" />
            <circle cx="9.25" cy="4.75" r="0.9" fill={color} fillOpacity="0.85" />
        </svg>
    );
}

function AudioControl({ checked, theme, onChange }: { checked: boolean; theme: CanvasTheme; onChange: (checked: boolean) => void }) {
    return (
        <SettingGroup title="生成音频" hint="开启后将同时生成同步音频与环境声" color={theme.node.text} mutedColor={theme.node.muted}>
            <div className="grid grid-cols-2 gap-2" role="group" aria-label="生成音频">
                <OptionPill selected={checked} theme={theme} onClick={() => onChange(true)}>开启</OptionPill>
                <OptionPill selected={!checked} theme={theme} onClick={() => onChange(false)}>关闭</OptionPill>
            </div>
        </SettingGroup>
    );
}

function OptionPill({ selected, disabled = false, theme, onClick, children }: { selected: boolean; disabled?: boolean; theme: CanvasTheme; onClick: () => void; children: ReactNode }) {
    return (
        <button
            type="button"
            disabled={disabled}
            aria-pressed={selected}
            className="h-9 cursor-pointer whitespace-nowrap rounded-[10px] border px-2 text-[13px] font-medium leading-none transition-colors hover:brightness-110 focus-visible:outline focus-visible:outline-1 focus-visible:outline-offset-2 disabled:cursor-not-allowed disabled:opacity-35"
            style={{ background: selected ? theme.toolbar.activeBg : "transparent", borderColor: selected ? theme.node.activeStroke : theme.toolbar.border, color: theme.node.text, outlineColor: theme.node.activeStroke }}
            onMouseDown={(event) => event.stopPropagation()}
            onClick={onClick}
        >
            {children}
        </button>
    );
}

function SettingGroup({ title, hint, right, color, mutedColor, children }: { title: string; hint?: string; right?: ReactNode; color: string; mutedColor?: string; children: ReactNode }) {
    return (
        <div className="space-y-2">
            <div className="flex items-center justify-between gap-2">
                <div className="flex items-center gap-1.5 text-[13px] font-semibold leading-none" style={{ color }}>
                    <span>{title}</span>
                    {hint ? (
                        <span className="inline-flex items-center" style={{ color: mutedColor || color }} title={hint} aria-label={hint}>
                            <Info className="size-3.5 opacity-70" />
                        </span>
                    ) : null}
                </div>
                {right ? <div className="shrink-0">{right}</div> : null}
            </div>
            {children}
        </div>
    );
}

function DimensionValue({ prefix, value, theme }: { prefix: string; value: number; theme: CanvasTheme }) {
    return (
        <div className="flex h-8 overflow-hidden rounded-lg text-[var(--fs-label)]" style={{ background: theme.toolbar.itemHover, color: theme.node.text }}>
            <span className="grid w-7 place-items-center" style={{ color: theme.node.muted }}>
                {prefix}
            </span>
            <span className="min-w-0 flex-1 px-2 leading-8 tabular-nums">{value}</span>
        </div>
    );
}

function DurationInlineInput({ value, min, max, theme, onChange, continuous = false }: { value: number; min: number; max?: number; theme: CanvasTheme; onChange: (value: number) => void; continuous?: boolean }) {
    const commit = (input: HTMLInputElement) => {
        const parsed = Number(input.value);
        const candidate = continuous ? (input.value.trim() && Number.isFinite(parsed) ? parsed : value || min) : parsed || value || min;
        const next = Math.min(max || Number.POSITIVE_INFINITY, Math.max(min, continuous ? candidate : Math.floor(candidate)));
        input.value = String(next);
        onChange(next);
    };
    const textWidth = Math.max(1, String(value).length);

    return (
        <label className="inline-flex cursor-text items-center rounded px-1 py-0.5 text-[13px] font-medium leading-none tabular-nums transition-colors hover:bg-white/5" style={{ color: theme.node.muted }}>
            <input
                key={`${min}-${value}`}
                type="number"
                inputMode={continuous ? "decimal" : "numeric"}
                step={continuous ? "any" : 1}
                min={min}
                max={max}
                defaultValue={value}
                aria-label="视频时长（秒）"
                style={{ width: `${textWidth}ch`, color: theme.node.muted }}
                className="min-w-[1.2ch] bg-transparent text-right tabular-nums outline-none [appearance:textfield] [&::-webkit-inner-spin-button]:appearance-none [&::-webkit-outer-spin-button]:appearance-none"
                onBlur={(event) => commit(event.currentTarget)}
                onKeyDown={(event) => {
                    if (event.key === "Enter") event.currentTarget.blur();
                }}
                onMouseDown={(event) => event.stopPropagation()}
            />
            <span>s</span>
        </label>
    );
}

function VideoDurationSection({ profile, value, theme, locked = false, disabled, onChange }: { profile: VideoCapabilityConfig; value: number; theme: CanvasTheme; locked?: boolean; disabled?: (value: number) => boolean; onChange: (value: number) => void }) {
    if (locked) {
        return (
            <SettingGroup title="视频时长" color={theme.node.text}>
                <p className="text-sm">随原视频</p>
            </SettingGroup>
        );
    }
    if (profile.duration.selection === "range") {
        const min = profile.duration.fractionalMin ?? (profile.duration.min || VIDEO_DURATION_MIN);
        const max = Math.max(min, profile.duration.max || min);
        const step = Math.max(1, profile.duration.step || 1);
        const normalized = profile.duration.continuous
            ? Math.max(min, Math.min(max, Number.isFinite(value) ? value : profile.duration.default))
            : normalizeDurationValue(value, profile.duration.default, min, max, step);
        const commitNext = (next: number) => {
            if (!disabled?.(next)) onChange(next);
        };
        return (
            <SettingGroup
                title="视频时长"
                color={theme.node.text}
                right={<DurationInlineInput value={normalized} min={min} max={max} theme={theme} onChange={commitNext} continuous={profile.duration.continuous} />}
            >
                <DurationRangeControl
                    value={normalized}
                    min={min}
                    max={max}
                    step={profile.duration.continuous ? "any" : step}
                    theme={theme}
                    onChange={commitNext}
                />
            </SettingGroup>
        );
    }

    const options = videoDurationOptions(profile);
    return (
        <SettingGroup title="视频时长" color={theme.node.text}>
            <div className="grid gap-2" style={{ gridTemplateColumns: `repeat(${Math.min(options.length, 4)}, minmax(0, 1fr))` }}>
                {options.map((option) => (
                    <OptionPill key={option} selected={normalizedNumber(value) === option} disabled={disabled?.(option)} theme={theme} onClick={() => onChange(option)}>
                        {option === -1 ? "自动" : `${option}s`}
                    </OptionPill>
                ))}
            </div>
        </SettingGroup>
    );
}

function DurationRangeControl({ value, min, max, step, theme, onChange }: { value: number; min: number; max: number; step: number | "any"; theme: CanvasTheme; onChange: (value: number) => void }) {
    const isDark = isDarkCanvasTheme(theme);
    const span = max - min;
    const progress = span > 0 ? Math.max(0, Math.min(1, (value - min) / span)) : 0;
    const capsuleMinPx = 38;
    const trackBg = isDark ? "rgba(255,255,255,0.08)" : "rgba(17,24,39,0.08)";
    const fillBg = isDark ? "rgba(255,255,255,0.16)" : "rgba(17,24,39,0.18)";
    const handleColor = isDark ? "#ffffff" : "#111827";

    return (
        <div
            className="relative h-10 w-full select-none overflow-hidden rounded-[10px] transition-shadow focus-within:ring-1"
            style={{ background: trackBg, ["--tw-ring-color" as string]: theme.node.activeStroke }}
            onPointerDown={(event) => event.stopPropagation()}
            onMouseDown={(event) => event.stopPropagation()}
        >
            <div
                aria-hidden="true"
                className="pointer-events-none absolute inset-y-0 left-0 flex items-center justify-end rounded-[10px] pr-[11px]"
                style={{
                    width: `calc(${capsuleMinPx}px + (100% - ${capsuleMinPx}px) * ${progress})`,
                    background: fillBg,
                }}
            >
                <span className="h-[18px] w-[3px] rounded-full" style={{ background: handleColor }} />
            </div>
            <input
                type="range"
                min={min}
                max={max}
                step={step}
                value={value}
                aria-label="视频时长（秒）"
                className="video-duration-range absolute inset-0 z-10 h-full w-full cursor-ew-resize opacity-0"
                onChange={(event) => onChange(Number(event.target.value))}
                onPointerDown={(event) => event.stopPropagation()}
                onMouseDown={(event) => event.stopPropagation()}
            />
        </div>
    );
}

function normalizeDurationValue(value: number, fallback: number, min: number, max: number, step: number) {
    const candidate = Number.isFinite(value) ? value : fallback;
    const clamped = Math.min(max, Math.max(min, Math.floor(candidate)));
    const maxStep = Math.max(0, Math.floor((max - min) / step));
    return min + Math.min(maxStep, Math.max(0, Math.round((clamped - min) / step))) * step;
}

function normalizedNumber(value: number) {
    return Number.isFinite(value) ? Math.floor(value) : 0;
}

function SizePreview({ width, height, color }: { width: number; height: number; color: string }) {
    if (!width || !height) return null;
    const longSide = Math.max(width, height);
    const previewWidth = Math.max(8, Math.round((width / longSide) * 15));
    const previewHeight = Math.max(8, Math.round((height / longSide) * 15));
    return <span className="shrink-0 rounded-[3px] border-[1.5px]" style={{ width: previewWidth, height: previewHeight, borderColor: color }} />;
}

function ratioPreview(ratio: string) {
    const match = /^(\d+)(?::|x)(\d+)$/.exec(ratio);
    if (!match) return { width: 0, height: 0 };
    return { width: Number(match[1]), height: Number(match[2]) };
}

function SwitchRow({ label, checked, theme, onChange }: { label: string; checked: boolean; theme: CanvasTheme; onChange: (checked: boolean) => void }) {
    return (
        <div className="flex h-10 items-center justify-between gap-3" style={{ borderColor: theme.toolbar.border }}>
            <span className="min-w-0 truncate text-xs font-medium" style={{ color: theme.node.text }} title={label}>
                {label}
            </span>
            <span className="shrink-0" onMouseDown={(event) => event.stopPropagation()}>
                <Switch size="sm" checked={checked} onChange={onChange} />
            </span>
        </div>
    );
}
