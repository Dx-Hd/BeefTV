import { App } from "antd";
import { canonicalize } from "json-canonicalize";
import { useCallback, useEffect, useRef, useState, type Dispatch, type SetStateAction } from "react";

import type { CanvasAppearance } from "@/lib/canvas/canvas-appearance";
import type { CanvasBackgroundMode } from "@/lib/canvas-theme";
import type { CanvasAssistantSession, CanvasConnection, CanvasNodeData } from "@/types/canvas";
import type { CanvasPageUiStoreHook } from "@/stores/canvas/use-canvas-page-ui-store";

export type CanvasHistorySnapshot = {
    nodes: CanvasNodeData[];
    connections: CanvasConnection[];
    chatSessions: CanvasAssistantSession[];
    activeChatId: string | null;
    canvasAppearance: CanvasAppearance;
    backgroundMode: CanvasBackgroundMode;
    showImageInfo: boolean;
};

type EntityChange<T> = {
    id: string;
    before?: T;
    after?: T;
};

type EntityPatch<T> = {
    changes: EntityChange<T>[];
    beforeOrder?: string[];
    afterOrder?: string[];
};

type ValuePatch<T> = {
    before: T;
    after: T;
};

type CanvasHistoryPatch = {
    nodes?: EntityPatch<CanvasNodeData>;
    connections?: EntityPatch<CanvasConnection>;
    chatSessions?: EntityPatch<CanvasAssistantSession>;
    activeChatId?: ValuePatch<string | null>;
    canvasAppearance?: ValuePatch<CanvasAppearance>;
    backgroundMode?: ValuePatch<CanvasBackgroundMode>;
    showImageInfo?: ValuePatch<boolean>;
};

type UseCanvasHistoryOptions = CanvasHistorySnapshot & {
    pageUi: CanvasPageUiStoreHook;
    projectId: string;
    projectLoaded: boolean;
    setNodes: Dispatch<SetStateAction<CanvasNodeData[]>>;
    setConnections: Dispatch<SetStateAction<CanvasConnection[]>>;
    setChatSessions: Dispatch<SetStateAction<CanvasAssistantSession[]>>;
    setActiveChatId: Dispatch<SetStateAction<string | null>>;
    applyCanvasAppearance: (appearance: CanvasAppearance) => void;
    setBackgroundMode: Dispatch<SetStateAction<CanvasBackgroundMode>>;
    setShowImageInfo: Dispatch<SetStateAction<boolean>>;
};

