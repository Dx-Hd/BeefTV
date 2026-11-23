import { AnimatePresence, motion, useMotionValue, useSpring, useTransform, type MotionValue } from "motion/react";
import { forwardRef, useEffect, useRef, useState, type CSSProperties, type MouseEvent, type ReactNode } from "react";

import { cn } from "@/lib/utils";
import { aceternityMotion } from "@/lib/aceternity-motion";

export type FloatingDockCommand = {
    kind?: "command";
    id: string;
    label: string;
    displayLabel?: string;
    icon: ReactNode;
    wide?: boolean;
    quiet?: boolean;
    onClick?: (event: MouseEvent<HTMLButtonElement>) => void;
    active?: boolean;
    disabled?: boolean;
    danger?: boolean;
    /** 主操作强调态：用于 LibTV 风格 Dock 中始终突出的添加入口。 */
    prominent?: boolean;
    /** 面板展开型工具——使用 aria-expanded 而非 aria-pressed */
    expands?: boolean;
};

export type FloatingDockSwitchOption = {
    id: string;
    label: string;
    icon: ReactNode;
    value: string;
};

export type FloatingDockSwitch = {
    kind: "switch";
    id: string;
    label: string;
    value: string;
    options: FloatingDockSwitchOption[];
    onChange: (value: string) => void;
};

export type FloatingDockEntry = FloatingDockCommand | FloatingDockSwitch | { kind: "separator"; id: string };

type FloatingDockProps = {
    items: FloatingDockEntry[];
    size?: "default" | "compact" | "libtv";
    /** vertical 用于 dx 风格的左侧建节点竖排：分隔线转横向、提示转右侧、矮屏纵向滚动。 */
    orientation?: "horizontal" | "vertical";
    embedded?: boolean;
    className?: string;
    style?: CSSProperties;
    ariaLabel?: string;
    showLabels?: boolean;
};

type DockMetrics = {
    base: number;
    magnified: number;
    icon: number;
    iconMagnified: number;
    distance: number;
};

// magnification 收敛：base 略增以适配圆角方块，magnified 幅度从 +14 降到 +8，
// 避免 dock 整体跳动，同时保留 Aceternity 接近放大身份。
const DOCK_METRICS: Record<NonNullable<FloatingDockProps["size"]>, DockMetrics> = {
    default: { base: 30, magnified: 38, icon: 15, iconMagnified: 18, distance: 100 },
    compact: { base: 26, magnified: 32, icon: 13, iconMagnified: 16, distance: 84 },
    // LibTV uses a calm, fixed-size rail rather than macOS-style proximity
    // magnification. Keeping every slot equal also prevents the mixed visual
    // weights that previously made the local dock look pieced together.
    libtv: { base: 32, magnified: 32, icon: 18, iconMagnified: 18, distance: 0 },
};

const TOUCH_DOCK_METRICS: Record<NonNullable<FloatingDockProps["size"]>, DockMetrics> = {
    default: { base: 40, magnified: 40, icon: 18, iconMagnified: 18, distance: 0 },
    compact: { base: 36, magnified: 36, icon: 16, iconMagnified: 16, distance: 0 },
    libtv: { base: 32, magnified: 32, icon: 18, iconMagnified: 18, distance: 0 },
};

function useSafeReducedMotion() {
    const [reduced, setReduced] = useState(() => {
        if (typeof window === "undefined" || typeof window.matchMedia !== "function") return false;
        return window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    });
    useEffect(() => {
        if (typeof window === "undefined" || typeof window.matchMedia !== "function") return;
        const media = window.matchMedia("(prefers-reduced-motion: reduce)");
        const update = () => setReduced(media.matches);
        update();
        if (typeof media.addEventListener === "function") {
            media.addEventListener("change", update);
            return () => media.removeEventListener("change", update);
        }
        if (typeof media.addListener === "function") {
            media.addListener(update);
            return () => media.removeListener(update);
        }
    }, []);
    return reduced;
}

