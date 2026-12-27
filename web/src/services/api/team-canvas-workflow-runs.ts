import { getTeamCanvasSession, requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import { http } from "./request";
import type { TeamGenerationQuote } from "./team-member";
import type { WorkflowOutput, WorkflowValue } from "./canvas-workflows";

export type TeamWorkflowRun = {
    id: string; teamId: string; memberId: string; clientOperationId: string; canvasId: string; instanceId: string; canvasNodeId: string;
    sourceCanvasRevision: number; canvasRevision: number; templateId: string; templateName: string; templateRevision: number;
    stepOperationId?: string; stepIndex?: number; stepCount?: number; referenceNodeId?: string; referenceResourceId?: string; referenceNodeIds?: string[]; referenceResourceIds?: string[];
    status: "waiting_confirmation" | "waiting_next" | "checking" | "running" | "succeeded" | "failed" | "cancelled";
    canRetryStep?: boolean; error?: string; chargeId?: string; taskId?: string; points: number;
    legacyReadOnly?: boolean;
    steps: Array<WorkflowValue & { nodeId: string; title: string; status: string; taskId?: string; error?: string }>;
    outputs: WorkflowOutput[]; createdAt: string; updatedAt: string;
};

export type TeamWorkflowStart = {
    canvasId: string; instanceId: string; canvasRevision: number; templateRevision: number; clientOperationId: string;
};

function sessionForRun(write: boolean) {
    const session = getTeamCanvasSession();
    if (!session) throw new Error("团队画布会话尚未就绪");
    requireCurrentTeamCanvasSession(session);
    if (write && (!session.auth.member.active || session.auth.member.role === "viewer")) throw new Error("当前成员没有运行权限");
    return session;
}

const config = (session: TeamCanvasSession) => ({ headers: { Authorization: `Bearer ${session.auth.session}` } });
const runPath = (id: string) => `/team/canvas-workflow-runs/${encodeURIComponent(id)}`;
const integer = (value: unknown, minimum: number) => typeof value === "number" && Number.isSafeInteger(value) && value >= minimum;

function checkedRun(session: TeamCanvasSession, run: TeamWorkflowRun, expectedId?: string) {
    requireCurrentTeamCanvasSession(session);
    if (!run || !run.id || (expectedId && run.id !== expectedId) || run.teamId !== session.auth.member.teamId || run.canvasId !== session.canvasId || !run.memberId || !run.clientOperationId || !run.instanceId || !run.canvasNodeId || !integer(run.sourceCanvasRevision, 1) || !integer(run.canvasRevision, 1) || !integer(run.templateRevision, 1) || !Array.isArray(run.steps) || !Array.isArray(run.outputs) || !["waiting_confirmation", "waiting_next", "checking", "running", "succeeded", "failed", "cancelled"].includes(run.status)) {
        throw new Error("工作流运行回执不完整，请核对原操作");
    }
    if (run.stepCount !== undefined) {
        const index = run.stepIndex ?? 0;
        if (!integer(run.stepCount, 2) || !integer(index, 0) || index >= run.stepCount || run.steps.length !== run.stepCount || !run.stepOperationId || Boolean(run.referenceNodeId) !== Boolean(run.referenceResourceId) || (index === 0 && run.referenceNodeId)) throw new Error("工作流步骤回执不完整，请核对原操作");
        if (run.referenceNodeIds !== undefined || run.referenceResourceIds !== undefined) {
            if (!Array.isArray(run.referenceNodeIds) || !Array.isArray(run.referenceResourceIds) || run.referenceNodeIds.length !== run.referenceResourceIds.length || run.referenceNodeIds.length === 0 || run.referenceNodeIds[0] !== run.referenceNodeId || run.referenceResourceIds[0] !== run.referenceResourceId || new Set(run.referenceNodeIds).size !== run.referenceNodeIds.length || run.referenceNodeIds.some(id => typeof id !== "string" || !id) || run.referenceResourceIds.some(id => typeof id !== "string" || !id)) throw new Error("工作流参考素材回执不完整，请核对原操作");
        }
    } else if (run.status === "waiting_next" || run.referenceNodeId || run.referenceResourceId || run.referenceNodeIds || run.referenceResourceIds) {
        throw new Error("工作流步骤回执不完整，请核对原操作");
    }
    return run;
}

function requireWritableRun(session: TeamCanvasSession, run: TeamWorkflowRun) {
    checkedRun(session, run);
    if (run.legacyReadOnly) throw new Error("历史运行只可查看");
}

export async function startTeamWorkflowRun(templateId: string, input: TeamWorkflowStart) {
    const session = sessionForRun(true);
    if (!templateId || input.canvasId !== session.canvasId || !input.instanceId || !input.clientOperationId || !integer(input.canvasRevision, 1) || !integer(input.templateRevision, 1)) throw new Error("工作流运行信息无效");
    const run = checkedRun(session, await http.post<TeamWorkflowRun>(`/team/canvas-workflows/${encodeURIComponent(templateId)}/runs`, input, config(session)));
    if (run.memberId !== session.auth.member.id || run.templateId !== templateId || run.templateRevision !== input.templateRevision || run.instanceId !== input.instanceId || run.sourceCanvasRevision !== input.canvasRevision || run.clientOperationId !== input.clientOperationId) throw new Error("工作流运行回执不一致，请核对原操作");
    return run;
}

export async function findTeamWorkflowRun(instanceId: string) {
    const session = sessionForRun(false);
    if (!instanceId) throw new Error("工作流实例无效");
    const result = await http.get<{ run: TeamWorkflowRun | null }>("/team/canvas-workflow-runs", { ...config(session), params: { canvasId: session.canvasId, instanceId } });
    requireCurrentTeamCanvasSession(session);
    if (!result || !("run" in result)) throw new Error("工作流运行状态不完整，请重新核对");
    if (!result.run) return undefined;
    const run = checkedRun(session, result.run);
    if (run.instanceId !== instanceId) throw new Error("工作流运行状态不匹配，请重新核对");
    return run;
}

export async function getTeamWorkflowRun(id: string) {
    const session = sessionForRun(false);
    return checkedRun(session, await http.get<TeamWorkflowRun>(runPath(id), config(session)), id);
}

export async function prepareNextTeamWorkflowStep(run: TeamWorkflowRun) {
    const session = sessionForRun(true);
    requireWritableRun(session, run);
    if (run.memberId !== session.auth.member.id || run.status !== "waiting_next" || !run.stepOperationId || !run.stepCount) throw new Error("请先核对原工作流步骤");
    const result = checkedRun(session, await http.post<TeamWorkflowRun>(`${runPath(run.id)}/next`, { afterStepOperationId: run.stepOperationId }, config(session)), run.id);
    if (result.memberId !== run.memberId || result.templateId !== run.templateId || result.templateRevision !== run.templateRevision || result.instanceId !== run.instanceId || result.stepCount !== run.stepCount || result.status !== "waiting_confirmation" || result.stepIndex !== (run.stepIndex ?? 0) + 1 || result.stepOperationId === run.stepOperationId) throw new Error("下一步骤状态已变化，请重新核对");
    return result;
}

export async function prepareRetryTeamWorkflowStep(run: TeamWorkflowRun) {
    const session = sessionForRun(true);
    requireWritableRun(session, run);
    if (run.memberId !== session.auth.member.id || run.status !== "failed" || !run.taskId || !run.canRetryStep) throw new Error("请先核对原任务");
    const result = checkedRun(session, await http.post<TeamWorkflowRun>(`${runPath(run.id)}/retry-step`, { failedTaskId: run.taskId }, config(session)), run.id);
    if (result.memberId !== run.memberId || result.instanceId !== run.instanceId || result.templateRevision !== run.templateRevision || result.stepIndex !== run.stepIndex || result.canvasNodeId !== run.canvasNodeId || result.status !== "waiting_confirmation" || !result.stepOperationId || result.stepOperationId === run.stepOperationId) throw new Error("重试步骤状态已变化，请核对原运行");
    return result;
}

export async function cancelTeamWorkflowRun(id: string) {
    const session = sessionForRun(true);
    return checkedRun(session, await http.post<TeamWorkflowRun>(`${runPath(id)}/cancel`, {}, config(session)), id);
}

export async function recoverTeamWorkflowDelivery(id: string) {
    const session = sessionForRun(true);
    return checkedRun(session, await http.post<TeamWorkflowRun>(`${runPath(id)}/recover-delivery`, {}, config(session)), id);
}

export async function confirmTeamWorkflowStep(run: TeamWorkflowRun, options: { confirm(quote: TeamGenerationQuote): Promise<boolean>; unchanged(): boolean; beforeSubmit(): Promise<void> }) {
    const session = sessionForRun(true);
    requireWritableRun(session, run);
    if (run.memberId !== session.auth.member.id || run.status !== "waiting_confirmation") throw new Error("请核对原工作流操作");
    const quote = await http.get<TeamGenerationQuote>(`${runPath(run.id)}/quote`, config(session));
    requireCurrentTeamCanvasSession(session);
    const references = quote?.referenceNodeIds || [];
    const expectedReferences = run.referenceNodeIds || (run.referenceNodeId ? [run.referenceNodeId] : []);
    if (!quote || quote.canvasId !== run.canvasId || quote.nodeId !== run.canvasNodeId || quote.canvasRevision !== run.canvasRevision || !integer(quote.configRevision, 0) || quote.pricing?.kind !== "image" || !quote.pricing.modelKey || !integer(quote.pricing.points, 0) || !integer(quote.pricing.rateRevision, 0) || references.length !== expectedReferences.length || references.some((id, index) => id !== expectedReferences[index]) || (quote.pricing.referenceImages || 0) !== expectedReferences.length || quote.maskNodeId) throw new Error("积分报价不完整或画布已变化，请重新核对");
    if (!options.unchanged()) throw new Error("画布已变化，请重新报价");
    if (!(await options.confirm(quote))) return undefined;
    requireCurrentTeamCanvasSession(session);
    if (!options.unchanged()) throw new Error("画布已变化，请重新报价");
    const confirmation = { canvasRevision: quote.canvasRevision, configRevision: quote.configRevision, rateRevision: quote.pricing.rateRevision, points: quote.pricing.points, ...(run.stepOperationId ? { stepOperationId: run.stepOperationId } : {}) };
    await options.beforeSubmit();
    requireCurrentTeamCanvasSession(session);
    if (!options.unchanged()) throw new Error("画布已变化，请重新报价");
    const result = checkedRun(session, await http.post<TeamWorkflowRun>(`${runPath(run.id)}/confirm`, confirmation, config(session)), run.id);
    if (result.memberId !== run.memberId || result.templateId !== run.templateId || result.instanceId !== run.instanceId || result.canvasNodeId !== run.canvasNodeId || result.canvasRevision !== run.canvasRevision || result.stepOperationId !== run.stepOperationId || JSON.stringify(result.referenceNodeIds || (result.referenceNodeId ? [result.referenceNodeId] : [])) !== JSON.stringify(expectedReferences) || JSON.stringify(result.referenceResourceIds || (result.referenceResourceId ? [result.referenceResourceId] : [])) !== JSON.stringify(run.referenceResourceIds || (run.referenceResourceId ? [run.referenceResourceId] : [])) || (result.status !== "cancelled" && result.status !== "waiting_confirmation" && result.points !== quote.pricing.points)) throw new Error("工作流回执不一致，请核对原操作");
    return result;
}