export function useCanvasHistory({
    pageUi,
    projectId,
    projectLoaded,
    nodes,
    connections,
    chatSessions,
    activeChatId,
    canvasAppearance,
    backgroundMode,
    showImageInfo,
    setNodes,
    setConnections,
    setChatSessions,
    setActiveChatId,
    applyCanvasAppearance,
    setBackgroundMode,
    setShowImageInfo,
}: UseCanvasHistoryOptions) {
    const { message } = App.useApp();
    const historyRef = useRef<{ past: CanvasHistoryPatch[]; future: CanvasHistoryPatch[] }>({ past: [], future: [] });
    const lastHistoryRef = useRef<CanvasHistorySnapshot | null>(null);
    const historyCommitTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
    const applyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
    const applyingHistoryRef = useRef(false);
    const historyPausedRef = useRef(false);
    const [historyState, setHistoryState] = useState({ canUndo: false, canRedo: false });

    const createHistorySnapshot = useCallback(
        (): CanvasHistorySnapshot => ({ nodes, connections, chatSessions, activeChatId, canvasAppearance, backgroundMode, showImageInfo }),
        [activeChatId, backgroundMode, canvasAppearance, chatSessions, connections, nodes, showImageInfo],
    );

    const clearCommitTimer = useCallback(() => {
        if (!historyCommitTimerRef.current) return;
        clearTimeout(historyCommitTimerRef.current);
        historyCommitTimerRef.current = null;
    }, []);

    const resetHistory = useCallback((snapshot: CanvasHistorySnapshot) => {
        clearCommitTimer();
        if (applyTimerRef.current) {
            clearTimeout(applyTimerRef.current);
            applyTimerRef.current = null;
        }
        historyRef.current = { past: [], future: [] };
        lastHistoryRef.current = snapshot;
        applyingHistoryRef.current = false;
        historyPausedRef.current = false;
        setHistoryState({ canUndo: false, canRedo: false });
    }, [clearCommitTimer]);

    const applyHistorySnapshot = useCallback((snapshot: CanvasHistorySnapshot) => {
        clearCommitTimer();
        applyingHistoryRef.current = true;
        lastHistoryRef.current = snapshot;
        setNodes(snapshot.nodes);
        setConnections(snapshot.connections);
        setChatSessions(snapshot.chatSessions);
        setActiveChatId(snapshot.activeChatId);
        applyCanvasAppearance(snapshot.canvasAppearance);
        setBackgroundMode(snapshot.backgroundMode);
        setShowImageInfo(snapshot.showImageInfo);
        pageUi.getState().setSelectedNodeIds(new Set());
        pageUi.getState().setSelectedConnectionId(null);
        pageUi.getState().setContextMenu(null);
        if (applyTimerRef.current) clearTimeout(applyTimerRef.current);
        applyTimerRef.current = setTimeout(() => {
            applyingHistoryRef.current = false;
            applyTimerRef.current = null;
            setHistoryState({ canUndo: historyRef.current.past.length > 0, canRedo: historyRef.current.future.length > 0 });
        });
    }, [pageUi, projectId, applyCanvasAppearance, clearCommitTimer, setActiveChatId, setBackgroundMode, setChatSessions, setConnections, setNodes, setShowImageInfo]);

    /**
     * 外部写入（内置助手回合、CLI/MCP 操作）投影到编辑器时，把结果当成新的历史基线。
     *
     * 三件事必须一起做，否则用户按 Ctrl+Z 会倒退外部刚写入的内容：
     * 1. 仍在防抖窗口内的本地编辑先按原样落成历史（只用合并前的编辑器状态，
     *    绝不把外部内容算成用户这次编辑）；
     * 2. 基线推进到合并后的快照，让后续渲染只记录真正的新编辑。
     */
    const adoptExternalSnapshot = useCallback((overrides: Pick<CanvasHistorySnapshot, "nodes" | "connections"> & Partial<Pick<CanvasHistorySnapshot, "chatSessions" | "activeChatId">>) => {
        if (historyCommitTimerRef.current) {
            clearTimeout(historyCommitTimerRef.current);
            historyCommitTimerRef.current = null;
            const last = lastHistoryRef.current;
            if (last) {
                const pendingPatch = createCanvasHistoryPatch(last, createHistorySnapshot());
                if (pendingPatch) historyRef.current.past = [...historyRef.current.past.slice(-49), pendingPatch];
            }
        }
        lastHistoryRef.current = { ...createHistorySnapshot(), ...overrides };
        historyRef.current.future = [];
        setHistoryState({ canUndo: historyRef.current.past.length > 0, canRedo: false });
    }, [createHistorySnapshot]);

    const flushPendingHistory = useCallback(() => {
        if (!historyCommitTimerRef.current || !lastHistoryRef.current) return;
        clearCommitTimer();
        const current = createHistorySnapshot();
        const patch = createCanvasHistoryPatch(lastHistoryRef.current, current);
        lastHistoryRef.current = current;
        if (patch) {
            historyRef.current.past = [...historyRef.current.past.slice(-49), patch];
            historyRef.current.future = [];
        }
    }, [clearCommitTimer, createHistorySnapshot]);

    const undoCanvas = useCallback(() => {
        flushPendingHistory();
        const patch = historyRef.current.past.at(-1);
        const current = lastHistoryRef.current;
        if (!patch || !current) return;
        const next = applyCanvasHistoryPatch(current, patch, "before");
        if (!next) { void message.warning("画布已被其他操作修改，无法安全撤销这一步"); return; }
        historyRef.current.past.pop();
        historyRef.current.future.push(patch);
        applyHistorySnapshot(next);
    }, [applyHistorySnapshot, flushPendingHistory, message]);

    const redoCanvas = useCallback(() => {
        flushPendingHistory();
        const patch = historyRef.current.future.at(-1);
        const current = lastHistoryRef.current;
        if (!patch || !current) return;
        const next = applyCanvasHistoryPatch(current, patch, "after");
        if (!next) { void message.warning("画布已被其他操作修改，无法安全重做这一步"); return; }
        historyRef.current.future.pop();
        historyRef.current.past.push(patch);
        applyHistorySnapshot(next);
    }, [applyHistorySnapshot, flushPendingHistory, message]);

    const getHistoryCleanupContext = useCallback(() => ({ history: historyRef.current, lastHistory: lastHistoryRef.current }), []);

    useEffect(() => {
        if (!projectLoaded || applyingHistoryRef.current || historyPausedRef.current) return;
        const next = createHistorySnapshot();
        const previous = lastHistoryRef.current;
        if (!previous || snapshotsShareReferences(previous, next)) return;

        clearCommitTimer();
        historyCommitTimerRef.current = setTimeout(() => {
            const current = createHistorySnapshot();
            const last = lastHistoryRef.current;
            if (!last) return;
            const patch = createCanvasHistoryPatch(last, current);
            historyCommitTimerRef.current = null;
            lastHistoryRef.current = current;
            if (!patch) return;
            historyRef.current.past = [...historyRef.current.past.slice(-49), patch];
            historyRef.current.future = [];
            setHistoryState({ canUndo: true, canRedo: false });
        }, 180);

        return clearCommitTimer;
    }, [clearCommitTimer, createHistorySnapshot, projectLoaded]);

    useEffect(() => () => {
        clearCommitTimer();
        if (applyTimerRef.current) clearTimeout(applyTimerRef.current);
    }, [clearCommitTimer]);

    return { adoptExternalSnapshot, getHistoryCleanupContext, historyPausedRef, historyState, redoCanvas, resetHistory, undoCanvas };
}