export const FloatingDock = forwardRef<HTMLDivElement, FloatingDockProps>(function FloatingDock({ items, size = "default", orientation = "horizontal", embedded = false, className, style, ariaLabel = "画布工具", showLabels = false }, forwardedRef) {
    const mouseX = useMotionValue(Number.POSITIVE_INFINITY);
    const reducedMotion = useSafeReducedMotion();
    const vertical = orientation === "vertical";
    const [coarsePointer, setCoarsePointer] = useState(() => typeof window !== "undefined" && typeof window.matchMedia === "function" && window.matchMedia("(pointer: coarse)").matches);
    // 窄屏下 dock 按钮总宽易超出可用宽度：此时允许横向滚动并禁用放大（放大依赖 overflow-visible，与滚动互斥）
    const [narrow, setNarrow] = useState(() => (typeof window !== "undefined" ? window.innerWidth < 768 : false));
    const [viewportHeight, setViewportHeight] = useState(() => (typeof window !== "undefined" ? window.innerHeight : 0));

    useEffect(() => {
        if (typeof window.matchMedia !== "function") return;
        const media = window.matchMedia("(pointer: coarse)");
        const update = () => setCoarsePointer(media.matches);
        update();
        media.addEventListener("change", update);
        return () => media.removeEventListener("change", update);
    }, []);

    useEffect(() => {
        const update = () => {
            setNarrow(window.innerWidth < 768);
            setViewportHeight(window.innerHeight);
        };
        window.addEventListener("resize", update);
        return () => window.removeEventListener("resize", update);
    }, []);

    // scrollable 场景禁用放大并允许滚动，保证按钮始终可达；竖排只在矮屏纵向滚动。
    const scrollable = vertical ? viewportHeight < items.length * 38 + 120 : coarsePointer || narrow;
    const motionEnabled = !reducedMotion && !scrollable && !vertical && size !== "libtv";
    const metrics = coarsePointer ? TOUCH_DOCK_METRICS[size] : DOCK_METRICS[size];

    return (
        <motion.div
            ref={forwardedRef}
            role="toolbar"
            aria-label={ariaLabel}
            aria-orientation={orientation}
            data-orientation={orientation}
            className={cn(
                "aceternity-floating-dock flex",
                vertical && cn(
                    "w-11 max-h-[calc(100dvh-120px)] flex-col items-center gap-0.5 rounded-[var(--dock-radius)] px-1 py-1.5",
                    scrollable ? "overflow-y-auto" : "overflow-visible",
                    embedded ? "shadow-none" : "border backdrop-blur-2xl",
                ),
                !vertical && scrollable && "overflow-x-auto",
                !vertical && !scrollable && "overflow-visible",
                !vertical && (showLabels ? "items-center" : "items-end"),
                !vertical && (embedded ? "shadow-none" : "border backdrop-blur-2xl"),
                !vertical && (showLabels
                    ? embedded
                        ? size === "compact"
                            ? "h-9 gap-0.5 px-0.5"
                            : "h-10 gap-0.5 px-0.5"
                        : size === "compact"
                          ? "h-10 gap-0.5 rounded-[var(--dock-radius-compact)] px-1.5"
                          : "h-11 gap-0.5 rounded-[var(--dock-radius-tight)] px-2"
                    : coarsePointer
                      ? embedded
                          ? size === "compact"
                              ? "h-10 gap-1 px-0.5"
                              : "h-11 gap-1 px-0.5"
                          : size === "compact"
                            ? "h-11 gap-1 rounded-[var(--dock-radius-tight)] px-1.5 pb-1"
                            : "h-12 gap-1 rounded-[var(--panel-radius)] px-2 pb-1"
                      : embedded
                        ? size === "compact"
                            ? "h-8 gap-0.5 px-0.5 pb-0.5"
                            : "h-9 gap-0.5 px-0.5 pb-0.5"
                        : size === "compact"
                          ? "h-8 gap-0.5 rounded-[var(--r-lg)] px-1 pb-1"
                          : "h-10 gap-0.5 rounded-[var(--dock-radius)] px-1.5 pb-1"),
                className,
            )}
            style={style}
            onPointerMove={(event) => {
                if (motionEnabled) mouseX.set(event.clientX);
            }}
            onPointerLeave={() => mouseX.set(Number.POSITIVE_INFINITY)}
        >
            {renderDockItems(items, { mouseX, metrics, motionEnabled: motionEnabled && !showLabels, compact: size === "compact", showLabel: showLabels, vertical })}
        </motion.div>
    );
});

type DockItemRenderProps = {
    mouseX: MotionValue<number>;
    metrics: DockMetrics;
    motionEnabled: boolean;
    compact: boolean;
    showLabel: boolean;
    vertical: boolean;
};

