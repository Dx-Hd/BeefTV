import { useCallback, useEffect, useRef, useState, type Dispatch, type SetStateAction } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { App } from "antd";
import { startOperation } from "@/stores/use-operation-progress";

import { generationTaskNodeId } from "@/lib/canvas/canvas-generation-task-sync";
import { isEmbeddedRuntime } from "@/lib/embedded-runtime";
import { getActiveUserScope, onStorageNamespaceChange } from "@/lib/user-scope";
import { triggerAutoDownloadForCompletedTask } from "@/lib/auto-download-preference";
import { canRecoverTaskOutcome, readTaskOutcome } from "@/lib/task-outcome";
import { createCanvasGenerationRecoveryCoordinator, createRecoveryObserver, groupedImage, imageGroupProgress, matchesRecoveryReceipt, recoveryTargetUnchanged, restoreImageGroups } from "./canvas-generation-recovery";
export { createCanvasGenerationRecoveryCoordinator, subscribeCanvasGenerationRecoveryTasks, type CanvasGenerationRecoveryContext } from "./canvas-generation-recovery";
import { bindBackendCanvasGenerationResult, CanvasGenerationDurableAckError, CanvasGenerationMaterializationError, CanvasGenerationOutputMissingError } from "@/services/canvas-generation-consumer";
import { ensureCanvasNodeAsset, retryCanvasAssetSyncAfterRateLimit } from "@/services/project-asset-sync";
import { applyBatchState } from "./canvas-personal-batch";
import { listGenerationTasks, recoverTask, type GenerationTask } from "@/services/api/task-center";
import { teamActiveKey, watchTeamTaskStatuses } from "@/services/api/team-task-status";
import { useTaskDetails } from "@/hooks/use-task-details";
import { CanvasNodeType, type CanvasNodeData } from "@/types/canvas";
import { useCanvasStore, type CanvasProject } from "@/stores/canvas/use-canvas-store";
import { isLocalWorkspaceMode } from "@/services/workspace-mode";
import { canvasNodeNeedsGenerationRecovery, consumeGenerationRecoveryRestore, isGenerationRecoveryRestored, MISSING_GENERATION_TASK_IDENTITY_DETAILS } from "@/lib/canvas/canvas-project-generation";
import { generationFailureMetadata } from "@/lib/generation-error";
import { applyTeamUnsentRefundOutcome, canvasGenerationTaskNodes, canvasTaskFailureMetadata } from "./canvas-generation-failure";
import { runGenerationConsumer } from "@/services/generation-consumer-lifecycle";
import { consumeCanvasGenerationContinuation } from "./use-canvas-operation-history";
import { getTeamCanvasSession, requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import { teamCanvasGeneration } from "@/services/team-canvas-generation";
import { persistCanvasDocument, refreshLocalCanvasProjectIfChanged } from "@/services/local-workspace-repository";
import type { TeamGenerationCharge } from "@/services/api/team-member";
import { showTeamGenerationFeedback } from "./canvas-generation-preflight";

type CanvasGenerationRequest = {
    targetNodeId: string;
    originNodeId: string;
    runningNodeId: string;
    controller: AbortController;
};

type UseCanvasGenerationOptions = {
    projectId: string;
    domainProjectId?: string;
    projectLoaded: boolean;
    nodes: CanvasNodeData[];
    nodesRef: { current: CanvasNodeData[] };
    setNodes: Dispatch<SetStateAction<CanvasNodeData[]>>;
    readLiveCanvasContent(): Pick<CanvasProject, "nodes" | "connections" | "chatSessions" | "activeChatId">;
};

const NODE_STATUS_LOADING = "loading" as const;
const NODE_STATUS_SUCCESS = "success" as const;
const NODE_STATUS_ERROR = "error" as const;
const INTERRUPTED_GENERATION_DETAILS = "页面刷新后本地生成已中断，请重新生成。";

function recoveryTaskIdentity(node: CanvasNodeData) {
    return node.metadata?.taskId || node.metadata?.agentGenerationContinuation?.taskId || node.metadata?.taskClientOperationId || "";
}

export function projectTeamTextNodeStatus(nodes: CanvasNodeData[], task: GenerationTask) {
    if (task.type !== "canvas_team_text" || !["failed", "cancelled"].includes(task.status) || !task.outcome) return nodes;
    let changed = false;
    const result = nodes.map((node) => {
        if (node.id !== task.clientContext?.nodeId || node.type !== CanvasNodeType.Text || node.metadata?.taskId !== task.id || node.metadata.content) return node;
        const details = task.outcome?.phase === "retrievable" ? "原文本任务仍在核对，请勿重新生成" : task.error || (task.status === "cancelled" ? "文本任务已取消" : "文本任务失败");
        if (node.metadata.status === "error" && node.metadata.taskStatus === task.status && node.metadata.errorDetails === details && JSON.stringify(node.metadata.taskOutcome) === JSON.stringify(task.outcome)) return node;
        changed = true;
        return { ...node, metadata: { ...node.metadata, status: "error" as const, taskStatus: task.status, taskOutcome: task.outcome, errorDetails: details } };
    });
    return changed ? result : nodes;
}

export async function applyTeamCanvasTextResult(input: {
    session: TeamCanvasSession;
    task: GenerationTask;
    nodesRef: { current: CanvasNodeData[] };
    setNodes: Dispatch<SetStateAction<CanvasNodeData[]>>;
    persist?: typeof persistCanvasDocument;
    assertCurrent?: () => void;
}) {
    const { session, task, nodesRef, setNodes } = input;
    input.assertCurrent?.();
    requireCurrentTeamCanvasSession(session);
    if (!session.auth.member.active || session.auth.member.role === "viewer" || task.type !== "canvas_team_text" || task.projectId !== session.canvasId || task.status !== "succeeded" || typeof task.textDraft !== "string" || !task.textDraft.trim()) throw new Error("团队文本结果尚未确认");
    const matches = nodesRef.current.filter((node) => node.id === task.clientContext?.nodeId && node.type === CanvasNodeType.Text && node.metadata?.taskId === task.id);
    if (matches.length !== 1) throw new Error("文本任务已不属于当前节点，请先核对");
    const current = matches[0];
    if (current.metadata?.content && current.metadata.content !== task.textDraft) throw new Error("文本节点已有其他内容，未覆盖；可继续取回原结果");
    const apply = (nodes: CanvasNodeData[]) => nodes.map((node) => node.id === current.id && node.type === CanvasNodeType.Text && node.metadata?.taskId === task.id && (!node.metadata.content || node.metadata.content === task.textDraft) ? { ...node, metadata: { ...node.metadata, content: task.textDraft, teamTextResultTaskId: task.id, status: "success" as const, taskStatus: "succeeded" as const, taskOutcome: { phase: "ready" as const, regenerate: "allowed" as const, reason: "result_ready" }, errorDetails: undefined } } : node);
    await (input.persist || persistCanvasDocument)(session.canvasId, { nodes: apply(nodesRef.current) });
    input.assertCurrent?.();
    requireCurrentTeamCanvasSession(session);
    nodesRef.current = apply(nodesRef.current);
    setNodes(apply);
}

// 恢复器对一个节点的认领：只有认领还在、节点仍是认领时的任务身份，恢复结果才写回这个节点。
type GenerationRecoveryClaim = { node: CanvasNodeData; identity: string; observedId?: string };


export async function recoverCanvasGenerationTaskNode(input: {
    projectId: string;
    node: CanvasNodeData;
    completed: GenerationTask;
    continuationOnly: boolean;
    nodesRef: { current: CanvasNodeData[] };
    setNodes: Dispatch<SetStateAction<CanvasNodeData[]>>;
    applyGenerationTaskResult: (nodeId: string, task: GenerationTask) => Promise<void>;
    signal: AbortSignal;
    isCurrentProject?: () => boolean;
    consumeContinuation?: typeof consumeCanvasGenerationContinuation;
}) {
    const isCurrentProject = () => !input.signal.aborted && (input.isCurrentProject?.() ?? true);
    if (!isCurrentProject()) return;
    const consumeContinuation = input.consumeContinuation ?? consumeCanvasGenerationContinuation;
    try {
        if (input.completed.projectId && input.completed.projectId !== input.projectId) throw new Error("生成任务不属于当前画布");
        if (!isCurrentProject()) return;
        if (input.completed.status === "failed" || input.completed.status === "cancelled") {
            throw new Error(input.completed.error || (input.completed.status === "cancelled" ? "任务已取消" : "任务失败"));
        }
        if (!input.continuationOnly) {
            if (!isCurrentProject()) return;
            await input.applyGenerationTaskResult(input.node.id, input.completed);
        }
        if (!isCurrentProject()) return;
        const continuation = input.nodesRef.current.find((item) => item.id === input.node.id)?.metadata?.agentGenerationContinuation ?? input.node.metadata?.agentGenerationContinuation;
        if (continuation?.status === "pending" && continuation.taskId === input.completed.id) {
            await consumeContinuation(
                input.completed,
                continuation,
                (nextContinuation) => {
                    if (!isCurrentProject()) return;
                    input.setNodes((current) =>
                        current.map((item) =>
                            item.id === input.node.id
                                ? {
                                      ...item,
                                      metadata: {
                                          ...item.metadata,
                                          agentGenerationContinuation: nextContinuation,
                                          ...(nextContinuation.effectKey
                                              ? {
                                                    generationEffectKeys: Array.from(new Set([...(item.metadata?.generationEffectKeys || []), nextContinuation.effectKey])),
                                                }
                                              : {}),
                                      },
                                  }
                                : item,
                        ),
                    );
                },
                { projectId: input.projectId, nodeId: input.node.id, nodesRef: input.nodesRef, setNodes: input.setNodes },
                input.signal,
            );
        }
    } catch (error) {
        if (!isCurrentProject() || (error instanceof Error && error.name === "AbortError")) return;
        const failure = canvasTaskFailureMetadata(input.completed, input.nodesRef.current.find((item) => item.id === input.node.id)?.metadata || input.node.metadata, error);
        input.setNodes((current) =>
            current.map((item) =>
                item.id === input.node.id
                    ? {
                          ...item,
                          metadata: {
                              ...item.metadata,
                              status: input.continuationOnly ? item.metadata?.status : NODE_STATUS_ERROR,
                              ...(input.continuationOnly ? {} : failure),
                              ...(item.metadata?.agentGenerationContinuation?.status === "pending"
                                  ? {
                                        agentGenerationContinuation: { ...item.metadata.agentGenerationContinuation, status: "failed" as const },
                                    }
                                  : {}),
                          },
                      }
                    : item,
            ),
        );
    }
}

export function useCanvasGeneration({ projectId, domainProjectId, projectLoaded, nodes, nodesRef, setNodes, readLiveCanvasContent }: UseCanvasGenerationOptions) {
    const { message, modal } = App.useApp();
    const queryClient = useQueryClient();
    const generationRequestsRef = useRef(new Map<string, CanvasGenerationRequest>());
    // 正在恢复的节点及其认领：同一节点同一任务同时只交给恢复器一次；新认领或新请求会顶掉旧认领。
    const recoveringNodesRef = useRef(new Map<string, GenerationRecoveryClaim>());
    const lateRecoveryRef = useRef<(() => void) | null>(null);
    const resumeImagesRef = useRef<((targets: CanvasNodeData[]) => Promise<void>) | null>(null);
    const autoSavedTaskIdsRef = useRef(new Set<string>());
    const consumerControllerRef = useRef(new AbortController());
    const projectIdRef = useRef(projectId);
    projectIdRef.current = projectId;
    const recoveryCoordinatorRef = useRef<ReturnType<typeof createCanvasGenerationRecoveryCoordinator> | null>(null);
    if (!recoveryCoordinatorRef.current) recoveryCoordinatorRef.current = createCanvasGenerationRecoveryCoordinator();
    const [runningNodeId, setRunningNodeId] = useState<string | null>(null);
    const [taskDetail, setTaskDetail] = useState<GenerationTask | null>(null);
    const [retrievingTaskId, setRetrievingTaskId] = useState<string | null>(null);
    const [teamNamespaceVersion, setTeamNamespaceVersion] = useState(0);
    const retrievalRef = useRef<object | null>(null);
    const taskDetailQuery = useTaskDetails(taskDetail?.id, projectId);
    const localMode = isLocalWorkspaceMode();

    useEffect(() => setTaskDetail(null), [projectId]);
    useEffect(() => onStorageNamespaceChange(() => setTeamNamespaceVersion((version) => version + 1)), []);

    useEffect(() => {
        const team = getTeamCanvasSession();
        if (!projectLoaded || !team || team.canvasId !== projectId) return;
        const controller = new AbortController();
        consumerControllerRef.current = controller;
        const scope = getActiveUserScope();
        const expected = isEmbeddedRuntime() ? `embedded-workspace-v1:${team.scope}` : team.scope;
        if (scope !== expected) { controller.abort(); return; }
        const stopWatchingScope = onStorageNamespaceChange(() => controller.abort());
        const assertCurrent = () => {
            controller.signal.throwIfAborted();
            requireCurrentTeamCanvasSession(team);
            if (getActiveUserScope() !== scope) throw new DOMException("Aborted", "AbortError");
        };
        let recoveryDialog: { destroy: () => void } | undefined;
        const syncRecovery = async (session: TeamCanvasSession, charges: TeamGenerationCharge[], check: () => void) => {
            const { syncTeamStoryboardFirstFrameRecovery } = await import("./team-canvas-first-frame-video");
            check();
            await syncTeamStoryboardFirstFrameRecovery(session, charges, readLiveCanvasContent, check);
        };
        if (team.auth.member.active && team.auth.member.role !== "viewer") {
            void (async () => {
                assertCurrent();
                const { restoreTeamUpscaleBatch, restoreTeamUpscale, syncTeamUpscaleReceipts, syncTeamUpscaleReceipt } = await import("./team-upscale-executor");
                assertCurrent();
                const batch = await restoreTeamUpscaleBatch(team, (_document, charges, check) => syncTeamUpscaleReceipts(team, charges, readLiveCanvasContent, check), { signal: controller.signal, assertCurrent });
                assertCurrent();
                const upscale = await restoreTeamUpscale(team, (_document, charge, check) => syncTeamUpscaleReceipt(team, charge, readLiveCanvasContent, check), { signal: controller.signal, assertCurrent });
                assertCurrent();
                const charges = await teamCanvasGeneration.restore(team, async (_document, items) => syncRecovery(team, items, assertCurrent));
                assertCurrent();
                return batch || upscale || charges.length > 0;
            })().then((recovered) => {
                if (!controller.signal.aborted && getTeamCanvasSession() === team && recovered) recoveryDialog = modal.info({ title: "已核对原生成操作", content: "已恢复上次团队生成，请查看画布任务状态；本次没有重新生成。", okText: "知道了", centered: true });
            }).catch((error: unknown) => {
                if (!controller.signal.aborted && getTeamCanvasSession() === team) recoveryDialog = showTeamGenerationFeedback(modal, team, error, "原生成操作尚未确认，请稍后核对，暂勿重新生成。", "原生成操作待核对", syncRecovery);
            });
        }
        watchTeamTaskStatuses(team, () => nodesRef.current, controller.signal, async status => {
            assertCurrent();
            queryClient.setQueryData(teamActiveKey(team), status.active);
            const revision = useCanvasStore.getState().openProject(projectId)?.revision;
            if (status.canvasRevision > (revision ?? 0)) {
                await refreshLocalCanvasProjectIfChanged(projectId, assertCurrent);
                assertCurrent();
            }
            const canEdit = team.auth.member.active && team.auth.member.role !== "viewer";
            for (const task of status.textUpdates()) {
                // 媒体失败结论由服务端写入画布，只单独处理本次更新的文本任务。
                const apply = (current: CanvasNodeData[]) => canEdit
                    ? projectTeamTextNodeStatus(current, task)
                    : applyTeamUnsentRefundOutcome(current, task);
                const next = apply(nodesRef.current);
                if (next !== nodesRef.current) {
                    nodesRef.current = next;
                    setNodes(apply);
                }
                if (!canEdit || task.status !== "succeeded" || task.outcome?.phase !== "retrievable" || task.outcome.reason !== "delivery_pending") continue;
                try {
                    const recovered = await recoverTask(task.id, { signal: controller.signal });
                    assertCurrent();
                    await applyTeamCanvasTextResult({ session: team, task: recovered, nodesRef, setNodes, assertCurrent });
                } catch {
                    assertCurrent();
                    // 保留原任务，后续仍能取回。
                }
            }
        });
        return () => { controller.abort(); stopWatchingScope(); recoveryDialog?.destroy(); };
    }, [modal, nodesRef, projectId, projectLoaded, queryClient, readLiveCanvasContent, setNodes, teamNamespaceVersion]);

    const startGenerationRequest = useCallback((targetNodeId: string, originNodeId: string, runningId = originNodeId, controller = new AbortController()) => {
        const previous = generationRequestsRef.current.get(targetNodeId);
        if (previous?.controller !== controller) previous?.controller.abort();
        // 用户在这些节点上开始了新请求：之前的恢复不再拥有它们，旧任务的结果不会写回。
        [targetNodeId, originNodeId, runningId].forEach((id) => recoveringNodesRef.current.delete(id));
        generationRequestsRef.current.set(targetNodeId, { targetNodeId, originNodeId, runningNodeId: runningId, controller });
        return controller;
    }, []);

    const finishGenerationRequest = useCallback((targetNodeId: string, controller: AbortController) => {
        const request = generationRequestsRef.current.get(targetNodeId);
        if (request?.controller === controller) generationRequestsRef.current.delete(targetNodeId);
    }, []);

    const openNodeTaskDetails = useCallback(
        async (node: CanvasNodeData) => {
            const taskId = node.metadata?.taskId;
            if (!taskId) return;
            setTaskDetail({
                id: taskId,
                type: "",
                status: (node.metadata?.taskStatus as GenerationTask["status"]) || "running",
                stage: node.metadata?.taskStage,
                progress: node.metadata?.taskProgress,
                prompt: node.metadata?.prompt || "",
                attempts: 1,
                createdAt: node.metadata?.taskCreatedAt || new Date().toISOString(),
                updatedAt: node.metadata?.taskUpdatedAt || new Date().toISOString(),
            });
        },
        [],
    );

    const bindGenerationTask = useCallback(
        (targetNodeId: string, task: GenerationTask, owns?: (node: CanvasNodeData) => boolean) => {
            if (projectIdRef.current !== projectId) return;
            const current = task.type === "canvas_image" || nodesRef.current.some((node) => node.id === targetNodeId)
                ? nodesRef.current
                : useCanvasStore.getState().openProject(projectId)?.nodes ?? nodesRef.current;
            const update = (nodes: CanvasNodeData[]) => {
                if (!owns) return canvasGenerationTaskNodes(nodes, targetNodeId, task);
                // 共享原单的候选各自核对归属，即使收到失败回执也不能覆盖已手动替换的同组节点。
                const target = nodes.find(n => n.id === targetNodeId);
                if (!target || !owns(target)) return nodes;
                const [updated] = canvasGenerationTaskNodes([target], targetNodeId, task);
                return target === updated ? nodes : nodes.map(n => n === target ? updated : n);
            };
            const next = update(current);
            if (next === current) return;
            // 成功终态可能在同一轮到达；消费结果前就要让保存器看见 taskId。
            useCanvasStore.getState().updateProject(projectId, { nodes: next });
            nodesRef.current = next;
            // A receipt can share a React batch with another node's recovery.
            // Apply it to the queued state too, so that update is not replaced
            // by the earlier nodesRef snapshot.
            setNodes(current => projectIdRef.current === projectId ? update(current) : current);
        },
        [nodesRef, projectId, setNodes],
    );

    const saveGeneratedAsset = useCallback(
        async (node: CanvasNodeData, taskId: string, signal?: AbortSignal) => {
            const result = await retryCanvasAssetSyncAfterRateLimit(() => ensureCanvasNodeAsset({ canvasId: projectId, domainProjectId, node, source: "canvas-generation", taskId, signal }), { signal });
            setNodes((current) => current.map((item) => (item.id === node.id ? { ...item, metadata: { ...item.metadata, assetId: result.assetId } } : item)));
            if (domainProjectId) await queryClient.invalidateQueries({ queryKey: ["project", domainProjectId] });
        },
        [domainProjectId, projectId, queryClient, setNodes],
    );

    const applyGenerationTaskResult = useCallback(
        async (nodeId: string, task: GenerationTask, isNodeOwned: () => boolean = () => true) => {
            const capturedCanvasId = projectId;
            const controller = consumerControllerRef.current;
            const isCurrentCanvas = () => projectIdRef.current === capturedCanvasId && !controller.signal.aborted && isNodeOwned();
            if (!isCurrentCanvas()) throw new DOMException("The canvas operation was abandoned", "AbortError");
            const team = getTeamCanvasSession();
            if (team) {
                if (team.canvasId !== capturedCanvasId || task.projectId !== capturedCanvasId || task.outcome?.phase !== "ready") throw new Error("团队任务结果尚未就绪，请继续核对");
                await refreshLocalCanvasProjectIfChanged(capturedCanvasId);
                requireCurrentTeamCanvasSession(team);
                const node = useCanvasStore.getState().openProject(capturedCanvasId)?.nodes.find((item) => item.id === nodeId && item.metadata?.taskId === task.id);
                if (!node?.metadata?.storageKey) throw new Error("团队结果尚未同步到画布，请稍后重试");
                return;
            }
            if (task.status !== "succeeded") {
                const outcome = readTaskOutcome(task);
                if (canRecoverTaskOutcome(outcome) && isCurrentCanvas()) {
                    setNodes((current) => current.map((node) => (node.id === nodeId ? { ...node, metadata: { ...node.metadata, taskOutcome: outcome } } : node)));
                }
                throw new Error(task.error || (task.status === "cancelled" ? "任务已取消" : "任务失败"));
            }
            let saving: ReturnType<typeof startOperation> | undefined;
            try {
                await bindBackendCanvasGenerationResult({
                    canvasId: capturedCanvasId,
                    nodeId,
                    task,
                    outputIndex: nodesRef.current.find((node) => node.id === nodeId)?.metadata?.taskOutputIndex ?? 0,
                    signal: controller.signal,
                    isCurrent: isCurrentCanvas,
                    isNodeOwned,
                    nodesRef,
                    setNodes,
                    onPhaseChange: task.type === "canvas_video" ? (phase) => {
                        saving?.dismiss();
                        saving = undefined;
                        if (phase !== "saving" || !isCurrentCanvas()) return;
                        saving = startOperation("保存生成结果", { target: { projectId: capturedCanvasId, nodeId, taskId: task.id }, detail: "正在保存视频并更新画布" });
                        saving.update({ phase: "processing" });
                    } : undefined,
                });
                if (!isCurrentCanvas()) throw new DOMException("The canvas operation was abandoned", "AbortError");
                const boundNode = nodesRef.current.find((node) => node.id === nodeId);
                if (boundNode && (boundNode.type === CanvasNodeType.Image || boundNode.type === CanvasNodeType.Video || boundNode.type === CanvasNodeType.Audio) && boundNode.metadata?.content) {
                    const outputIdx = boundNode.metadata?.taskOutputIndex;
                    const downloadTaskId = typeof outputIdx === "number" && outputIdx > 0 ? `${task.id}:${outputIdx}` : task.id;
                    const mediaType = boundNode.type === CanvasNodeType.Video ? "video" : boundNode.type === CanvasNodeType.Audio ? "audio" : "image";
                    void triggerAutoDownloadForCompletedTask({
                        taskId: downloadTaskId,
                        url: boundNode.metadata.content,
                        storageKey: boundNode.metadata.storageKey,
                        title: boundNode.title,
                        mediaType,
                        mimeType: boundNode.metadata.mimeType,
                    });
                }
            } catch (error) {
                if (error instanceof Error && error.name === "AbortError") throw error;
                throw error instanceof CanvasGenerationDurableAckError || error instanceof CanvasGenerationMaterializationError || error instanceof CanvasGenerationOutputMissingError ? error : new CanvasGenerationDurableAckError(error);
            } finally {
                saving?.dismiss();
            }
        },
        [nodesRef, projectId, setNodes],
    );

    // 本次会话的生成请求已经有自己的消费者，后台恢复不再接手。
    const isLiveRequestNode = useCallback((nodeId: string) => Array.from(generationRequestsRef.current.values()).some((request) => request.targetNodeId === nodeId || request.originNodeId === nodeId || request.runningNodeId === nodeId), []);

    const retrieveTaskResult = useCallback(async (task: GenerationTask) => {
        if (retrievalRef.current) return;
        const retrieval = {};
        retrievalRef.current = retrieval;
        const signal = consumerControllerRef.current.signal;
        const team = getTeamCanvasSession();
        const originalTargets = nodesRef.current.filter(n => n.metadata?.taskId === task.id && !groupedImage(n));
        setRetrievingTaskId(task.id);
        try {
            const recoveredTask = await recoverTask(task.id, { signal });
            if (signal.aborted) return;
            if (!team && (recoveredTask.id !== task.id || (recoveredTask.projectId && recoveredTask.projectId !== projectId))) {
                throw new Error("取回回执与原任务不符，请核对生成历史");
            }
            await queryClient.cancelQueries({ queryKey: ["task-details", projectId, task.id] });
            if (signal.aborted) return;
            queryClient.setQueryData(["task-details", projectId, task.id], (current: { task: GenerationTask; logs: unknown[] } | undefined) => ({ task: recoveredTask, logs: current?.logs ?? [] }));
            if (team) {
                const assertCurrent = () => { signal.throwIfAborted(); requireCurrentTeamCanvasSession(team); };
                assertCurrent();
                if (recoveredTask.type === "canvas_team_text") {
                    await refreshLocalCanvasProjectIfChanged(projectId, assertCurrent);
                    await applyTeamCanvasTextResult({ session: team, task: recoveredTask, nodesRef, setNodes, assertCurrent });
                    assertCurrent();
                    modal.info({ title: "原任务结果", content: "已取回原文本结果，未重新生成。", okText: "知道了", centered: true });
                } else {
                    await refreshLocalCanvasProjectIfChanged(projectId, assertCurrent);
                    assertCurrent();
                    modal.info({ title: "原任务结果", content: recoveredTask.outcome?.phase === "ready" ? "已同步原任务结果，未重新生成。" : "原任务仍在处理中，请稍后查看结果。", okText: "知道了", centered: true });
                }
            } else if (recoveredTask.type === "canvas_image" && recoveredTask.id === task.id) {
                const targets = originalTargets.filter(node => !node.metadata?.content && !node.metadata?.storageKey
                    && matchesRecoveryReceipt(node, recoveredTask, projectId));
                if (!targets.length || !resumeImagesRef.current) throw new Error("原目标已变化，请在生成历史中查看");
                // /recover 只受理一次；即使回执仍是 queued，也由同一观察器等候并按序号分别交付。
                await resumeImagesRef.current(targets);
                if (signal.aborted) return;
                const restored = targets.filter(target => nodesRef.current.some(node => node.id === target.id
                    && node.metadata?.taskId === task.id && node.metadata.status === "success" && node.metadata.storageKey));
                if (restored.length === targets.length) message.success("已取回原图片结果，未重新生成");
                else message.info("部分候选尚未写入，请查看对应节点和生成历史");
            } else if (recoveredTask.status === "succeeded" || readTaskOutcome(recoveredTask)?.phase === "ready") {
                const node = nodesRef.current.find((item) => item.metadata?.taskId === task.id);
                if (!node) throw new Error("视频已取回，请在生成历史中查看");
                await applyGenerationTaskResult(node.id, recoveredTask);
                if (signal.aborted) return;
                message.success("视频已取回并放回画布，未重新生成");
            } else {
                message.info("原任务仍在处理中，请稍后再取回结果");
            }
            void queryClient.invalidateQueries({ queryKey: ["task-details", projectId, task.id] });
        } catch (error) {
            if (!signal.aborted) {
                const content = error instanceof Error ? error.message : "暂时无法取回结果，请稍后再试";
                if (team) modal.warning({ title: "原任务结果待核对", content, okText: "知道了", centered: true });
                else message.error(content);
            }
        } finally {
            if (retrievalRef.current === retrieval) {
                retrievalRef.current = null;
                setRetrievingTaskId(null);
            }
        }
    }, [applyGenerationTaskResult, message, modal, nodesRef, projectId, queryClient, setNodes]);

    const selectRecoveryNodes = useCallback(
        (candidates: CanvasNodeData[]) =>
            candidates.filter((node) => {
                if (!canvasNodeNeedsGenerationRecovery(node) || isLiveRequestNode(node.id)) return false;
                const identity = recoveryTaskIdentity(node);
                const existing = recoveringNodesRef.current.get(node.id);
                return !existing || (existing.identity !== identity && existing.observedId !== identity)
                    || !recoveryTargetUnchanged(existing.node, node);
            }),
        [isLiveRequestNode],
    );

    const claimRecoveryNodes = useCallback(
        (selected: CanvasNodeData[]) =>
            selected.map((node) => {
                const claim: GenerationRecoveryClaim = { node, identity: recoveryTaskIdentity(node) };
                recoveringNodesRef.current.set(node.id, claim);
                return claim;
            }),
        [],
    );

    const recoverInterruptedGenerationTasks = useCallback(
        async (startedProjectId: string, signal: AbortSignal, isCurrentProject: () => boolean, observe: ReturnType<typeof createRecoveryObserver>, lateClaims?: GenerationRecoveryClaim[]) => {
            if (!isCurrentProject()) return;
            let claims = lateClaims;
            if (!claims) {
                claims = claimRecoveryNodes(selectRecoveryNodes(nodesRef.current));
                // 首次扫描已覆盖当前全部节点，这次恢复的记录不再交给后到补扫。
                consumeGenerationRecoveryRestore(nodesRef.current);
            }
            const recoveryNodes = claims.map((claim) => claim.node);
            const recoveredNodeIds = new Set(recoveryNodes.map((node) => node.id));
            const finishGroup = imageGroupProgress(recoveryNodes, id => {
                if (isCurrentProject()) setNodes(current => isCurrentProject()
                    ? restoreImageGroups(current, new Set([id]), isLiveRequestNode) : current);
            });
            const needsDiscovery = recoveryNodes.some((node) => !node.metadata?.taskBatchId && !node.metadata?.taskId && !node.metadata?.agentGenerationContinuation?.taskId);
            const projectTasks = needsDiscovery && !localMode
                ? (
                      await listGenerationTasks(100, { projectId: startedProjectId }, undefined, signal).catch((error) => {
                          if (!isCurrentProject()) throw error;
                          return [];
                      })
                  ).filter((task) => task.projectId === startedProjectId && task.type.startsWith("canvas_"))
                : [];
            if (!isCurrentProject()) return;
            await Promise.all(
                claims.map(async (claim) => {
                    const { node } = claim;
                    // 节点只接受认领时的任务（或为它找到的任务）的结果；任务身份变了、用户又发起了请求或认领被顶掉，就不再写回。
                    const allowedIdentities = new Set([claim.identity]);
                    const ownsNode = (item: CanvasNodeData) => isCurrentProject() && !isLiveRequestNode(item.id)
                        && allowedIdentities.has(recoveryTaskIdentity(item)) && recoveryTargetUnchanged(node, item);
                    const owns = () => {
                        if (!isCurrentProject() || recoveringNodesRef.current.get(node.id) !== claim) return false;
                        const current = nodesRef.current.find((item) => item.id === node.id);
                        return Boolean(current && ownsNode(current));
                    };
                    try {
                        let discoveredTask = projectTasks.find((task) => generationTaskNodeId(task) === node.id);
                        let operationLookupFailed = false;
                        const batchId = node.metadata?.taskBatchId;
                        if (!batchId && !node.metadata?.taskId && node.metadata?.taskClientOperationId) {
                            try {
                                discoveredTask = await observe.find(node.metadata.taskClientOperationId, signal);
                                if (discoveredTask && !matchesRecoveryReceipt(node, discoveredTask, startedProjectId)) throw new Error("原任务与恢复目标不符");
                            } catch {
                                // A failed lookup cannot prove that the paid submission was rejected.
                                discoveredTask = undefined;
                                operationLookupFailed = true;
                            }
                        }
                        const batchOperation = batchId && node.metadata?.taskClientOperationId;
                        const taskId = node.metadata?.taskId || node.metadata?.agentGenerationContinuation?.taskId || discoveredTask?.id || batchOperation;
                        if (!taskId) {
                            if (!owns()) return;
                            setNodes((current) =>
                                current.map((item) =>
                                    item.id === node.id && ownsNode(item)
                                        ? {
                                              ...item,
                                              metadata: {
                                                  ...item.metadata,
                                                  status: NODE_STATUS_ERROR,
                                                  ...(item.metadata?.taskClientOperationId
                                                      ? operationLookupFailed
                                                          ? {
                                                                // 查询失败不能证明上次提交被拒绝；保留「待确认」，再次点击只会查原任务。
                                                                generationSubmissionState: "unknown" as const,
                                                                taskOutcome: { phase: "retrievable" as const, regenerate: "blocked" as const, reason: "submission_unknown" },
                                                                taskStage: "提交结果待确认",
                                                                errorDetails: "尚未查到上次提交的任务，请稍后重新打开画布查询，暂勿重新生成",
                                                            }
                                                          : {
                                                                generationSubmissionState: undefined,
                                                                taskOutcome: { phase: "failed" as const, regenerate: "allowed" as const, reason: "not_charged" },
                                                                taskStage: undefined,
                                                                errorDetails: "上次提交没有找到，可以重新生成",
                                                            }
                                                      : { errorDetails: ["submitting", "unknown"].includes(item.metadata?.generationSubmissionState || "") ? MISSING_GENERATION_TASK_IDENTITY_DETAILS : INTERRUPTED_GENERATION_DETAILS }),
                                              },
                                          }
                                        : item,
                                ),
                            );
                            return;
                        }
                        allowedIdentities.add(taskId);
                        const continuationOnly = !node.metadata?.taskId && node.metadata?.agentGenerationContinuation?.taskId === taskId && !discoveredTask;
                        try {
                            const completed = await observe.watch(node, taskId, signal, task => {
                                if (!owns() || continuationOnly || !matchesRecoveryReceipt(node, task, startedProjectId)) return;
                                allowedIdentities.add(task.id);
                                claim.observedId = task.id;
                                bindGenerationTask(node.id, task, ownsNode);
                            });
                            if (!owns()) return;
                            if (!continuationOnly && !matchesRecoveryReceipt(node, completed, startedProjectId)) {
                                throw new Error("原任务与候选节点或输出序号不符，请核对生成历史");
                            }
                            await recoverCanvasGenerationTaskNode({
                                projectId: startedProjectId,
                                node,
                                completed,
                                continuationOnly: continuationOnly || groupedImage(node),
                                nodesRef,
                                setNodes,
                                applyGenerationTaskResult: (nodeId, task) => applyGenerationTaskResult(nodeId, task, owns),
                                signal,
                                isCurrentProject: owns,
                            });
                        } catch (error) {
                            if (!owns() || (error instanceof Error && error.name === "AbortError")) return;
                            const currentMetadata = nodesRef.current.find((item) => item.id === node.id)?.metadata || node.metadata;
                            const failure = generationFailureMetadata(error, currentMetadata?.prompt || "", currentMetadata?.references || []);
                            if (failure.failedInputFingerprint && currentMetadata?.failedInputFingerprint) {
                                failure.failedInputFingerprint = currentMetadata.failedInputFingerprint;
                                failure.failedPromptFingerprint = currentMetadata.failedPromptFingerprint;
                            }
                            setNodes((current) =>
                                current.map((item) =>
                                    item.id === node.id && ownsNode(item)
                                        ? {
                                              ...item,
                                              metadata: {
                                                  ...item.metadata,
                                                  status: continuationOnly ? item.metadata?.status : NODE_STATUS_ERROR,
                                                  ...(continuationOnly ? {} : failure),
                                                  ...(item.metadata?.agentGenerationContinuation?.status === "pending"
                                                      ? {
                                                            agentGenerationContinuation: { ...item.metadata.agentGenerationContinuation, status: "failed" as const },
                                                        }
                                                      : {}),
                                              },
                                          }
                                        : item,
                                ),
                            );
                        }
                    } finally {
                        if (recoveringNodesRef.current.get(node.id) === claim) recoveringNodesRef.current.delete(node.id);
                        finishGroup(node);
                    }
                }),
            );
            if (!isCurrentProject()) return;
            setNodes(current => isCurrentProject() ? restoreImageGroups(current, lateClaims ? recoveredNodeIds : undefined, isLiveRequestNode) : current);
        },
        [applyGenerationTaskResult, bindGenerationTask, claimRecoveryNodes, isLiveRequestNode, localMode, nodesRef, selectRecoveryNodes, setNodes],
    );

    useEffect(() => {
        const coordinator = recoveryCoordinatorRef.current!;
        if (!projectLoaded || getTeamCanvasSession()) {
            void coordinator.abortAndDrain();
            return;
        }
        void coordinator
            .switchProject(projectId, async (context) => {
                const observe = createRecoveryObserver(context.projectId, server => {
                    if (context.isCurrentProject()) setNodes(current => applyBatchState(current, server));
                });
                recoveringNodesRef.current.clear();
                consumerControllerRef.current = context.controller;
                const scans = new Set<Promise<void>>();
                const scan = (lateClaims?: GenerationRecoveryClaim[]) => {
                    const run = runGenerationConsumer(context.signal, async (signal) => recoverInterruptedGenerationTasks(context.projectId, signal, () => !signal.aborted && context.isCurrentProject(), observe, lateClaims));
                    scans.add(run);
                    void run.then(
                        () => scans.delete(run),
                        () => scans.delete(run),
                    );
                    return run;
                };
                // 画布先用缓存打开、云端版本随后才到时，后到快照里待恢复的节点沿用同一个恢复上下文补订阅；
                // 切换画布或卸载时随这个上下文一起中止，并在下一画布开始恢复前等它们收尾。
                // 只看这次快照恢复交来的节点：普通刷新合并的节点、本次会话里分镜等流程自己维护的节点都不在其中。
                const recoverLateNodes = () => {
                    if (!context.isCurrentProject()) return;
                    const restored = nodesRef.current.filter(isGenerationRecoveryRestored);
                    if (!restored.length) return;
                    const claims = claimRecoveryNodes(selectRecoveryNodes(restored));
                    // 只交出一次；跳过的节点（本次会话的请求、已在恢复的同一任务）也一并清掉。
                    consumeGenerationRecoveryRestore(restored);
                    if (!claims.length) return;
                    scan(claims).catch((error) => {
                        if (!(error instanceof Error && error.name === "AbortError")) throw error;
                    });
                };
                const resumeImages = async (targets: CanvasNodeData[]) => {
                    if (!context.isCurrentProject()) return;
                    const current = nodesRef.current.filter(node => !isLiveRequestNode(node.id) && !recoveringNodesRef.current.has(node.id)
                        && targets.some(target => target.id === node.id && target.metadata?.taskId === node.metadata?.taskId
                            && recoveryTargetUnchanged(target, node)));
                    if (current.length) await scan(claimRecoveryNodes(current));
                };
                resumeImagesRef.current = resumeImages;
                lateRecoveryRef.current = recoverLateNodes;
                try {
                    await scan();
                    await new Promise<void>((resolve) => {
                        if (context.signal.aborted) resolve();
                        else context.signal.addEventListener("abort", () => resolve(), { once: true });
                    });
                } finally {
                    if (resumeImagesRef.current === resumeImages) resumeImagesRef.current = null;
                    if (lateRecoveryRef.current === recoverLateNodes) lateRecoveryRef.current = null;
                    await Promise.allSettled(scans);
                }
            })
            .catch((error) => {
                if (!(error instanceof Error && error.name === "AbortError")) throw error;
            });
        return () => {
            void coordinator.abortAndDrain();
        };
    }, [claimRecoveryNodes, isLiveRequestNode, nodesRef, projectId, projectLoaded, recoverInterruptedGenerationTasks, selectRecoveryNodes, setNodes]);

    useEffect(() => {
        if (projectLoaded) lateRecoveryRef.current?.();
    }, [nodes, projectLoaded]);

    // 本地任务同样持久化在任务表中，优先由上面的任务恢复流程按 taskId 对账。
    // 这里只把没有持久任务身份的孤立 loading 快照标记为中断，避免覆盖已完成任务。
    useEffect(() => {
        if (!projectLoaded || !localMode || getTeamCanvasSession()) return;
        setNodes((current) => {
            let changed = false;
            const next = current.map((node) => {
                const metadata = node.metadata;
                if (!metadata || groupedImage(node) || metadata.status !== NODE_STATUS_LOADING || metadata.content || metadata.taskId || metadata.taskClientOperationId || metadata.agentGenerationContinuation?.status === "pending" || generationRequestsRef.current.has(node.id)) return node;
                changed = true;
                return {
                    ...node,
                    metadata: {
                        ...metadata,
                        status: NODE_STATUS_ERROR,
                        taskOutcome: { phase: "failed" as const, regenerate: "allowed" as const, reason: "not_charged" },
                        taskStatus: "failed" as const,
                        taskStage: undefined,
                        taskUpdatedAt: new Date().toISOString(),
                        errorDetails: INTERRUPTED_GENERATION_DETAILS,
                    },
                };
            });
            return changed ? next : current;
        });
    }, [localMode, projectLoaded, setNodes]);

    useEffect(
        () => () => {
            void recoveryCoordinatorRef.current?.abortAndDrain();
            consumerControllerRef.current.abort();
            generationRequestsRef.current.forEach((request) => request.controller.abort());
            generationRequestsRef.current.clear();
        },
        [projectId],
    );

    useEffect(() => {
        if (!projectLoaded || localMode || getTeamCanvasSession()) return;
        nodes.forEach((node) => {
            const taskId = node.metadata?.taskId;
            if (!taskId || !node.metadata?.content || node.metadata.status !== NODE_STATUS_SUCCESS || (node.type !== CanvasNodeType.Image && node.type !== CanvasNodeType.Video && node.type !== CanvasNodeType.Audio)) return;
            const saveKey = `${taskId}:${node.id}:${domainProjectId || "personal"}`;
            if (autoSavedTaskIdsRef.current.has(saveKey)) return;
            autoSavedTaskIdsRef.current.add(saveKey);
            void runGenerationConsumer(consumerControllerRef.current.signal, async (signal) => {
                await saveGeneratedAsset(node, taskId, signal);
            }).catch((error) => {
                autoSavedTaskIdsRef.current.delete(saveKey);
                if (error instanceof Error && error.name === "AbortError") return;
                message.warning({
                    key: `canvas-asset-sync:${projectId}`,
                    content: error instanceof Error ? `生成结果已保留，但项目资产同步失败：${error.message}` : "生成结果已保留，但项目资产同步失败",
                    duration: 4,
                });
            });
        });
    }, [domainProjectId, localMode, message, nodes, projectId, projectLoaded, saveGeneratedAsset]);

    return {
        applyGenerationTaskResult,
        bindGenerationTask,
        finishGenerationRequest,
        openNodeTaskDetails,
        retrieveTaskResult,
        retrievingTaskId,
        runningNodeId,
        setRunningNodeId,
        setTaskDetail,
        startGenerationRequest,
        taskDetail: taskDetail ? taskDetailQuery.data?.task ?? taskDetail : null,
        taskDetailLoading: taskDetailQuery.isLoading,
        taskDetailError: taskDetailQuery.isError,
        taskDetailLogs: taskDetailQuery.data?.logs ?? [],
    };
}
