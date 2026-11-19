import { runArtCritiquePipeline, type ArtCritiquePipelineOptions } from "@/lib/art-critique/pipeline";
import type { ArtCritiqueReport } from "@/lib/art-critique/contracts";
import type { ResponseFunctionTool, ResponseInputMessage, ToolResponseResult } from "@/services/api/image";
import { onStorageNamespaceChange } from "@/lib/user-scope";
import { assertArtCritiqueOwner, captureArtCritiqueOwner } from "@/services/team-art-critique-scope";
import type { TeamCanvasSession } from "@/services/team-canvas-session";
import type { AiConfig } from "@/stores/use-config-store";

export type TeamArtCritiqueStageRequest = {
    operationId: string;
    canvasId: string;
    canvasRevision: number;
    nodeId: string;
    sourceNodeId: string;
    modelKey: string;
    stage: string;
    system: string;
    text: string;
    tool: ResponseFunctionTool;
    maxOutputTokens: number;
};

export type TeamArtCritiqueQuote = {
    operationId: string;
    canvasId: string;
    canvasRevision: number;
    nodeId: string;
    sourceNodeId: string;
    resourceId: string;
    contentSha256: string;
    configRevision: number;
    pricing: { modelKey: string; stage: string; rateRevision: number; points: number };
    confirmation: string;
};

export type TeamArtCritiqueReceipt =
    | { state: "missing" }
    | { state: "received"; operationId: string; stage: string; confirmation: string; resourceId: string; contentSha256: string; canvasRevision: number; configRevision: number; response: ToolResponseResult }
    | { state: "ready"; operationId: string; stage: string; confirmation: string }
    | { state: "sending" | "unknown" | "not_sent" | "cancelled" | "failed"; operationId: string; stage: string };

export type TeamArtCritiqueTransport = {
    lookup: (session: TeamCanvasSession, runId: string, request: TeamArtCritiqueStageRequest, signal: AbortSignal) => Promise<TeamArtCritiqueReceipt>;
    quote: (session: TeamCanvasSession, request: TeamArtCritiqueStageRequest, signal: AbortSignal) => Promise<TeamArtCritiqueQuote>;
    submit: (session: TeamCanvasSession, runId: string, request: TeamArtCritiqueStageRequest, quote: TeamArtCritiqueQuote, signal: AbortSignal) => Promise<TeamArtCritiqueReceipt>;
    resume: (session: TeamCanvasSession, runId: string, request: TeamArtCritiqueStageRequest, signal: AbortSignal) => Promise<TeamArtCritiqueReceipt>;
};

export type TeamArtCritiqueJournal = {
    attempted: (key: string) => Promise<string | null>;
    markAttempted: (key: string, confirmation: string) => Promise<void>;
};

export function teamArtCritiqueStorageJournal(storage: Storage): TeamArtCritiqueJournal {
    return {
        async attempted(key) {
            const value = storage.getItem(key);
            if (value !== null && !/^[a-f0-9]{64}$/.test(value)) throw new Error("原批改调用记录无效，请先核对积分");
            return value;
        },
        async markAttempted(key, confirmation) {
            if (!/^[a-f0-9]{64}$/.test(confirmation)) throw new Error("批改报价无效");
            storage.setItem(key, confirmation);
            if (storage.getItem(key) !== confirmation) throw new Error("无法保存原批改调用记录");
        },
    };
}

function stageMessages(messages: ResponseInputMessage[], expectedImage: string) {
    if (messages.length !== 2) throw new Error("批改阶段消息无效");
    const system = messages[0] as { role?: unknown; content?: unknown };
    const user = messages[1] as { role?: unknown; content?: unknown };
    if (system.role !== "system" || typeof system.content !== "string" || user.role !== "user" || !Array.isArray(user.content) || user.content.length !== 2) throw new Error("批改阶段消息无效");
    const text = user.content[0] as { type?: unknown; text?: unknown };
    const image = user.content[1] as { type?: unknown; image_url?: { url?: unknown } };
    if (text?.type !== "text" || typeof text.text !== "string" || image?.type !== "image_url" || image.image_url?.url !== expectedImage) throw new Error("批改图片引用已变化");
    return { system: system.content, text: text.text };
}