/**
 * 渲染 Dock 条目，将连续的 danger 命令包裹在 is-danger-group 容器中实现视觉隔离。
 * 满足"危险操作必须与常规按钮隔离"的硬约束。
 */
function renderDockItems(items: FloatingDockEntry[], props: DockItemRenderProps) {
    const result: ReactNode[] = [];
    let dangerGroup: FloatingDockCommand[] = [];
    let index = 0;

    const flushDangerGroup = () => {
        if (!dangerGroup.length) return;
        const groupKey = `danger-group-${index}`;
        result.push(
            <span key={groupKey} className={cn("aceternity-dock-danger-group flex shrink-0 gap-0.5 rounded-[calc(var(--dock-item-radius)+2px)]", props.vertical ? "flex-col items-center py-0.5" : "items-end px-0.5")}>
                {dangerGroup.map((command) => (
                    <DockCommandButton key={command.id} command={command} mouseX={props.mouseX} metrics={props.metrics} motionEnabled={props.motionEnabled} compact={props.compact} showLabel={props.showLabel} vertical={props.vertical} />
                ))}
            </span>,
        );
        dangerGroup = [];
    };

    for (const item of items) {
        if (item.kind === "separator") {
            flushDangerGroup();
            result.push(<DockSeparator key={item.id} compact={props.compact} labeled={props.showLabel} vertical={props.vertical} />);
            continue;
        }
        if (item.kind === "switch") {
            flushDangerGroup();
            result.push(<DockSwitch key={item.id} entry={item} compact={props.compact} showLabel={props.showLabel} motionEnabled={props.motionEnabled} metrics={props.metrics} vertical={props.vertical} />);
            index += 1;
            continue;
        }
        if (item.danger) {
            dangerGroup.push(item);
            index += 1;
            continue;
        }
        flushDangerGroup();
        result.push(<DockCommandButton key={item.id} command={item} mouseX={props.mouseX} metrics={props.metrics} motionEnabled={props.motionEnabled} compact={props.compact} showLabel={props.showLabel} vertical={props.vertical} />);
        index += 1;
    }
    flushDangerGroup();
    return result;
}

