import { AnimatePresence, motion } from "motion/react";
import { useEffect, useRef, useState, type CSSProperties, type MouseEvent as ReactMouseEvent, type ReactNode } from "react";
import { Hand, Layers3, MousePointer2, ScanFace } from "lucide-react";

import { FloatingDock, type FloatingDockCommand, type FloatingDockEntry } from "@/components/ui/aceternity/floating-dock";
import { SpotlightSurface } from "@/components/ui/aceternity/spotlight-surface";
import { useCanvasOverlayLayer } from "@/components/canvas/canvas-overlay-layer";
import { CanvasCreateMenu, type CanvasCreateCommand } from "@/components/canvas/canvas-create-menu";
import { useCanvasCreateCommands } from "@/components/canvas/use-canvas-create-commands";
import { ToolbarSettingsModal } from "@/components/canvas/toolbars/toolbar-settings-modal";
import { CanvasAppearanceControls } from "@/components/canvas/canvas-appearance-controls";
import { CanvasShortcutsPopover } from "@/components/canvas/canvas-shortcuts-popover";
import { aceternityMotion } from "@/lib/aceternity-motion";
import { canvasDockStyle } from "@/lib/canvas/canvas-aceternity-style";
import type { CanvasAppearance } from "@/lib/canvas/canvas-appearance";
import type { CanvasWheelBehavior } from "@/lib/canvas/canvas-wheel";
import { canvasThemes, type CanvasBackgroundMode, type CanvasTheme } from "@/lib/canvas-theme";
import { defaultToolbarPrefs, readToolbarPrefs, resolveToolbarEntries, type ToolContext, type ToolbarHandlers, type ToolbarPrefs } from "@/lib/canvas/tool-registry";
import { useActiveTheme } from "@/stores/canvas/use-canvas-theme-store";
import type { CanvasNodeTypeId, CanvasToolMode, CanvasWorkspaceMode } from "@/types/canvas";
import { CanvasNodeType } from "@/types/canvas";

/** dx 左侧竖排把最常用的建节点动作直接暴露成按钮，其余类型仍走「添加节点」浮层。 */
const RAIL_CREATE_IDS: string[] = [CanvasNodeType.Video, CanvasNodeType.Image, CanvasNodeType.Text, CanvasNodeType.Script, CanvasNodeType.Audio, "folder"];