function checkReceipt(receipt: TeamArtCritiqueReceipt, operationId: string, stage: string, confirmation: string | null): Extract<TeamArtCritiqueReceipt, { state: "received" }> | undefined {
    if (receipt.state === "missing") return undefined;
    if (receipt.operationId !== operationId || receipt.stage !== stage) throw new Error("原批改调用回执不匹配，请先核对积分");
    if (receipt.state !== "received") throw new Error("原批改调用尚未确认结果，请恢复原调用后核对积分");
    if (!/^[a-f0-9]{64}$/.test(receipt.confirmation) || (confirmation !== null && receipt.confirmation !== confirmation)) throw new Error("原批改调用确认信息不匹配，请先核对积分");
    if (!receipt.response || typeof receipt.response.content !== "string" || !Array.isArray(receipt.response.toolCalls)) throw new Error("原批改调用结果不完整，请先核对积分");
    return receipt;
}

export async function executeTeamArtCritique(input: {
    session: TeamCanvasSession;
    runId: string;
    nodeId: string;
    sourceNodeId: string;
    resourceId: string;
    canvasRevision: number;
    modelKey: string;
    maxOutputTokens: number;
    title: string;
    sourceFingerprint: string;
    signal: AbortSignal;
    confirm: (quote: TeamArtCritiqueQuote, signal: AbortSignal) => Promise<boolean>;
    transport: TeamArtCritiqueTransport;
    journal: TeamArtCritiqueJournal;
    onStage?: ArtCritiquePipelineOptions["onStage"];
    onStageOperation?: (request: TeamArtCritiqueStageRequest) => void;
    onSourceBound?: (source: { resourceId: string; contentSha256: string; canvasRevision: number; configRevision: number }) => void;
}): Promise<ArtCritiqueReport> {
    if (!input.runId || input.runId.length > 80 || !input.nodeId || !input.sourceNodeId || !input.resourceId || !input.modelKey || !Number.isSafeInteger(input.canvasRevision) || input.canvasRevision < 1 || !Number.isSafeInteger(input.maxOutputTokens) || input.maxOutputTokens < 1 || !input.session.auth.member.active || !["admin", "editor"].includes(input.session.auth.member.role)) throw new Error("团队批改参数或成员权限无效");
    const owner = captureArtCritiqueOwner(input.session);
    const controller = new AbortController();
    const abort = () => controller.abort();
    const stopWatching = onStorageNamespaceChange(abort);
    input.signal.addEventListener("abort", abort, { once: true });
    if (input.signal.aborted) abort();
    const assertActive = () => {
        assertArtCritiqueOwner(owner);
        if (controller.signal.aborted || !["admin", "editor"].includes(input.session.auth.member.role)) throw new DOMException("批改已停止或团队会话已切换", "AbortError");
    };
    const image = `resource:${input.resourceId}`;
    const stages = new Set<string>();
    let sourceBinding: { contentSha256: string; configRevision: number } | undefined;
    const bindSource = (value: { resourceId: string; contentSha256: string; canvasRevision: number; configRevision: number }) => {
        if (value.resourceId !== input.resourceId || value.canvasRevision !== input.canvasRevision || !/^[a-f0-9]{64}$/.test(value.contentSha256) || !Number.isSafeInteger(value.configRevision) || value.configRevision < 0) throw new Error("批改素材或模型配置已变化，请重新确认");
        if (sourceBinding && (sourceBinding.contentSha256 !== value.contentSha256 || sourceBinding.configRevision !== value.configRevision)) throw new Error("批改素材或模型配置已变化，请重新确认");
        sourceBinding = { contentSha256: value.contentSha256, configRevision: value.configRevision };
        input.onSourceBound?.({ resourceId: value.resourceId, contentSha256: value.contentSha256, canvasRevision: value.canvasRevision, configRevision: value.configRevision });
        assertActive();
    };
    let queue: Promise<void> = Promise.resolve();
    let fatal: unknown;
    const requestStage: NonNullable<ArtCritiquePipelineOptions["requestStage"]> = ({ messages, tool, toolName }) => {
        const next = queue.then(async () => {
            assertActive();
            if (stages.has(toolName) || stages.size >= 9 || tool.function.name !== toolName) throw new Error("批改阶段重复或超出上限");
            stages.add(toolName);
            const operationId = `${input.runId}:${toolName}`;
            const key = `team-art-critique:${JSON.stringify([owner.scope, input.session.auth.member.teamId, input.session.auth.member.id, input.session.canvasId, input.runId, toolName])}`;
            const request: TeamArtCritiqueStageRequest = { operationId, canvasId: input.session.canvasId, canvasRevision: input.canvasRevision, nodeId: input.nodeId, sourceNodeId: input.sourceNodeId, modelKey: input.modelKey, stage: toolName, ...stageMessages(messages, image), tool, maxOutputTokens: input.maxOutputTokens };
            input.onStageOperation?.(request);
            assertActive();
            const attempted = await input.journal.attempted(key);
            assertActive();
            const previous = await input.transport.lookup(input.session, input.runId, request, controller.signal);
            assertActive();
            if (previous.state === "ready") {
                if (!attempted || previous.operationId !== operationId || previous.stage !== toolName || previous.confirmation !== attempted) throw new Error("原批改调用确认信息不匹配，请先核对积分");
                const receipt = await input.transport.resume(input.session, input.runId, request, controller.signal);
                assertActive();
                const resumed = checkReceipt(receipt, operationId, toolName, attempted);
                if (!resumed) throw new Error("原批改调用尚未确认结果，请先核对积分");
                bindSource(resumed);
                return resumed.response;
            }
            const recovered = checkReceipt(previous, operationId, toolName, attempted);
            if (recovered) {
                bindSource(recovered);
                return recovered.response;
            }
            if (attempted) throw new Error("原批改调用尚未确认结果，请先核对积分，不能重复提交");
            const quote = await input.transport.quote(input.session, request, controller.signal);
            assertActive();
            if (quote.operationId !== operationId || quote.canvasId !== request.canvasId || quote.canvasRevision !== request.canvasRevision || quote.nodeId !== request.nodeId || quote.sourceNodeId !== request.sourceNodeId || quote.resourceId !== input.resourceId || quote.pricing.modelKey !== input.modelKey || quote.pricing.stage !== toolName || !Number.isSafeInteger(quote.pricing.rateRevision) || quote.pricing.rateRevision < 1 || !Number.isSafeInteger(quote.pricing.points) || quote.pricing.points < 0 || !/^[a-f0-9]{64}$/.test(quote.confirmation)) throw new Error("批改报价已变化，请重新确认");
            bindSource(quote);
            const approved = await input.confirm(quote, controller.signal);
            assertActive();
            if (!approved) throw new Error("已取消批改阶段积分确认");
            await input.journal.markAttempted(key, quote.confirmation);
            assertActive();
            const receipt = await input.transport.submit(input.session, input.runId, request, quote, controller.signal);
            assertActive();
            const result = checkReceipt(receipt, operationId, toolName, quote.confirmation);
            if (!result) throw new Error("原批改调用尚未确认结果，请先核对积分");
            bindSource(result);
            return result.response;
        });
        queue = next.then(() => undefined, (error: unknown) => { if (fatal === undefined) fatal = error; controller.abort(); });
        return next;
    };
    try {
        assertActive();
        const config = { textModel: input.modelKey } as AiConfig;
        const report = await runArtCritiquePipeline(config, { dataUrl: image, title: input.title, sourceFingerprint: input.sourceFingerprint }, {
            signal: controller.signal,
            requestStage,
            onStage: (stage) => { assertActive(); input.onStage?.(stage); },
        });
        assertActive();
        return report;
    } catch (error) {
        throw fatal ?? error;
    } finally {
        stopWatching();
        input.signal.removeEventListener("abort", abort);
        controller.abort();
    }
}
