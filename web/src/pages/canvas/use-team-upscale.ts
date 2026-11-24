import { withTeamAvailablePoints } from "@/components/team/team-available-points";
import { useCallback, useEffect, useRef, type Dispatch, type SetStateAction } from "react";
import { App } from "antd";

import { onStorageNamespaceChange } from "@/lib/user-scope";
import { queryGenerationTask, type GenerationTask } from "@/services/api/task-center";
import { assertCanvasSaveOwner, captureCanvasSaveOwner } from "@/services/canvas-backend-save-owner";
import { getTeamCanvasSession, requireCurrentTeamCanvasSession } from "@/services/team-canvas-session";
import type { CanvasConnection, CanvasNodeData } from "@/types/canvas";
import { confirmCanvasGeneration } from "./canvas-generation-preflight";
import { executeTeamUpscale, executeTeamUpscaleBatch, type TeamUpscaleEditorContent } from "./team-upscale-executor";

type TeamUpscaleOptions = {
    projectId: string;
    projectLoaded: boolean;
    nodesRef: { current: CanvasNodeData[] };
    connectionsRef: { current: CanvasConnection[] };
    setNodes: Dispatch<SetStateAction<CanvasNodeData[]>>;
    setConnections: Dispatch<SetStateAction<CanvasConnection[]>>;
    readLiveCanvasContent(): TeamUpscaleEditorContent;
    saveCanvasProject(options: { requireRemote: true }): Promise<boolean>;
    retrieveTaskResult(task: GenerationTask): Promise<void>;
};