export function CanvasToolbar({
    selectedCount,
    libtvChrome = false,
    workspaceMode,
    canvasTool,
    onToolChange,
    isProjectLinked,
    canUndo,
    canRedo,
    appearance,
    backgroundMode,
    showImageInfo,
    onAddImage,
    onAddVideo,
    onAddAudio,
    onAddText,
    onChooseStyle,
    onAddScript,
    onAddFrame,
    onAddFolder,
    onAddDrawing,
    onAddExtensionNode,
    onAddWorkflow,
    onOpenDirector,
    onUndo,
    onRedo,
    onUpload,
    onDelete,
    onClear,
    onDeselect,
    onAppearanceChange,
    onSaveAppearanceDefault,
    onBackgroundModeChange,
    snapToGrid,
    onSnapToGridChange,
    showConnections,
    onShowConnectionsChange,
    wheelBehavior,
    onWheelBehaviorChange,
    onShowImageInfoChange,
    onOpenMyAssets,
    onOpenProjectCharacters,
    onOpenGenerationHistory,
    shortcutRequestNonce,
}: {
    selectedCount: number;
    /** 兼容 LibTV 视觉基线时，仅显示原版底部 Dock 的核心入口。 */
    libtvChrome?: boolean;
    workspaceMode: CanvasWorkspaceMode;
    canvasTool: CanvasToolMode;
    onToolChange: (tool: CanvasToolMode) => void;
    isProjectLinked: boolean;
    canUndo: boolean;
    canRedo: boolean;
    appearance: CanvasAppearance;
    backgroundMode: CanvasBackgroundMode;
    showImageInfo: boolean;
    onAddImage: () => void;
    onAddVideo: () => void;
    onAddAudio: () => void;
    onAddText: () => void;
    onChooseStyle: () => void;
    onAddScript: () => void;
    onAddFrame: () => void;
    onAddFolder: () => void;
    onAddDrawing: () => void;
    onAddExtensionNode: (type: CanvasNodeTypeId) => void;
    onAddWorkflow: () => void;
    onOpenDirector: () => void;
    onUndo: () => void;
    onRedo: () => void;
    onUpload: () => void;
    onDelete: () => void;
    onClear: () => void;
    onDeselect: () => void;
    onAppearanceChange: (appearance: CanvasAppearance) => void;
    onSaveAppearanceDefault: (appearance: CanvasAppearance) => void;
    onBackgroundModeChange: (mode: CanvasBackgroundMode) => void;
    snapToGrid: boolean;
    onSnapToGridChange: (enabled: boolean) => void;
    showConnections: boolean;
    onShowConnectionsChange: (visible: boolean) => void;
    wheelBehavior: CanvasWheelBehavior;
    onWheelBehaviorChange: (behavior: CanvasWheelBehavior) => void;
    onShowImageInfoChange: (show: boolean) => void;
    onOpenMyAssets: () => void;
    onOpenProjectCharacters: () => void;
    onOpenGenerationHistory: () => void;
    shortcutRequestNonce: number;
}) {
    const rootRef = useRef<HTMLDivElement>(null);
    // Keep the overlay-layer contract for focus ordering; the dedicated CSS
    // layer below lifts the dock above expanded node panels while staying below
    // the Agent drawer.
    const { bringToFront, zIndex } = useCanvasOverlayLayer("main-toolbar", "calc(var(--z-modal-overlay) + 10)");
    const dockRef = useRef<HTMLDivElement>(null);
    const colorTheme = useActiveTheme();
    const theme = canvasThemes[colorTheme];
    const [addOpen, setAddOpen] = useState(false);
    const [appearanceOpen, setAppearanceOpen] = useState(false);
    const [modeMenuOpen, setModeMenuOpen] = useState(false);
    const [settingsOpen, setSettingsOpen] = useState(false);
    const [shortcutsOpen, setShortcutsOpen] = useState(false);
    const lastShortcutRequest = useRef(shortcutRequestNonce);
    const [panelY, setPanelY] = useState(0);
    const [prefs, setPrefs] = useState<ToolbarPrefs | null>(() => readToolbarPrefs("main"));

    useEffect(() => {
        if (addOpen || modeMenuOpen || appearanceOpen || shortcutsOpen) bringToFront();
    }, [addOpen, modeMenuOpen, appearanceOpen, shortcutsOpen, bringToFront]);

    useEffect(() => {
        if (lastShortcutRequest.current === shortcutRequestNonce) return;
        lastShortcutRequest.current = shortcutRequestNonce;
        const button = dockRef.current?.querySelector<HTMLElement>('[aria-label="画布快捷键"]');
        if (button) setPanelY(getPanelY(dockRef.current, button));
        setAddOpen(false);
        setAppearanceOpen(false);
        setModeMenuOpen(false);
        setSettingsOpen(false);
        setShortcutsOpen(true);
    }, [shortcutRequestNonce]);

    // 设置面板关闭后重新读取偏好（用户可能调整了排序/显隐）
    useEffect(() => {
        if (!settingsOpen) setPrefs(readToolbarPrefs("main"));
    }, [settingsOpen]);

    const placePanel = (event: ReactMouseEvent<HTMLElement>) => setPanelY(getPanelY(dockRef.current, event.currentTarget));
    const runAddAction = (action: () => void) => {
        action();
        setAddOpen(false);
    };

    // 点击外部关闭浮层面板
    useEffect(() => {
        if (!addOpen && !modeMenuOpen && !appearanceOpen && !shortcutsOpen) return;
        const closeFloatingPanels = (event: PointerEvent) => {
            const target = event.target instanceof Node ? event.target : null;
            if (target && rootRef.current?.contains(target)) return;
            const element = event.target instanceof Element ? event.target : null;
            if (element?.closest(".ant-color-picker,.ant-popover")) return;
            setAddOpen(false);
            setModeMenuOpen(false);
            setAppearanceOpen(false);
            setShortcutsOpen(false);
        };
        document.addEventListener("pointerdown", closeFloatingPanels, true);
        return () => document.removeEventListener("pointerdown", closeFloatingPanels, true);
    }, [addOpen, modeMenuOpen, appearanceOpen, shortcutsOpen]);

    useEffect(() => {
        if (!shortcutsOpen) return;
        const closeOnEscape = (event: KeyboardEvent) => {
            if (event.key !== "Escape") return;
            event.preventDefault();
            event.stopPropagation();
            setShortcutsOpen(false);
            dockRef.current?.querySelector<HTMLButtonElement>('[aria-label="画布快捷键"]')?.focus();
        };
        window.addEventListener("keydown", closeOnEscape, true);
        return () => window.removeEventListener("keydown", closeOnEscape, true);
    }, [shortcutsOpen]);

    // Match LibTV's tool shortcuts. Ignore editable surfaces so typing a
    // prompt never changes the canvas interaction mode.
    useEffect(() => {
        const handleToolShortcut = (event: KeyboardEvent) => {
            if (event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return;
            const target = event.target instanceof HTMLElement ? event.target : null;
            if (target?.isContentEditable || target?.closest("input, textarea, select, [contenteditable='true']")) return;
            const key = event.key.toLowerCase();
            if (key !== "v" && key !== "h") return;
            event.preventDefault();
            onToolChange(key === "h" ? "move" : "box-select");
            setModeMenuOpen(false);
        };
        window.addEventListener("keydown", handleToolShortcut);
        return () => window.removeEventListener("keydown", handleToolShortcut);
    }, [onToolChange]);

    // 构建 handlers（主工具栏只需要部分回调，其余用 no-op 占位满足类型）
    const handlers: ToolbarHandlers = {
        onToolChange,
        onDeselect,
        onUndo,
        onRedo,
        onClear,
        onAddText,
        onAddImage,
        onAddVideo,
        onAddAudio,
        onAddScript,
        onAddFrame,
        onAddFolder,
        onAddDrawing,
        onAddExtensionNode,
        onAddWorkflow,
        onChooseStyle,
        onOpenDirector,
        onUpload,
        onOpenMyAssets,
        onOpenProjectCharacters,
        onOpenGenerationHistory,
        onOpenShortcuts: () => setShortcutsOpen((value) => !value),
        onBackgroundModeChange,
        onShowImageInfoChange,
        onToggleAddPanel: (event: ReactMouseEvent<HTMLElement>) => { placePanel(event); setShortcutsOpen(false); setAppearanceOpen(false); setModeMenuOpen(false); setSettingsOpen(false); setAddOpen((value) => !value); },
        onToggleAppearancePanel: (event: ReactMouseEvent<HTMLElement>) => { placePanel(event); setShortcutsOpen(false); setAddOpen(false); setModeMenuOpen(false); setSettingsOpen(false); setAppearanceOpen((value) => !value); },
        onToggleSettingsPanel: () => { setShortcutsOpen(false); setAddOpen(false); setAppearanceOpen(false); setModeMenuOpen(false); setSettingsOpen((value) => !value); },
        onDeleteSelected: onDelete,
        // 以下为多选/节点悬停工具栏回调，主工具栏不使用，用 no-op 占位
        onAlign: () => {}, onArrange: () => {}, onCreateStoryboard: () => {}, onCreateReferenceGroup: () => {}, onBatchConnect: () => {}, onMergeVideos: () => {},
        onNodeInfo: () => {}, onNodeDelete: () => {}, onNodeRetry: () => {}, onNodeEditText: () => {}, onNodeDecreaseFont: () => {}, onNodeIncreaseFont: () => {},
        onNodeToggleDialog: () => {}, onNodeAnnotate: () => {}, onNodeGenerateImage: () => {}, onNodeUpload: () => {}, onNodeDownload: () => {}, onNodeSaveAsset: () => {},
        onNodeMaskEdit: () => {}, onNodeEmotion: () => {}, onNodePortraitTexture: () => {}, onNodeCrop: () => {}, onNodeSplit: () => {}, onNodeUpscale: () => {},
        onNodeSuperResolve: () => {}, onNodeAngle: () => {}, onNodeViewImage: () => {}, onNodeExtractVideoFrames: () => {}, onNodeExtractAudioFromVideo: () => {}, onNodeTrimVideoSegments: () => {}, onNodeCropVideo: () => {}, onNodeDepthCapture: () => {}, onNodeSubtitles: () => {}, onNodeTimeline: () => {}, onNodeReversePrompt: () => {},
        onNodeToggleFreeResize: () => {}, onNodeToggleLocked: () => {}, onNodeCopyPrompt: () => {},
    } as ToolbarHandlers;

    const ctx: ToolContext = {
        selectedCount,
        selectedNodeTypes: new Set(),
        selectedVideoCount: 0,
        canvasTool,
        workspaceMode,
        isProjectLinked,
        canUndo,
        canRedo,
        extractingVideoFrames: false,
        extractingAudio: false,
        trimmingVideo: false,
        mergingVideos: false,
        addPanelOpen: addOpen,
        appearancePanelOpen: appearanceOpen,
        settingsPanelOpen: settingsOpen,
        handlers,
    };

    const resolvedMainItems = resolveToolbarEntries("main", ctx, prefs ?? defaultToolbarPrefs("main"));
    const libtvMainItems = resolvedMainItems;
    const mainItemsWithCanvasMode = libtvMainItems.map((item) => item.id === "tool-canvas-mode"
        ? createCanvasModeDockCommand(canvasTool, modeMenuOpen, (event) => {
            placePanel(event);
            setShortcutsOpen(false);
            setAddOpen(false);
            setAppearanceOpen(false);
            setSettingsOpen(false);
            setModeMenuOpen((value) => !value);
        })
        : item.id === "tool-shortcuts" ? {
            ...item,
            active: shortcutsOpen,
            expands: true,
            onClick: (event: ReactMouseEvent<HTMLButtonElement>) => {
                placePanel(event);
                setAddOpen(false);
                setAppearanceOpen(false);
                setModeMenuOpen(false);
                setSettingsOpen(false);
                setShortcutsOpen((value) => !value);
            },
        } : item);
    // 中央空白起点与左侧竖排共用同一份命令解析，避免素材类型和插件节点逐渐分叉。
    const createCommands = useCanvasCreateCommands(ctx, runAddAction);
    const railCreateItems: FloatingDockEntry[] = RAIL_CREATE_IDS.flatMap((id) => {
        const command = createCommands.find((item) => item.id === id);
        if (!command) return [];
        return [{
            kind: "command",
            id: `rail-create-${command.id}`,
            label: command.disabledReason ? `${command.label}（${command.disabledReason}）` : command.label,
            icon: command.icon,
            disabled: Boolean(command.disabledReason),
            onClick: command.onClick,
        }];
    });

    // 竖排顺序对齐 dx：当前工具 → 建节点 → 资源/视图。注册表里被用户隐藏或排序的
    // 命令仍然按 prefs 生效，这里只决定分组落位。
    const modeEntry = mainItemsWithCanvasMode.find((item) => item.id === "tool-canvas-mode-trigger");
    const addEntry = mainItemsWithCanvasMode.find((item) => item.id === "tool-add");
    const utilityEntries = trimSeparators(mainItemsWithCanvasMode.filter((item) => item.id !== "tool-add" && item.id !== "tool-canvas-mode-trigger"));
    const chromeEntries: FloatingDockEntry[] = libtvChrome ? [
        ...(mainItemsWithCanvasMode.some((item) => item.id === "tool-portrait-studio") ? [] : [{ kind: "command" as const, id: "tool-portrait-studio", label: "人像造型室", icon: <ScanFace />, onClick: onOpenProjectCharacters }]),
        { kind: "command", id: "tool-libtv-director", label: "TV Director", icon: <Layers3 />, onClick: onOpenDirector },
    ] : [];
    const tailEntries = [...utilityEntries, ...chromeEntries];
    const items: FloatingDockEntry[] = [
        ...(modeEntry ? [modeEntry, { kind: "separator" as const, id: "sep-rail-mode" }] : []),
        ...(addEntry ? [addEntry] : []),
        ...railCreateItems,
        ...(tailEntries.length ? [{ kind: "separator" as const, id: "sep-rail-utility" }, ...tailEntries] : []),
    ];

    return (
        <div ref={rootRef} data-onboarding="canvas-tools" data-canvas-no-zoom className="canvas-main-toolbar canvas-create-rail pointer-events-none absolute left-[var(--canvas-inset-x)] top-1/2 flex -translate-y-1/2 flex-col items-start" style={{ zIndex }} onPointerDownCapture={bringToFront} onFocusCapture={bringToFront}>
            {shortcutsOpen ? <CanvasShortcutsPopover theme={theme} /> : null}
            <AnimatePresence>
                {modeMenuOpen ? (
                    <CanvasModeMenu
                        canvasTool={canvasTool}
                        y={panelY}
                        onSelect={(tool) => {
                            onToolChange(tool);
                            setModeMenuOpen(false);
                        }}
                    />
                ) : null}
            </AnimatePresence>

            <AnimatePresence>
                {addOpen ? (
                    <AddNodeMenu
                        theme={theme}
                        commands={createCommands}
                    />
                ) : null}
            </AnimatePresence>

            {appearanceOpen ? (
                <div role="dialog" aria-label="画布外观" className="canvas-rail-panel pointer-events-auto absolute top-1/2 w-[288px] max-w-[calc(100vw_-_var(--canvas-rail-width)_-_48px)] -translate-y-1/2 overflow-y-auto rounded-[18px] border p-4 shadow-xl" style={{ background: theme.node.fill, borderColor: theme.toolbar.border, color: theme.node.text }} onWheel={(event) => event.stopPropagation()}>
                    <div className="text-sm font-semibold">画布外观</div>
                    <CanvasAppearanceControls appearance={appearance} backgroundMode={backgroundMode} colorTheme={colorTheme} theme={theme} onAppearanceChange={onAppearanceChange} onSaveAppearanceDefault={onSaveAppearanceDefault} onBackgroundModeChange={onBackgroundModeChange} snapToGrid={snapToGrid} onSnapToGridChange={onSnapToGridChange} showConnections={showConnections} onShowConnectionsChange={onShowConnectionsChange} wheelBehavior={wheelBehavior} onWheelBehaviorChange={onWheelBehaviorChange} />
                </div>
            ) : null}

            <FloatingDock
                ref={dockRef}
                items={items}
                size="libtv"
                orientation="vertical"
                className="canvas-floating-dock libtv-main-dock pointer-events-auto"
                style={{ ...canvasDockStyle(theme), background: theme.toolbar.panel, borderColor: theme.toolbar.border }}
            />

            <ToolbarSettingsModal open={settingsOpen} onClose={() => setSettingsOpen(false)} toolbar="main" />
        </div>
    );
}

/** 去掉首尾与连续分隔线——竖排重新分组后原来的分类边界会留下空隔断。 */
function trimSeparators(entries: FloatingDockEntry[]): FloatingDockEntry[] {
    const result: FloatingDockEntry[] = [];
    for (const entry of entries) {
        if (entry.kind === "separator") {
            if (!result.length || result[result.length - 1].kind === "separator") continue;
            result.push(entry);
            continue;
        }
        result.push(entry);
    }
    while (result.length && result[result.length - 1].kind === "separator") result.pop();
    return result;
}

export function createCanvasModeDockCommand(
    canvasTool: CanvasToolMode,
    open: boolean,
    onClick: NonNullable<FloatingDockCommand["onClick"]>,
): FloatingDockCommand {
    const grabbing = canvasTool === "move";
    return {
        kind: "command",
        id: "tool-canvas-mode-trigger",
        label: grabbing ? "抓手工具" : "移动",
        icon: grabbing ? <Hand /> : <MousePointer2 />,
        active: open,
        expands: true,
        onClick,
    };
}

export function CanvasModeMenu({ canvasTool, y, onSelect }: {
    canvasTool: CanvasToolMode;
    y: number;
    onSelect: (tool: CanvasToolMode) => void;
}) {
    const options: Array<{ tool: CanvasToolMode; label: string; shortcut: string; icon: ReactNode }> = [
        { tool: "box-select", label: "移动", shortcut: "V", icon: <MousePointer2 /> },
        { tool: "move", label: "抓手工具", shortcut: "H", icon: <Hand /> },
    ];
    const theme = canvasThemes[useActiveTheme()];
    return (
        <motion.div
            role="menu"
            aria-label="画布操作工具"
            initial={{ opacity: 0, scale: 0.96, x: -8 }}
            animate={{ opacity: 1, scale: 1, x: 0 }}
            exit={{ opacity: 0, scale: 0.96, x: -6, transition: { duration: 0.08 } }}
            transition={{ duration: aceternityMotion.duration.instant, ease: aceternityMotion.easing.enter }}
            className="canvas-mode-menu pointer-events-auto absolute left-[calc(var(--canvas-rail-width)+var(--canvas-rail-popover-gap))] z-[var(--dock-z-popover)] w-[224px] -translate-y-1/2 rounded-[18px] border p-2"
            style={{ top: y || "50%", transformOrigin: "left center", background: theme.spatial.elevated, borderColor: theme.toolbar.border, color: theme.node.text, "--mode-menu-hover": theme.toolbar.itemHover } as CSSProperties}
        >
            {options.map((option) => {
                const active = option.tool === canvasTool;
                return (
                    <button
                        key={option.tool}
                        type="button"
                        role="menuitemradio"
                        aria-checked={active}
                        className="canvas-mode-menu-item flex h-12 w-full items-center gap-3 rounded-[12px] px-3 text-left"
                        onClick={() => onSelect(option.tool)}
                    >
                        <span className="grid size-6 place-items-center [&_svg]:size-6" aria-hidden>{option.icon}</span>
                        <span className="flex-1 text-[15px] font-medium">{option.label}</span>
                        <kbd className="text-sm font-medium">{option.shortcut}</kbd>
                    </button>
                );
            })}
            <span className="canvas-mode-menu-caret" aria-hidden />
        </motion.div>
    );
}

function AddNodeMenu({ theme, commands }: {
    theme: CanvasTheme;
    commands: CanvasCreateCommand[];
}) {
    return (
        <motion.div initial={{ opacity: 0, scale: 0.97, x: -10 }} animate={{ opacity: 1, scale: 1, x: 0 }} exit={{ opacity: 0, scale: 0.97, x: -8 }} transition={{ duration: aceternityMotion.duration.panel, ease: aceternityMotion.easing.enter }} className="canvas-rail-panel pointer-events-auto absolute top-1/2 z-[var(--dock-z-popover)] w-[232px] max-w-[calc(100vw_-_var(--canvas-rail-width)_-_48px)] -translate-y-1/2 overflow-y-auto" style={{ transformOrigin: "left center" }}>
            <SpotlightSurface spotlightColor={theme.toolbar.itemHover} initial={{ opacity: 0, scale: 0.97 }} animate={{ opacity: 1, scale: 1 }} exit={{ opacity: 0, scale: 0.97, transition: { duration: 0 } }} transition={{ duration: aceternityMotion.duration.instant, ease: aceternityMotion.easing.enter }} className="canvas-create-menu-surface aceternity-floating-panel overflow-hidden rounded-[18px] border p-2 backdrop-blur-2xl" style={{ background: theme.node.fill, borderColor: theme.toolbar.border, color: theme.node.text }} onWheel={(event) => event.stopPropagation()}>
                <CanvasCreateMenu commands={commands} layout="list" />
            </SpotlightSurface>
        </motion.div>
    );
}

function getPanelY(dock: HTMLDivElement | null, target: HTMLElement) {
    if (!dock) return 0;
    const rootBox = dock.parentElement?.getBoundingClientRect() || dock.getBoundingClientRect();
    const box = target.getBoundingClientRect();
    return box.top - rootBox.top + box.height / 2;
}
