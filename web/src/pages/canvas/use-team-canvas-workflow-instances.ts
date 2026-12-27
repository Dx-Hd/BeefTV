import { withTeamAvailablePoints } from "@/components/team/team-available-points";
import { useEffect, useRef, type MutableRefObject } from "react";
import { App } from "antd";
import { nanoid } from "nanoid";
import { teamCanvas } from "@/services/api/team-member";
import { cancelTeamWorkflowRun, confirmTeamWorkflowStep, findTeamWorkflowRun, getTeamWorkflowRun, prepareNextTeamWorkflowStep, prepareRetryTeamWorkflowStep, recoverTeamWorkflowDelivery, startTeamWorkflowRun, type TeamWorkflowRun } from "@/services/api/team-canvas-workflow-runs";
import { getTeamCanvasSession, requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import { getUnconfirmedCanvasDiagnostic, hasUnconfirmedCanvasEdits, refreshLocalCanvasProjectIfChanged, syncLocalCanvasProjectToBackend } from "@/services/local-workspace-repository";
import { readTeamWorkflowJournal, removeTeamWorkflowJournal, withTeamWorkflowLock, writeTeamWorkflowJournal, type TeamWorkflowJournal } from "@/services/team-canvas-workflow-journal";
import { setTeamWorkflowState, teamWorkflowState } from "@/services/team-canvas-workflow-state";
import { useCanvasStore } from "@/stores/canvas/use-canvas-store";
import type { CanvasConnection, CanvasNodeData } from "@/types/canvas";
import { workflowInstanceInputs, type WorkflowInstanceAction } from "@/lib/canvas/reusable-workflow-instance";
import { canvasGenerationMentionMatches, canvasNodeMentionToken } from "@/lib/canvas/canvas-resource-references";
import { confirmCanvasGeneration } from "./canvas-generation-preflight";

function supported(control: CanvasNodeData) {
    const definition = control.metadata?.reusableWorkflow?.definition;
    if (!definition || definition.nodes.length === 0 || definition.nodes.length > 100 || !definition.outputNodeIds.length) throw new Error("团队运行需要至少一个图片步骤和输出");
    const nodes = new Map(definition.nodes.map(node => [node.id, node]));
    if (nodes.size !== definition.nodes.length) throw new Error("工作流图片步骤重复或缺失");
    const validateImage = (node: typeof definition.nodes[number], textBound = false) => {
        if (node.role !== "operation" || node.operationId !== "generate.image" || node.operationVersion !== 1 || node.mediaType !== "image" || node.sourceTaskId || node.resourceId || node.text || node.videoDurationSourceNodeId || (definition.nodes.length > 1 && node.useDefault)) throw new Error("团队运行目前只支持图片生成步骤");
        const config = node.config || {};
        if (Object.keys(config).some(key => !["modelOption", "prompt", "size", "quality"].includes(key)) || ["modelOption", "size", "quality", ...(textBound ? [] : ["prompt"])].some(key => typeof config[key] !== "string" || !(config[key] as string).trim()) || (textBound && config.prompt != null && typeof config.prompt !== "string")) throw new Error("图片模型、提示词、尺寸和质量须明确设置，其他参数暂不支持");
        if (!textBound) validateWorkflowPrompt(config.prompt as string);
    };
    const textInputs = definition.nodes.filter(node => node.role === "input" && node.mediaType === "text");
    let textTarget: string | undefined;
    if (textInputs.length) {
        const input = textInputs[0];
        const textEdges = definition.edges.filter(edge => edge.fromNodeId === input.id || edge.toNodeId === input.id);
        const edge = textEdges[0];
        if (textInputs.length !== 1 || input.text || input.useDefault || input.resourceId || input.sourceTaskId || input.operationId || input.operationVersion || input.videoDurationSourceNodeId || Object.keys(input.config || {}).length || textEdges.length !== 1 || edge.fromNodeId !== input.id || edge.fromPort !== "output" || edge.toPort !== "prompt" || edge.toNodeId === input.id || !nodes.has(edge.toNodeId) || definition.outputNodeIds.includes(input.id)) throw new Error("团队文本工作流只支持单个文本输入连接图片提示词");
        textTarget = edge.toNodeId;
    }
    const imageNodes = definition.nodes.filter(node => node.id !== textInputs[0]?.id);
    if (!imageNodes.length) throw new Error("团队运行需要至少一个图片步骤和输出");
    for (const node of imageNodes) validateImage(node, node.id === textTarget);
    if (new Set(definition.outputNodeIds).size !== definition.outputNodeIds.length || definition.outputNodeIds.some(id => !nodes.has(id))) throw new Error("工作流输出节点无效");
    const incoming = new Map<string, Array<{ id: string; order: number }>>(), outgoing = new Map<string, string[]>();
    for (const edge of definition.edges) {
        if (textInputs.length && edge.fromNodeId === textInputs[0].id && edge.toNodeId === textTarget && edge.toPort === "prompt") continue;
        const order = edge.order ?? 0;
        const parents = incoming.get(edge.toNodeId) || [];
        if (!nodes.has(edge.fromNodeId) || !nodes.has(edge.toNodeId) || edge.fromNodeId === edge.toNodeId || edge.fromPort !== "output" || edge.toPort !== "referenceImages" || !Number.isSafeInteger(order) || order < 0 || parents.some(parent => parent.id === edge.fromNodeId || parent.order === order)) throw new Error("图片步骤的参考连线或顺序无效");
        incoming.set(edge.toNodeId, [...parents, { id: edge.fromNodeId, order }]);
        outgoing.set(edge.fromNodeId, [...(outgoing.get(edge.fromNodeId) || []), edge.toNodeId]);
    }
    const remaining = new Map(Array.from(incoming, ([id, parents]) => [id, parents.length]));
    const queue = imageNodes.filter(node => !incoming.has(node.id));
    const order: typeof definition.nodes = [];
    while (queue.length) {
        const current = queue.shift()!;
        order.push(current);
        for (const id of outgoing.get(current.id) || []) {
            const count = (remaining.get(id) || 0) - 1;
            remaining.set(id, count);
            if (count === 0) queue.push(nodes.get(id)!);
        }
    }
    if (order.length !== imageNodes.length) throw new Error("工作流包含循环，请移除循环连线");
    return order;
}

function textPrompt(template: unknown, inputID: string, value: string) {
    const token = canvasNodeMentionToken(inputID);
    const source = typeof template === "string" ? template : "";
    const prompt = source.includes(token) ? source.split(token).join(value) : value;
    validateWorkflowPrompt(prompt);
    return prompt;
}

function validateWorkflowPrompt(prompt: string) {
    if (new TextEncoder().encode(prompt).byteLength > 1024 * 1024) throw new Error("工作流提示词过长，请缩短后再运行");
    if (canvasGenerationMentionMatches(prompt).length || /@(?:角色|技能)\s*\d+|@技能|@\[skill:/u.test(prompt)) throw new Error("动态提示词引用暂不支持团队工作流运行");
}

function journalFromRun(run: TeamWorkflowRun): TeamWorkflowJournal {
    return { templateId: run.templateId, request: { canvasId: run.canvasId, instanceId: run.instanceId, canvasRevision: run.sourceCanvasRevision, templateRevision: run.templateRevision, clientOperationId: run.clientOperationId }, runId: run.id };
}

function journalMatches(journal: TeamWorkflowJournal, run: TeamWorkflowRun) {
    return journal.templateId === run.templateId && journal.request.canvasId === run.canvasId && journal.request.instanceId === run.instanceId && journal.request.canvasRevision === run.sourceCanvasRevision && journal.request.templateRevision === run.templateRevision && journal.request.clientOperationId === run.clientOperationId && (!journal.runId || journal.runId === run.id);
}

function journalConfirmingRun(journal: TeamWorkflowJournal | undefined, run: TeamWorkflowRun) {
    return Boolean(journal?.confirming && (!journal.confirmingStepOperationId || !run.stepOperationId || journal.confirmingStepOperationId === run.stepOperationId));
}

export function useTeamCanvasWorkflowInstances({ canvasId, readOnly, nodes, nodesRef, connectionsRef, persist, onError }: {
    canvasId: string; readOnly: boolean; nodes: CanvasNodeData[];
    nodesRef: MutableRefObject<CanvasNodeData[]>; connectionsRef: MutableRefObject<CanvasConnection[]>;
    persist(): Promise<boolean>; onError(message: string): void;
}) {
    const { modal } = App.useApp();
    const alive = useRef(true);
    const currentCanvas = useRef(canvasId);
    const currentReadOnly = useRef(readOnly);
    const loading = useRef(new Set<string>());
    const actions = useRef(new Set<string>());
    const controller = useRef(new AbortController());
    currentCanvas.current = canvasId;
    currentReadOnly.current = readOnly;
    useEffect(() => {
        alive.current = true;
        controller.current = new AbortController();
        return () => { alive.current = false; controller.current.abort(); };
    }, [canvasId]);

    const guard = (session: TeamCanvasSession, write = false) => {
        requireCurrentTeamCanvasSession(session);
        if (!alive.current || currentCanvas.current !== canvasId || session.canvasId !== canvasId) throw new Error("画布已切换，请返回原画布核对工作流");
        if (write && (currentReadOnly.current || !session.auth.member.active || session.auth.member.role === "viewer")) throw new Error("当前成员没有运行权限");
    };
    const publish = (session: TeamCanvasSession, id: string, patch: Parameters<typeof setTeamWorkflowState>[2]) => {
        guard(session);
        setTeamWorkflowState(session, id, patch);
    };
    const control = (id: string) => {
        const node = nodesRef.current.find(item => item.id === id && item.metadata?.reusableWorkflow);
        if (!node) throw new Error("工作流实例不存在");
        return node;
    };
    const syncCanvas = async (session: TeamCanvasSession, run: TeamWorkflowRun, prepared = false) => {
        guard(session);
        await refreshLocalCanvasProjectIfChanged(canvasId, () => guard(session));
        guard(session);
        if (prepared && getUnconfirmedCanvasDiagnostic(canvasId)?.reason === "pending") {
            await syncLocalCanvasProjectToBackend(canvasId);
            guard(session);
        }
        const project = useCanvasStore.getState().openProject(canvasId);
        const slot = project?.nodes.find(node => node.id === run.canvasNodeId);
        if (!project || !Number.isSafeInteger(project.revision) || (project.revision || 0) < run.canvasRevision || !slot || slot.metadata?.workflowSlot?.instanceId !== run.instanceId) throw new Error("团队画布尚未同步原工作流，请继续核对");
        const order = supported(control(run.instanceId));
        const index = run.stepIndex ?? 0;
        const source = order[index], step = run.steps[index];
        if (!source || !step || step.nodeId !== source.id || slot.metadata?.workflowSlot?.nodeId !== source.id || order.length !== (run.stepCount || 1)) throw new Error("团队工作流步骤与画布不一致，请继续核对");
        if (run.taskId && slot.metadata?.taskId !== run.taskId) throw new Error("原任务尚未同步到团队画布，请继续核对");
        if ((run.status === "waiting_next" || run.status === "succeeded") && (!step.resourceId || slot.metadata?.storageKey !== `resource:${step.resourceId}`)) throw new Error("原任务结果尚未同步到团队画布，请继续核对");
        const outputIds = control(run.instanceId).metadata!.reusableWorkflow!.definition.outputNodeIds;
        const expectedOutputs = outputIds.filter(id => run.steps.some(item => item.nodeId === id && item.status === "succeeded" && item.resourceId));
        if (run.outputs.length !== expectedOutputs.length || run.outputs.some((output, index) => {
            const item = run.steps.find(step => step.nodeId === output.nodeId);
            const outputSlots = project.nodes.filter(node => node.metadata?.workflowSlot?.instanceId === run.instanceId && node.metadata.workflowSlot.nodeId === output.nodeId);
            return output.nodeId !== expectedOutputs[index] || output.mediaType !== "image" || !output.resourceId || item?.resourceId !== output.resourceId || outputSlots.length !== 1 || outputSlots[0].metadata?.storageKey !== `resource:${output.resourceId}`;
        }) || (run.status === "succeeded" && expectedOutputs.length !== outputIds.length)) throw new Error("原任务结果尚未同步到团队画布，请继续核对");
        const workflowEdges = control(run.instanceId).metadata!.reusableWorkflow!.definition.edges.filter(edge => edge.toNodeId === source.id);
        const parents = workflowEdges.filter(edge => edge.toPort === "referenceImages").sort((a, b) => (a.order ?? 0) - (b.order ?? 0));
        const referenceNodeIds = run.referenceNodeIds || (run.referenceNodeId ? [run.referenceNodeId] : []);
        const referenceResourceIds = run.referenceResourceIds || (run.referenceResourceId ? [run.referenceResourceId] : []);
        if (parents.length !== referenceNodeIds.length || parents.length !== referenceResourceIds.length) throw new Error("工作流参考关系已变化，请重新核对");
        for (const [index, parent] of parents.entries()) {
            const parentSlots = project.nodes.filter(node => node.metadata?.workflowSlot?.instanceId === run.instanceId && node.metadata.workflowSlot.nodeId === parent.fromNodeId);
            if (parentSlots.length !== 1 || parentSlots[0].id !== referenceNodeIds[index] || parentSlots[0].metadata?.storageKey !== `resource:${referenceResourceIds[index]}`) throw new Error("上一步结果已变化，请重新核对");
        }
        let expectedPrompt = source.config?.prompt;
        if (prepared) {
            const textEdge = workflowEdges.find(edge => edge.toPort === "prompt");
            if (textEdge) {
                const inputs = project.nodes.filter(node => node.metadata?.workflowSlot?.instanceId === run.instanceId && node.metadata.workflowSlot.nodeId === textEdge.fromNodeId);
                if (inputs.length !== 1 || inputs[0].type !== "text" || inputs[0].metadata?.workflowSlot?.role !== "input" || !inputs[0].metadata?.content?.trim()) throw new Error("工作流文本输入已变化，请重新核对");
                expectedPrompt = textPrompt(source.config?.prompt, textEdge.fromNodeId, inputs[0].metadata.content);
            }
        }
        if (prepared && (project.revision !== run.canvasRevision || hasUnconfirmedCanvasEdits(canvasId) || slot.metadata?.model !== source.config?.modelOption || slot.metadata?.composerContent !== expectedPrompt || slot.metadata?.size !== source.config?.size || slot.metadata?.quality !== source.config?.quality)) throw new Error("画布已变化或尚未同步，请重新核对");
    };
    const load = async (session: TeamCanvasSession, id: string, reviewed = false) => {
        if (loading.current.has(id) || actions.current.has(id)) return;
        loading.current.add(id);
        const previous = teamWorkflowState(session, id);
        try {
            guard(session);
            let journal = await readTeamWorkflowJournal(session, id);
            guard(session);
            const run = journal?.runId ? await getTeamWorkflowRun(journal.runId) : await findTeamWorkflowRun(id);
            guard(session);
            if (run?.legacyReadOnly && run.instanceId === id) {
                publish(session, id, { phase: "ready", run });
                return;
            }
            if (journal && (!run || !journalMatches(journal, run))) {
                publish(session, id, { phase: "error", run, review: true, error: "原工作流操作尚未确认，请继续核对，暂勿重新生成" });
                return;
            }
            if (run && ["running", "waiting_next", "succeeded"].includes(run.status)) await syncCanvas(session, run);
            if (reviewed && journal && run?.status === "waiting_confirmation" && journalConfirmingRun(journal, run) && run.memberId === session.auth.member.id && !currentReadOnly.current && session.auth.member.active && session.auth.member.role !== "viewer") {
                guard(session, true);
                await syncCanvas(session, run, true);
                guard(session, true);
                journal = { ...journal, confirming: false, confirmingStepOperationId: undefined };
                await writeTeamWorkflowJournal(session, id, journal);
            }
            guard(session);
            publish(session, id, { phase: run ? "ready" : "idle", run, review: Boolean(run && run.status === "waiting_confirmation" && journalConfirmingRun(journal, run)) });
        } catch (cause) {
            if (alive.current && currentCanvas.current === canvasId && getTeamCanvasSession() === session) publish(session, id, { phase: "error", run: previous.run, review: previous.review, error: cause instanceof Error ? cause.message : "工作流状态暂不可用" });
        } finally { loading.current.delete(id); }
    };
    const confirm = async (session: TeamCanvasSession, id: string, run: TeamWorkflowRun, journal: TeamWorkflowJournal) => {
        guard(session, true);
        if (run.legacyReadOnly) throw new Error("历史运行只可查看");
        if (run.memberId !== session.auth.member.id) throw new Error("请由发起成员确认本次积分");
        if (journalConfirmingRun(journal, run)) throw new Error("上次确认尚待核对，请勿重复提交");
        await syncCanvas(session, run, true);
        guard(session, true);
        const source = supported(control(id))[run.stepIndex ?? 0];
        const snapshot = JSON.stringify([nodesRef.current, connectionsRef.current]);
        let attempted = false;
        const result = await confirmTeamWorkflowStep(run, {
            unchanged: () => alive.current && !currentReadOnly.current && getTeamCanvasSession() === session && currentCanvas.current === canvasId && snapshot === JSON.stringify([nodesRef.current, connectionsRef.current]) && !hasUnconfirmedCanvasEdits(canvasId),
            confirm: async quote => {
                const referenceCount = run.referenceNodeIds?.length ?? (run.referenceNodeId ? 1 : 0);
                if (quote.promptFingerprint || quote.effectivePrompt || quote.pricing.modelKey !== source.config?.modelOption || quote.pricing.size !== String(source.config?.size).trim().toLowerCase() || quote.pricing.quality !== String(source.config?.quality).trim().toLowerCase() || (quote.pricing.referenceImages || 0) !== referenceCount || quote.pricing.hasMask || quote.pricing.transparentBackground) throw new Error("团队报价与工作流设置不一致，请重新核对");
                const step = run.stepCount ? `第 ${(run.stepIndex ?? 0) + 1}/${run.stepCount} 步，` : "";
                const reference = referenceCount === 1 ? "使用前序步骤结果作为参考，" : referenceCount > 1 ? `使用 ${referenceCount} 张前序步骤结果作为参考，` : "";
                const textInput = control(id).metadata!.reusableWorkflow!.definition.edges.some(edge => edge.toNodeId === source.id && edge.toPort === "prompt");
                const frozenPrompt = textInput ? useCanvasStore.getState().openProject(canvasId)?.nodes.find(node => node.id === run.canvasNodeId)?.metadata?.composerContent : "";
                if (textInput && !frozenPrompt?.trim()) throw new Error("工作流提示词尚未同步，请重新核对");
                const prompt = frozenPrompt ? `提示词：${frozenPrompt}。` : "";
                return confirmCanvasGeneration(callbacks => modal.confirm({ title: "确认团队积分生成", content: withTeamAvailablePoints(`${step}${reference}${prompt}本次生成 1 张图片，预计使用 ${quote.pricing.points} 积分。`, quote.pricing.points), okText: "确认生成", cancelText: "取消", centered: true, ...callbacks }), controller.current.signal);
            },
            beforeSubmit: async () => {
                const next = { ...journal, runId: run.id, confirming: true, confirmingStepOperationId: run.stepOperationId };
                await writeTeamWorkflowJournal(session, id, next);
                journal = next;
                attempted = true;
                publish(session, id, { phase: "working", run, review: true });
            },
        }).catch(cause => {
            if (attempted && alive.current && getTeamCanvasSession() === session) publish(session, id, { phase: "error", run, review: true, error: "确认结果尚未确定，请核对原操作，暂勿重新生成" });
            throw cause;
        });
        if (!result) {
            publish(session, id, { phase: "ready", run });
            return;
        }
        guard(session);
        await writeTeamWorkflowJournal(session, id, { ...journal, runId: result.id, confirming: true });
        publish(session, id, { phase: "ready", run: result, review: result.status === "waiting_confirmation" });
        if (result.taskId) await syncCanvas(session, result);
    };
    const action = async (id: string, kind: WorkflowInstanceAction) => {
        const session = getTeamCanvasSession();
        if (!session) { onError("团队画布会话尚未就绪"); return; }
        if (actions.current.has(id)) return;
        actions.current.add(id);
        try {
            guard(session, kind !== "check");
            await withTeamWorkflowLock(session, id, async () => {
                guard(session, kind !== "check");
                let state = teamWorkflowState(session, id);
                if (kind === "check") {
                    actions.current.delete(id);
                    await load(session, id, true);
                    actions.current.add(id);
                    return;
                }
                if (state.run?.legacyReadOnly) throw new Error("历史运行只可查看");
                let journal = await readTeamWorkflowJournal(session, id);
                guard(session, true);
                if (kind === "cancel") {
                    let original = state.run || await findTeamWorkflowRun(id);
                    guard(session, true);
                    if (!original) {
                        if (!journal) throw new Error("尚未找到原运行，请先继续核对");
                        original = await startTeamWorkflowRun(journal.templateId, journal.request);
                        guard(session, true);
                        if (!journalMatches(journal, original)) throw new Error("发现不同的运行，请先核对原操作");
                        journal = { ...journal, runId: original.id };
                        await writeTeamWorkflowJournal(session, id, journal);
                    }
                    if (journal && !journalMatches(journal, original)) throw new Error("发现不同的运行，请先核对原操作");
                    if (original.legacyReadOnly) throw new Error("历史运行只可查看");
                    const run = await cancelTeamWorkflowRun(original.id);
                    guard(session);
                    publish(session, id, { phase: "ready", run, review: run.status === "checking" });
                    if (run.taskId) await syncCanvas(session, run);
                    return;
                }
                if (kind === "recover") {
                    if (!state.run) throw new Error("尚未找到原运行，请先继续核对");
                    const run = await recoverTeamWorkflowDelivery(state.run.id);
                    guard(session);
                    publish(session, id, { phase: "ready", run });
                    if (run.taskId) await syncCanvas(session, run);
                    return;
                }
                if (kind === "confirm" || kind === "retry") {
                    const eligible = kind === "retry" ? state.run?.canRetryStep : state.run && ["waiting_confirmation", "waiting_next"].includes(state.run.status);
                    if (!state.run || !eligible || state.review) throw new Error("请先核对原工作流操作");
                    if (!journal) {
                        journal = journalFromRun(state.run);
                        await writeTeamWorkflowJournal(session, id, journal);
                    }
                    if (!journalMatches(journal, state.run)) throw new Error("原工作流操作记录不一致，请继续核对");
                    let run = state.run;
                    publish(session, id, { phase: "working", run });
                    if (kind === "retry") {
                        await syncCanvas(session, run);
                        guard(session, true);
                        run = await prepareRetryTeamWorkflowStep(run);
                        guard(session, true);
                        journal = journalFromRun(run);
                        await writeTeamWorkflowJournal(session, id, journal);
                        publish(session, id, { phase: "working", run });
                    } else if (run.status === "waiting_next") {
                        await syncCanvas(session, run);
                        guard(session, true);
                        run = await prepareNextTeamWorkflowStep(run);
                        guard(session, true);
                        publish(session, id, { phase: "working", run });
                    }
                    await confirm(session, id, run, journal);
                    return;
                }
                if (kind !== "start") throw new Error("无法执行此工作流操作");
                if (state.phase === "loading" || state.phase === "error" || state.review || (state.run && ["waiting_confirmation", "waiting_next", "checking", "running"].includes(state.run.status))) throw new Error("请先核对原工作流操作");
                if (state.run?.taskId) throw new Error("原节点已有任务，请从模板重新添加工作流");
                if (journal) {
                    if (!state.run || !journalMatches(journal, state.run) || !["succeeded", "failed", "cancelled"].includes(state.run.status)) throw new Error("检测到未决工作流操作，请先核对");
                    await removeTeamWorkflowJournal(session, id, journal);
                }
                const instance = control(id);
                const node = supported(instance)[0];
                const textInput = instance.metadata!.reusableWorkflow!.definition.nodes.find(item => item.role === "input" && item.mediaType === "text");
                if (textInput) {
                    const value = workflowInstanceInputs(instance, nodesRef.current)[textInput.id]?.text || "";
                    const textEdge = instance.metadata!.reusableWorkflow!.definition.edges.find(edge => edge.fromNodeId === textInput.id && edge.toPort === "prompt");
                    const target = instance.metadata!.reusableWorkflow!.definition.nodes.find(item => item.id === textEdge?.toNodeId);
                    if (!value.trim() || !target) throw new Error("请先填写工作流文本输入");
                    textPrompt(target.config?.prompt, textInput.id, value);
                }
                const current = await findTeamWorkflowRun(id);
                guard(session, true);
                if (current?.legacyReadOnly) {
                    publish(session, id, { phase: "ready", run: current });
                    return;
                }
                if (current && ["waiting_confirmation", "waiting_next", "checking", "running"].includes(current.status)) {
                    publish(session, id, { phase: "ready", run: current });
                    throw new Error("该实例已有未完成的运行，请先核对原操作");
                }
                publish(session, id, { phase: "working", run: state.run });
                const before = JSON.stringify([nodesRef.current, connectionsRef.current]);
                if (!await persist()) throw new Error("画布保存失败，未提交工作流");
                guard(session, true);
                if (before !== JSON.stringify([nodesRef.current, connectionsRef.current]) || hasUnconfirmedCanvasEdits(canvasId)) throw new Error("画布已变化或尚未保存，请重新运行");
                const project = useCanvasStore.getState().openProject(canvasId);
                const remote = await teamCanvas(session.auth.session, canvasId);
                guard(session, true);
                if (!project || !Number.isSafeInteger(project.revision) || !project.revision || remote.id !== canvasId || remote.revision !== project.revision || before !== JSON.stringify([nodesRef.current, connectionsRef.current])) throw new Error("团队画布版本尚未确认，请重新运行");
                const slots = remote.nodes?.filter(item => item.metadata?.workflowSlot?.instanceId === id && item.metadata.workflowSlot.nodeId === node.id) || [];
                if (slots.length !== 1 || !remote.nodes?.some(item => item.id === id && item.metadata?.reusableWorkflow?.templateId === instance.metadata?.reusableWorkflow?.templateId && item.metadata?.reusableWorkflow?.templateRevision === instance.metadata?.reusableWorkflow?.templateRevision)) throw new Error("团队画布中的工作流实例不一致，请重新保存");
                journal = { templateId: instance.metadata!.reusableWorkflow!.templateId, request: { canvasId, instanceId: id, canvasRevision: project.revision, templateRevision: instance.metadata!.reusableWorkflow!.templateRevision || 1, clientOperationId: `workflow:${nanoid()}` } };
                await writeTeamWorkflowJournal(session, id, journal);
                guard(session, true);
                const run = await startTeamWorkflowRun(journal.templateId, journal.request);
                guard(session, true);
                journal = { ...journal, runId: run.id };
                await writeTeamWorkflowJournal(session, id, journal);
                publish(session, id, { phase: "working", run });
                await confirm(session, id, run, journal);
            });
        } catch (cause) {
            if (alive.current && currentCanvas.current === canvasId && getTeamCanvasSession() === session) {
                const latest = teamWorkflowState(session, id);
                const error = cause instanceof Error ? cause.message : "团队工作流操作失败";
                let pending = false;
                try { pending = Boolean(await readTeamWorkflowJournal(session, id)); } catch { pending = true; }
                if (!alive.current || getTeamCanvasSession() !== session || currentCanvas.current !== canvasId) return;
                const review = Boolean(latest.review || (pending && !latest.run) || latest.run?.status === "checking");
                publish(session, id, { ...latest, phase: review ? "error" : latest.run ? "ready" : "idle", error, review });
                onError(error);
            }
        } finally { actions.current.delete(id); }
    };
    const instances = nodes.filter(node => node.metadata?.reusableWorkflow).map(node => node.id).join("|");
    useEffect(() => {
        const session = getTeamCanvasSession();
        if (!session || session.canvasId !== canvasId) return;
        for (const id of instances.split("|").filter(Boolean)) if (teamWorkflowState(session, id).phase === "loading") void load(session, id);
        const timer = setInterval(() => {
            for (const id of instances.split("|").filter(Boolean)) {
                const state = teamWorkflowState(session, id);
                if (state.run && !state.run.legacyReadOnly && ["checking", "running"].includes(state.run.status)) void load(session, id);
            }
        }, 2000);
        return () => clearInterval(timer);
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [canvasId, instances]);
    return { action };
}