function DockCommandButton({ command, mouseX, metrics, motionEnabled, compact, showLabel, vertical }: { command: FloatingDockCommand; mouseX: MotionValue<number>; metrics: DockMetrics; motionEnabled: boolean; compact: boolean; showLabel: boolean; vertical: boolean }) {
    const ref = useRef<HTMLSpanElement>(null);
    const [focused, setFocused] = useState(false);
    const [hovered, setHovered] = useState(false);
    const distance = useTransform(mouseX, (value) => {
        if (!motionEnabled || !Number.isFinite(value)) return Number.POSITIVE_INFINITY;
        const bounds = ref.current?.getBoundingClientRect();
        if (!bounds) return Number.POSITIVE_INFINITY;
        return value - bounds.left - bounds.width / 2;
    });
    const itemTarget = useTransform(distance, (value) => proximitySize(value, metrics.base, metrics.magnified, metrics.distance, motionEnabled));
    const iconTarget = useTransform(distance, (value) => proximitySize(value, metrics.icon, metrics.iconMagnified, metrics.distance, motionEnabled));
    const itemSize = useSpring(itemTarget, aceternityMotion.spring.dock);
    const iconSize = useSpring(iconTarget, aceternityMotion.spring.dock);
    // 鼠标点击产生的 focus 不能阻塞提示收起，只有键盘可见焦点才持续显示提示。
    const showTooltip = !showLabel && (hovered || focused) && !command.disabled && !(command.expands && command.active);
    // scrollable 场景自定义 tooltip 会被 overflow 裁剪，用原生 title 兜底
    const nativeTitle = !motionEnabled ? command.label : undefined;

    if (showLabel) {
        return (
            <motion.span ref={ref} className="relative block h-8 shrink-0">
                <motion.button
                    type="button"
                    aria-label={command.label}
                    aria-expanded={command.expands ? command.active || undefined : undefined}
                    aria-pressed={command.expands ? undefined : command.active || undefined}
                    disabled={command.disabled}
                    className={cn(
                        "aceternity-dock-command is-labeled group inline-flex h-8 items-center justify-center gap-1.5 whitespace-nowrap rounded-[var(--dock-item-radius)] border-0 px-2.5 outline-none",
                        command.active && "is-active",
                        command.danger && "is-danger",
                    )}
                    whileTap={!command.disabled ? { scale: 0.96 } : undefined}
                    transition={aceternityMotion.spring.dock}
                    onMouseEnter={() => setHovered(true)}
                    onMouseLeave={() => setHovered(false)}
                    onFocus={() => setFocused(true)}
                    onBlur={() => setFocused(false)}
                    onClick={command.onClick}
                >
                    <span className="grid size-3.5 shrink-0 place-items-center">{command.icon}</span>
                    <span className="inline-flex h-4 items-center text-[var(--fs-label)] font-medium leading-none">{command.displayLabel || command.label}</span>
                </motion.button>
            </motion.span>
        );
    }

    return (
        <motion.span ref={ref} className={cn("relative block shrink-0", command.wide && "min-w-[var(--dock-precision-width)]")} style={{ width: itemSize, height: itemSize }}>
            {/* 放大项留在 Flex 流内，由布局推开邻项，保持 Aceternity Floating Dock 的空间关系。 */}
            <motion.button
                type="button"
                aria-label={command.label}
                title={nativeTitle}
                aria-expanded={command.expands ? command.active || undefined : undefined}
                aria-pressed={command.expands ? undefined : command.active || undefined}
                disabled={command.disabled}
                    className={cn("aceternity-dock-command group relative grid size-full place-items-center rounded-[var(--dock-item-radius)] border outline-none", command.quiet && "is-quiet", command.active && "is-active", command.prominent && "is-prominent", command.danger && "is-danger")}
                whileTap={motionEnabled && !command.disabled ? { scale: 0.92 } : undefined}
                transition={aceternityMotion.spring.dock}
                onMouseEnter={() => setHovered(true)}
                onMouseLeave={() => setHovered(false)}
                onFocus={(event) => setFocused(event.currentTarget.matches(":focus-visible"))}
                onBlur={() => setFocused(false)}
                onMouseDown={() => setFocused(false)}
                onClick={command.onClick}
            >
                <motion.span className={cn("grid place-items-center", command.wide && "w-full")} style={command.wide ? { height: iconSize } : { width: iconSize, height: iconSize }}>
                    {command.icon}
                </motion.span>
                <AnimatePresence>
                    {showTooltip ? <DockTooltip label={command.label} compact={compact} vertical={vertical} /> : null}
                </AnimatePresence>
            </motion.button>
        </motion.span>
    );
}