function snapshotsShareReferences(before: CanvasHistorySnapshot, after: CanvasHistorySnapshot) {
    return before.nodes === after.nodes
        && before.connections === after.connections
        && before.chatSessions === after.chatSessions
        && before.activeChatId === after.activeChatId
        && before.canvasAppearance === after.canvasAppearance
        && before.backgroundMode === after.backgroundMode
        && before.showImageInfo === after.showImageInfo;
}

export function createCanvasHistoryPatch(before: CanvasHistorySnapshot, after: CanvasHistorySnapshot): CanvasHistoryPatch | null {
    const patch: CanvasHistoryPatch = {};
    patch.nodes = createEntityPatch(before.nodes, after.nodes);
    patch.connections = createEntityPatch(before.connections, after.connections);
    patch.chatSessions = createEntityPatch(before.chatSessions, after.chatSessions);
    if (before.activeChatId !== after.activeChatId) patch.activeChatId = { before: before.activeChatId, after: after.activeChatId };
    if (before.canvasAppearance !== after.canvasAppearance) patch.canvasAppearance = { before: before.canvasAppearance, after: after.canvasAppearance };
    if (before.backgroundMode !== after.backgroundMode) patch.backgroundMode = { before: before.backgroundMode, after: after.backgroundMode };
    if (before.showImageInfo !== after.showImageInfo) patch.showImageInfo = { before: before.showImageInfo, after: after.showImageInfo };
    return Object.values(patch).some(Boolean) ? patch : null;
}

function createEntityPatch<T extends { id: string }>(before: T[], after: T[]): EntityPatch<T> | undefined {
    const beforeById = new Map(before.map((item) => [item.id, item]));
    const afterById = new Map(after.map((item) => [item.id, item]));
    const ids = new Set([...beforeById.keys(), ...afterById.keys()]);
    const changes: EntityChange<T>[] = [];
    ids.forEach((id) => {
        const beforeItem = beforeById.get(id);
        const afterItem = afterById.get(id);
        if (beforeItem !== afterItem) changes.push({ id, before: beforeItem, after: afterItem });
    });

    const beforeOrder = before.map((item) => item.id);
    const afterOrder = after.map((item) => item.id);
    const orderChanged = beforeOrder.length !== afterOrder.length || beforeOrder.some((id, index) => id !== afterOrder[index]);
    if (!changes.length && !orderChanged) return undefined;
    return {
        changes,
        beforeOrder: orderChanged ? beforeOrder : undefined,
        afterOrder: orderChanged ? afterOrder : undefined,
    };
}

