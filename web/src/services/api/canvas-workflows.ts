import { getTeamCanvasSession, isTeamCanvasContext, requireCurrentTeamCanvasSession } from "@/services/team-canvas-session";
import { compactApiParams, http, type HttpRequestConfig } from "./request";

export type WorkflowMediaType = "image" | "video" | "audio" | "text";
export type WorkflowNodeRole = "input" | "constant" | "operation" | "generation" | "depth";
export type WorkflowOperation = {
    unavailableReason?: string;
    id: string; version: number; name: string; outputType: WorkflowMediaType;
    inputs: Array<{ id: string; label: string; mediaType: WorkflowMediaType; required: boolean; multiple: boolean }>;
    fields: Array<{ key: string; label: string; type: string; min?: number; max?: number; options?: Array<{ label: string; value: string; capabilities?: { video?: { ratios?: string[]; resolutions?: string[]; defaultRatio?: string; defaultResolution?: string; references?: { maxVideos?: number; maxVideoTotalDurationSeconds?: number } } } }> }>;
};
export type WorkflowValue = { resourceId?: string; text?: string };
export type WorkflowNode = WorkflowValue & {
    id: string;
    title: string;
    mediaType: WorkflowMediaType;
    role: WorkflowNodeRole;
    sourceTaskId?: string;
    videoDurationSourceNodeId?: string;
    useDefault?: boolean;
    operationId?: string;
    operationVersion?: number;
    config?: Record<string, string | number | boolean>;
};
export type WorkflowDefinition = {
    version: 1;
    nodes: WorkflowNode[];
    edges: Array<{ fromNodeId: string; toNodeId: string; fromPort?: string; toPort?: string; order?: number }>;
    outputNodeIds: string[];
    positions?: Record<string, { x: number; y: number }>;
    editorLayoutVersion?: number;
    presentationVersion?: number;
};
export type CanvasWorkflow = {
    id: string;
    name: string;
    description: string;
    definition: WorkflowDefinition;
    createdAt: string;
    updatedAt: string;
    revision?: number;
};
export type WorkflowOutput = WorkflowValue & { nodeId: string; mediaType: WorkflowMediaType };
export type WorkflowRun = {
    id: string;
    version?: number;
    templateId: string;
    templateName: string;
    templateRevision?: number;
    status: "queued" | "running" | "paused" | "succeeded" | "failed" | "cancelled";
    error?: string;
    steps: Array<WorkflowValue & { nodeId: string; title: string; status: "pending" | "running" | "waiting_selection" | "blocked" | "succeeded" | "failed" | "cancelled"; taskId?: string; error?: string; candidates?: WorkflowValue[] }>;
    outputs: WorkflowOutput[];
    createdAt: string;
    updatedAt: string;
};

const workflowPath = (id: string) => `/canvas-workflows/${encodeURIComponent(id)}`;
const runPath = (id: string) => `/canvas-workflow-runs/${encodeURIComponent(id)}`;

function workflowRequest<T>(config: HttpRequestConfig | undefined, send: (prefix: string, options?: HttpRequestConfig) => Promise<T>): Promise<T> {
    const team = getTeamCanvasSession();
    if (!team) {
        if (isTeamCanvasContext()) return Promise.reject(new Error("团队画布会话尚未就绪"));
        return send("", config);
    }
    requireCurrentTeamCanvasSession(team);
    return send("/team", { ...config, headers: { ...config?.headers, Authorization: `Bearer ${team.auth.session}` } }).then(result => {
        requireCurrentTeamCanvasSession(team);
        return result;
    });
}

function personalRunRequest<T>(send: () => Promise<T>): Promise<T> {
    if (isTeamCanvasContext()) return Promise.reject(new Error("团队工作流暂不支持运行，请等待团队积分执行接入"));
    return send();
}

export type CanvasWorkflowPage = { workflows: CanvasWorkflow[]; nextCursor?: string };

