import type { CanvasDocumentDelta } from "@/services/canvas-document-delta";
import { http } from "@/services/api/request";
import { taskDiagnosticHeaders } from "@/services/diagnostics/client-diagnostics";
import { getTeamCanvasSession } from "@/services/team-canvas-session";
import type { CanvasProject } from "@/stores/canvas/use-canvas-store";

export type WorkspaceCallerKind = "manual" | "assistant" | "external";

export type WorkspaceOperationResult<T = unknown> = {
    op: string;
    opId?: string;
    replayed: boolean;
    result: T;
    revision?: number;
    caller?: WorkspaceCallerKind;
};

export type CanvasDocumentCommitResult = {
    canvasId: string;
    revision: number;
    title?: string;
    updatedAt?: string;
};

export async function executeWorkspaceOperation<T>(
    op: string,
    body: { opId?: string; params: unknown; projectionRevision?: number },
    signal?: AbortSignal,
    headers?: Record<string, string>,
) {
    return http.post<WorkspaceOperationResult<T>>(`/ops/${encodeURIComponent(op)}`, body, { signal, headers });
}

export async function commitCanvasDocument(input: {
    operationId: string;
    canvasId: string;
    expectedRevision: number;
    document: Record<string, unknown>;
    delta?: CanvasDocumentDelta;
}) {
    const team = getTeamCanvasSession();
    if (team) {
        if (input.document.id !== input.canvasId) throw new Error("团队画布标识不匹配");
        const saved = await (await import("@/services/team-canvas-repository")).commitTeamCanvasProject(team, input.document as CanvasProject, input.expectedRevision, input);
        const revision = saved.revision!;
        return {
            op: "canvas.document.commit",
            opId: input.operationId,
            replayed: false,
            revision,
            result: { canvasId: saved.id, revision, title: saved.title, updatedAt: (saved as Partial<CanvasProject>).updatedAt },
        };
    }
    if (input.delta) {
        if (input.document.id !== input.canvasId || !input.operationId || !Number.isSafeInteger(input.expectedRevision) || input.expectedRevision < 1) {
            throw new Error("画布增量提交标识或版本无效");
        }
        const result = await http.patch<WorkspaceOperationResult<CanvasDocumentCommitResult>>(
            `/canvas-projects/${encodeURIComponent(input.canvasId)}`,
            { opId: input.operationId, expectedRevision: input.expectedRevision, delta: input.delta },
        );
        if (result.opId !== input.operationId || result.result?.canvasId !== input.canvasId ||
            result.revision !== input.expectedRevision + 1 || result.result.revision !== result.revision) {
            throw new Error("画布增量回执不匹配，已保留本地编辑");
        }
        return result;
    }
    return executeWorkspaceOperation<CanvasDocumentCommitResult>("canvas.document.commit", {
        opId: input.operationId,
        params: {
            canvasId: input.canvasId,
            expectedRevision: input.expectedRevision,
            document: input.document,
        },
    });
}

export type CanvasTaskBindReceipt = {
    applied?: boolean;
    projectionRevision?: number;
    updatedAt?: string;
    canvasId?: string;
    nodeId?: string;
    taskId?: string;
    outputIndex?: number;
    effectKey?: string;
    mediaType?: string;
    assetId?: string;
    resourceId?: string;
    storageKey?: string;
    content?: string;
    revision?: number;
    alreadyBound?: boolean;
    bindingStatus?: "bound" | "deleted" | "replaced" | "cleared";
    historical?: {
        taskId?: string;
        content?: string;
        storageKey?: string;
        assetId?: string;
        resourceId?: string;
        revision?: number;
    };
    canvas?: CanvasProjectLike;
    node?: {
        id?: string;
        type?: string;
        width?: number;
        height?: number;
        title?: string;
        position?: { x?: number; y?: number };
        metadata?: Record<string, unknown>;
    };
};

type CanvasProjectLike = {
    id?: string;
    revision?: number;
    nodes?: CanvasTaskBindReceipt["node"][];
    [key: string]: unknown;
};

export type ConversationMessageAttachReceipt = {
    applied?: boolean;
    conversationId?: string;
    messageId?: string;
    taskId?: string;
    outputIndex?: number;
    effectKey?: string;
    mediaType?: string;
    assetId?: string;
    resourceId?: string;
    storageKey?: string;
    content?: string;
    resultUrls?: string[];
    revision?: number;
    alreadyBound?: boolean;
    bindingStatus?: "bound" | "deleted" | "replaced";
    historical?: {
        taskId?: string;
        content?: string;
        resultUrls?: string[];
        revision?: number;
    };
    conversation?: Record<string, unknown>;
    message?: Record<string, unknown>;
};

export async function attachConversationMessage(input: {
    operationId: string;
    conversationId: string;
    taskId: string;
    messageId: string;
    outputIndex?: number;
    signal?: AbortSignal;
}) {
    return executeWorkspaceOperation<ConversationMessageAttachReceipt>(
        "conversation.message.attach",
        {
            opId: input.operationId,
            params: {
                conversationId: input.conversationId,
                taskId: input.taskId,
                messageId: input.messageId,
                outputIndex: input.outputIndex ?? 0,
            },
        },
        input.signal,
    );
}

export async function bindCanvasTaskOutput(input: {
    operationId: string;
    canvasId: string;
    taskId: string;
    nodeId: string;
    outputIndex?: number;
    signal?: AbortSignal;
    traceId?: string;
    projectionRevision?: number;
}) {
    return executeWorkspaceOperation<CanvasTaskBindReceipt>(
        "canvas.task.bind",
        {
            opId: input.operationId,
            ...(input.projectionRevision ? { projectionRevision: input.projectionRevision } : {}),
            params: {
                canvasId: input.canvasId,
                taskId: input.taskId,
                nodeId: input.nodeId,
                outputIndex: input.outputIndex ?? 0,
            },
        },
        input.signal,
        taskDiagnosticHeaders(input.taskId, input.traceId),
    );
}