export function useTeamUpscale(options: TeamUpscaleOptions) {
    const { modal } = App.useApp();
    const latest = useRef(options);
    latest.current = options;
    const lifetime = useRef(new AbortController());
    useEffect(() => {
        const controller = new AbortController();
        lifetime.current = controller;
        return () => controller.abort();
    }, [options.projectId, options.projectLoaded]);

    const startTeamUpscale = useCallback(async (processor: CanvasNodeData, source: CanvasNodeData) => {
        const initial = latest.current;
        const session = getTeamCanvasSession();
        if (!initial.projectLoaded || !session || session.canvasId !== initial.projectId) throw new Error("团队画布尚未就绪，请重新打开");
        const signal = lifetime.current.signal;
        const owner = captureCanvasSaveOwner();
        const assertCurrent = () => {
            signal.throwIfAborted();
            if (owner.team !== session) throw new DOMException("Aborted", "AbortError");
            assertCanvasSaveOwner(owner, session.canvasId);
            if (!latest.current.projectLoaded || latest.current.projectId !== initial.projectId) throw new DOMException("Aborted", "AbortError");
        };
        try {
            const result = await executeTeamUpscale({
                ...initial,
                session,
                processorNodeId: processor.id,
                sourceNodeId: source.id,
                signal,
                assertCurrent,
                confirm: (quote, guardSignal) => confirmCanvasGeneration(callbacks => modal.confirm({
                    title: "确认团队超分",
                    content: withTeamAvailablePoints(quote.pricing.mediaType === "video" ? `视频时长 ${quote.pricing.durationMs! / 1000} 秒，本次超分预计使用 ${quote.pricing.points} 积分。` : `本次超分预计使用 ${quote.pricing.points} 积分。`, quote.pricing.points),
                    okText: "确认超分",
                    cancelText: "取消",
                    centered: true,
                    ...callbacks,
                }), guardSignal),
            });
            assertCurrent();
            if (result.recovered) modal.info({ title: "已核对原超分操作", content: "原任务已同步，本次没有重新提交。", okText: "知道了", centered: true });
            else if (result.submitted) modal.info({ title: "团队超分已提交", content: "请在画布中查看任务状态和结果。", okText: "知道了", centered: true });
        } catch (error) {
            try {
                assertCurrent();
                modal.warning({ title: "团队超分提示", content: error instanceof Error ? error.message : "超分操作未完成，请稍后核对。", okText: "知道了", centered: true });
            } catch { /* The original canvas no longer owns this feedback. */ }
            throw error;
        }
    }, [modal]);

    const startTeamUpscaleBatch = useCallback(async (processor: CanvasNodeData, sources: CanvasNodeData[]) => {
        const initial = latest.current;
        const session = getTeamCanvasSession();
        if (!initial.projectLoaded || !session || session.canvasId !== initial.projectId) throw new Error("团队画布尚未就绪，请重新打开");
        const signal = lifetime.current.signal;
        const owner = captureCanvasSaveOwner();
        const assertCurrent = () => {
            signal.throwIfAborted();
            if (owner.team !== session) throw new DOMException("Aborted", "AbortError");
            assertCanvasSaveOwner(owner, session.canvasId);
            if (!latest.current.projectLoaded || latest.current.projectId !== initial.projectId) throw new DOMException("Aborted", "AbortError");
        };
        try {
            if (!processor?.id || !Array.isArray(sources) || sources.some(source => !source?.id)) throw new Error("请选择要超分的图片或视频素材");
            const result = await executeTeamUpscaleBatch({
                ...initial,
                session,
                processorNodeId: processor.id,
                sourceNodeIds: sources.map(source => source.id),
                signal,
                assertCurrent,
                confirm: (quote, guardSignal) => confirmCanvasGeneration(callbacks => modal.confirm({
                    title: "确认团队批量超分",
                    content: withTeamAvailablePoints(`${quote.items.map((item, index) => `${sources[index]?.title || `素材 ${index + 1}`}：${item.pricing.mediaType === "video" ? `${item.pricing.durationMs! / 1000} 秒，` : ""}${item.pricing.points} 积分`).join("；")}。本次共预留 ${quote.totalPoints} 积分。`, quote.totalPoints),
                    okText: "确认超分",
                    cancelText: "取消",
                    centered: true,
                    ...callbacks,
                }), guardSignal),
            });
            assertCurrent();
            if (result.recovered) modal.info({ title: "已核对原批量超分", content: "原批次任务已同步，本次没有重新提交。", okText: "知道了", centered: true });
            else if (result.submitted) modal.info({ title: "团队批量超分已提交", content: "请在画布中查看各任务状态和结果。", okText: "知道了", centered: true });
        } catch (error) {
            try {
                assertCurrent();
                modal.warning({ title: "团队批量超分提示", content: error instanceof Error ? error.message : "超分操作未完成，请稍后核对。", okText: "知道了", centered: true });
            } catch { /* The original canvas no longer owns this feedback. */ }
            throw error;
        }
    }, [modal]);

    const recoverTeamUpscaleNode = useCallback(async (node: CanvasNodeData) => {
        const initial = latest.current;
        const session = getTeamCanvasSession();
        if (!initial.projectLoaded || !session || session.canvasId !== initial.projectId) throw new Error("团队画布尚未就绪，请重新打开");
        const taskId = node.metadata?.taskId;
        if (!taskId) throw new Error("找不到原超分任务，请先核对原操作");
        const owner = captureCanvasSaveOwner();
        if (owner.team !== session) throw new DOMException("Aborted", "AbortError");
        const namespace = new AbortController();
        const stopWatchingScope = onStorageNamespaceChange(() => namespace.abort());
        const signal = AbortSignal.any([lifetime.current.signal, namespace.signal]);
        const check = () => {
            signal.throwIfAborted();
            requireCurrentTeamCanvasSession(session);
            assertCanvasSaveOwner(owner, session.canvasId);
            if (!latest.current.projectLoaded || latest.current.projectId !== initial.projectId) throw new DOMException("Aborted", "AbortError");
        };
        try {
            check();
            const task = await queryGenerationTask(taskId, { signal });
            check();
            if (task.id !== taskId || task.projectId !== session.canvasId || task.clientContext?.nodeId !== node.id) throw new Error("原任务与当前超分节点不一致，请先核对");
            await latest.current.retrieveTaskResult(task);
            check();
        } finally { stopWatchingScope(); }
    }, []);
    return { startTeamUpscale, startTeamUpscaleBatch, recoverTeamUpscaleNode };
}