export function applyCanvasHistoryPatch(snapshot: CanvasHistorySnapshot, patch: CanvasHistoryPatch, side: "before" | "after"): CanvasHistorySnapshot | null {
    const expected = side === "before" ? "after" : "before";
    if (!entityPatchMatches(snapshot.nodes, patch.nodes, expected) || !entityPatchMatches(snapshot.connections, patch.connections, expected) || !entityPatchMatches(snapshot.chatSessions, patch.chatSessions, expected)
        || (patch.activeChatId && !historyValuesEqual(snapshot.activeChatId, patch.activeChatId[expected]))
        || (patch.canvasAppearance && !historyValuesEqual(snapshot.canvasAppearance, patch.canvasAppearance[expected]))
        || (patch.backgroundMode && snapshot.backgroundMode !== patch.backgroundMode[expected])
        || (patch.showImageInfo && snapshot.showImageInfo !== patch.showImageInfo[expected])) return null;
    const next = {
        nodes: patch.nodes ? applyEntityPatch(snapshot.nodes, patch.nodes, side) : snapshot.nodes,
        connections: patch.connections ? applyEntityPatch(snapshot.connections, patch.connections, side) : snapshot.connections,
        chatSessions: patch.chatSessions ? applyEntityPatch(snapshot.chatSessions, patch.chatSessions, side) : snapshot.chatSessions,
        activeChatId: patch.activeChatId ? patch.activeChatId[side] : snapshot.activeChatId,
        canvasAppearance: patch.canvasAppearance ? patch.canvasAppearance[side] : snapshot.canvasAppearance,
        backgroundMode: patch.backgroundMode ? patch.backgroundMode[side] : snapshot.backgroundMode,
        showImageInfo: patch.showImageInfo ? patch.showImageInfo[side] : snapshot.showImageInfo,
    };
    return historyGraphIsValid(next.nodes, next.connections) ? next : null;
}

function historyValuesEqual(a: unknown, b: unknown) {
    if (a === b) return true;
    if (a == null || b == null) return false;
    return canonicalize(a) === canonicalize(b);
}

function entityPatchMatches<T extends { id: string }>(current: T[], patch: EntityPatch<T> | undefined, expected: "before" | "after") {
    if (!patch) return true;
    const byId = new Map(current.map((item) => [item.id, item]));
    if (!patch.changes.every((change) => historyValuesEqual(byId.get(change.id), change[expected]))) return false;
    const order = expected === "before" ? patch.beforeOrder : patch.afterOrder;
    if (!order) return true;
    const tracked = new Set(order);
    return historyValuesEqual(current.filter((item) => tracked.has(item.id)).map((item) => item.id), order.filter((id) => byId.has(id)));
}

function historyGraphIsValid(nodes: CanvasNodeData[], connections: CanvasConnection[]) {
    const byId = new Map(nodes.map((node) => [node.id, node]));
    if (byId.size !== nodes.length || connections.some((edge) => !byId.has(edge.fromNodeId) || !byId.has(edge.toNodeId))) return false;
    for (const node of nodes) {
        const visited = new Set([node.id]);
        let parentId = node.parentId;
        while (parentId) {
            const parent = byId.get(parentId);
            if (!parent || parent.type !== "frame" || visited.has(parentId)) return false;
            visited.add(parentId);
            parentId = parent.parentId;
        }
    }
    return true;
}

function applyEntityPatch<T extends { id: string }>(current: T[], patch: EntityPatch<T>, side: "before" | "after") {
    const byId = new Map(current.map((item) => [item.id, item]));
    patch.changes.forEach((change) => {
        const value = change[side];
        if (value) byId.set(change.id, value);
        else byId.delete(change.id);
    });

    const order = side === "before" ? patch.beforeOrder : patch.afterOrder;
    if (!order) return current.map((item) => byId.get(item.id)).filter((item): item is T => Boolean(item));
    const ordered = order.map((id) => byId.get(id)).filter((item): item is T => Boolean(item));
    const tracked = new Set(order);
    let next = 0;
    const result: T[] = [];
    // 外部加入的实体不在旧顺序中，保留它们当前的相对位置。
    for (const item of current) {
        if (!byId.has(item.id)) continue;
        if (tracked.has(item.id)) {
            if (next < ordered.length) result.push(ordered[next++]);
        } else result.push(byId.get(item.id)!);
    }
    result.push(...ordered.slice(next));
    return result;
}