export function listCanvasWorkflows(config?: HttpRequestConfig, page?: { limit?: number; cursor?: string }) {
    return workflowRequest(config, async (prefix, options) => {
        const data = await http.get<CanvasWorkflowPage>(`${prefix}/canvas-workflows`, page
            ? { ...options, params: { ...options?.params, ...compactApiParams(page) } }
            : options);
        if (!Array.isArray(data?.workflows) || data.workflows.some(item => !item?.id) ||
            (data.nextCursor !== undefined && (typeof data.nextCursor !== "string" || !data.nextCursor || !data.workflows.length || data.nextCursor === page?.cursor))) {
            throw new Error("工作流列表不完整，请刷新后重试");
        }
        return data;
    });
}
export const getCanvasWorkflow = (id: string, config?: HttpRequestConfig) => workflowRequest(config, (prefix, options) => http.get<CanvasWorkflow>(`${prefix}${workflowPath(id)}`, options));
export const saveCanvasWorkflow = (input: { name: string; description: string; definition: WorkflowDefinition }, config?: HttpRequestConfig) => workflowRequest(config, (prefix, options) => http.post<CanvasWorkflow>(`${prefix}/canvas-workflows`, input, options));
export const deleteCanvasWorkflow = (id: string, config?: HttpRequestConfig) => workflowRequest(config, (prefix, options) => http.delete(`${prefix}${workflowPath(id)}`, options));
export const listWorkflowRuns = (id: string, config?: HttpRequestConfig) => personalRunRequest(() => http.get<{ runs: WorkflowRun[] }>(`${workflowPath(id)}/runs`, config));
export const startWorkflowRun = (id: string, input: { clientOperationId: string; templateRevision?: number; inputs: Record<string, WorkflowValue> }, config?: HttpRequestConfig) => personalRunRequest(() => http.post<WorkflowRun>(`${workflowPath(id)}/runs`, input, config));
export const getWorkflowRun = (id: string, config?: HttpRequestConfig) => personalRunRequest(() => http.get<WorkflowRun>(runPath(id), config));
export const waitWorkflowChanges = (items: { id: string; version?: number }[], signal: AbortSignal) => personalRunRequest(() =>
    http.post<{ runs: WorkflowRun[] }>("/canvas-workflow-runs/changes", { items, waitMs: 15_000 }, { signal, timeout: 22_000 }));
export const pauseWorkflowRun = (id: string, config?: HttpRequestConfig) => personalRunRequest(() => http.post<WorkflowRun>(`${runPath(id)}/pause`, {}, config));
export const resumeWorkflowRun = (id: string, config?: HttpRequestConfig) => personalRunRequest(() => http.post<WorkflowRun>(`${runPath(id)}/resume`, {}, config));
export const selectWorkflowImage = (id: string, input: { nodeId: string; resourceId: string }, config?: HttpRequestConfig) => personalRunRequest(() => http.post<WorkflowRun>(`${runPath(id)}/select-image`, input, config));
export const retryWorkflowRun = (id: string, expectedVersion?: number, config?: HttpRequestConfig) => personalRunRequest(() =>
    http.post<WorkflowRun>(`${runPath(id)}/retry`, { expectedVersion }, config));
export const cancelWorkflowRun = (id: string, config?: HttpRequestConfig) => personalRunRequest(() => http.post<WorkflowRun>(`${runPath(id)}/cancel`, {}, config));
export const getWorkflowEditor = (id: string, revision?: number, config?: HttpRequestConfig) => workflowRequest({ ...config, params: revision ? { revision } : undefined }, (prefix, options) => http.get<{ workflow: CanvasWorkflow; operations: WorkflowOperation[] }>(`${prefix}${workflowPath(id)}/editor`, options));
export const updateCanvasWorkflow = (id: string, input: { name: string; description: string; definition: WorkflowDefinition; expectedRevision: number }, config?: HttpRequestConfig) => workflowRequest(config, (prefix, options) => http.put<CanvasWorkflow>(`${prefix}${workflowPath(id)}`, input, options));
export const validateCanvasWorkflow = (definition: WorkflowDefinition, config?: HttpRequestConfig, context?: { templateId: string; templateRevision: number }) => workflowRequest(config, (prefix, options) => http.post<{ valid: boolean; definition: WorkflowDefinition }>(`${prefix}/canvas-workflows/validate`, { definition, ...context }, options));
export const listWorkflowOperations = (config?: HttpRequestConfig) => workflowRequest(config, (prefix, options) => http.get<{ operations: WorkflowOperation[] }>(`${prefix}/canvas-workflow-operations`, options));