function DockSwitch({ entry, compact, showLabel, motionEnabled, metrics, vertical }: { entry: FloatingDockSwitch; compact: boolean; showLabel: boolean; motionEnabled: boolean; metrics: DockMetrics; vertical: boolean }) {
    const reducedMotion = useSafeReducedMotion();
    const [hoveredId, setHoveredId] = useState<string | null>(null);
    const [focusedId, setFocusedId] = useState<string | null>(null);
    const selectedIndex = Math.max(0, entry.options.findIndex((option) => option.value === entry.value));
    const touch = metrics.base >= 40;
    const slot = touch ? 32 : compact ? 24 : 26;
    const gap = touch ? 10 : compact ? 8 : 10;
    const padX = touch ? 7 : compact ? 6 : 7;
    const padY = touch ? 4 : 3;
    const forwardKey = vertical ? "ArrowDown" : "ArrowRight";
    const backwardKey = vertical ? "ArrowUp" : "ArrowLeft";
    const thumbOffset = selectedIndex * (slot + gap);

    return (
        <span
            role="radiogroup"
            aria-label={entry.label}
            aria-orientation={vertical ? "vertical" : "horizontal"}
            className={cn("aceternity-dock-switch relative flex shrink-0 items-center", vertical ? "self-center" : "self-end")}
            onKeyDown={(event) => {
                if (event.key !== forwardKey && event.key !== backwardKey) return;
                event.preventDefault();
                const direction = event.key === forwardKey ? 1 : -1;
                const next = entry.options[(selectedIndex + direction + entry.options.length) % entry.options.length];
                if (next) entry.onChange(next.value);
            }}
        >
            <span
                className={cn("aceternity-dock-switch-track relative inline-flex items-center", vertical && "flex-col")}
                style={{ gap, padding: vertical ? `${padX}px ${padY}px` : `${padY}px ${padX}px` }}
            >
                <motion.span
                    aria-hidden
                    className={cn("aceternity-dock-switch-thumb pointer-events-none absolute rounded-full", vertical ? "left-1/2" : "top-1/2")}
                    initial={false}
                    animate={vertical ? { x: "-50%", y: thumbOffset } : { x: thumbOffset, y: "-50%" }}
                    transition={reducedMotion || !motionEnabled ? { duration: 0 } : aceternityMotion.spring.dock}
                    style={vertical ? { width: slot, height: slot, top: padX } : { width: slot, height: slot, left: padX }}
                />
                {entry.options.map((option) => {
                    const checked = option.value === entry.value;
                    const showTooltip = !showLabel && (hoveredId === option.id || focusedId === option.id);
                    return (
                        <span key={option.id} className="relative">
                            <button
                                type="button"
                                role="radio"
                                aria-checked={checked}
                                aria-label={option.label}
                                title={!motionEnabled ? option.label : undefined}
                                className="aceternity-dock-switch-option relative z-[1] grid place-items-center rounded-full border-0 outline-none"
                                style={{ width: slot, height: slot }}
                                onMouseEnter={() => setHoveredId(option.id)}
                                onMouseLeave={() => setHoveredId((current) => current === option.id ? null : current)}
                                onFocus={(event) => {
                                    if (event.currentTarget.matches(":focus-visible")) setFocusedId(option.id);
                                }}
                                onBlur={() => setFocusedId((current) => current === option.id ? null : current)}
                                onMouseDown={() => setFocusedId(null)}
                                onClick={() => {
                                    if (!checked) entry.onChange(option.value);
                                }}
                            >
                                <span className={cn("grid place-items-center", touch ? "[&_svg]:size-4" : "[&_svg]:size-[15px]")}>{option.icon}</span>
                            </button>
                            <AnimatePresence>
                                {showTooltip ? <DockTooltip label={option.label} compact={compact} vertical={vertical} /> : null}
                            </AnimatePresence>
                        </span>
                    );
                })}
            </span>
        </span>
    );
}

/** 横排提示浮在按钮上方，竖排提示浮在按钮右侧——dx 左侧工具栏的可读性依赖右侧提示。 */
function DockTooltip({ label, compact, vertical }: { label: string; compact: boolean; vertical: boolean }) {
    return (
        <motion.span
            initial={vertical ? { opacity: 0, x: -6, scale: 0.94 } : { opacity: 0, y: 7, scale: 0.94 }}
            animate={vertical ? { opacity: 1, x: 0, scale: 1 } : { opacity: 1, y: 0, scale: 1 }}
            exit={vertical ? { opacity: 0, x: -4, scale: 0.96, transition: { duration: 0 } } : { opacity: 0, y: 4, scale: 0.96, transition: { duration: 0 } }}
            transition={{ duration: aceternityMotion.duration.instant, ease: aceternityMotion.easing.enter }}
            className={cn(
                "aceternity-dock-tooltip pointer-events-none absolute z-[var(--dock-tooltip-z)] whitespace-nowrap border font-medium shadow-xl backdrop-blur-xl",
                vertical ? "left-full top-1/2 ml-2 -translate-y-1/2" : "left-1/2 -translate-x-1/2",
                compact
                    ? cn("rounded-md px-1.5 py-0.5 text-[var(--fs-micro)]", !vertical && "-top-7")
                    : cn("rounded-md px-2 py-1 text-[var(--fs-tiny)]", !vertical && "-top-8"),
            )}
        >
            {label}
        </motion.span>
    );
}

function DockSeparator({ compact, labeled, vertical }: { compact: boolean; labeled: boolean; vertical: boolean }) {
    if (vertical) return <span aria-hidden className={cn("aceternity-dock-separator shrink-0 self-center", compact ? "my-0.5 h-px w-3.5" : "my-1 h-px w-5")} />;
    return <span aria-hidden className={cn("aceternity-dock-separator shrink-0 self-center", labeled ? "mx-1.5 h-6 w-px" : compact ? "mx-0.5 mb-0.5 h-3.5 w-px" : "mx-0.5 mb-0.5 h-4 w-px")} />;
}

function proximitySize(distance: number, base: number, magnified: number, range: number, enabled: boolean) {
    if (!enabled || !Number.isFinite(distance)) return base;
    const proximity = 1 - Math.min(Math.abs(distance) / range, 1);
    return base + (magnified - base) * proximity * proximity;
}
