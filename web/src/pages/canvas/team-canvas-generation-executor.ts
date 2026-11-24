import type { Dispatch, SetStateAction } from "react";
import { canonicalize } from "json-canonicalize";

import { createClientId } from "@/lib/client-id";
import { buildNodeGenerationContext, compileNodeGenerationReferences } from "@/components/canvas/canvas-node-generation";
import { canvasGenerationMentionMatches, getMentionResourceNodes, hasCanvasMentionBoundary, referencedAssetIdsInPrompt, reorderCanvasResourceConnections } from "@/lib/canvas/canvas-resource-references";
import { buildVideoGenerationMetadata } from "@/lib/canvas/canvas-project-generation";
import { createCanvasNode } from "@/lib/canvas/canvas-project-domain";
import { findAvailableGenerationGroupPosition } from "@/lib/canvas/canvas-generation-layout";
import { isVideoResolutionMatch, parseVideoBoolean } from "@/lib/video-generation-options";
import { modelCapabilityConfigFor, resolveVideoRatioValue, resolveVideoResolutionValue } from "@/lib/model-capabilities";
import { buildTextRewritePrompt } from "@/lib/prompts";
import { PromptTemplateOperation } from "@/lib/prompts/operations";
import { acquireTeamDrawingExportGuard, type TeamDrawingExportGuard } from "@/lib/canvas/canvas-drawing-guard";
import { mediaConversionSourceFingerprint } from "@/lib/media-conversion/contracts";
import { resourceIdFromStorageKey } from "@/lib/resource-reference";
import { queryGenerationTask, type GenerationTask } from "@/services/api/task-center";
import { teamCanvas, teamGenerationCapabilities, teamGenerationStatusByTask, type TeamCanvas, type TeamGenerationBatchQuote, type TeamGenerationCharge, type TeamGenerationQuote } from "@/services/api/team-member";
import { TeamGenerationQuoteError, teamCanvasGeneration, type TeamTextGenerationQuote } from "@/services/team-canvas-generation";
import { teamCanvasCatalog, teamCanvasModel, teamFixedVideoAudio, teamModelSupportsFirstFrame } from "@/services/team-canvas-models";
import { persistCanvasDocument, refreshLocalCanvasProjectIfChanged } from "@/services/local-workspace-repository";
import { assertCanvasSaveOwner, captureCanvasSaveOwner } from "@/services/canvas-backend-save-owner";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import { useCanvasStore } from "@/stores/canvas/use-canvas-store";
import type { AiConfig } from "@/stores/use-config-store";
import { CanvasNodeType, type CanvasConnection, type CanvasNodeData, type CanvasNodeMetadata } from "@/types/canvas";
import { loadTeamGenerationAssets, verifyTeamGenerationAssetsUnchanged, type TeamGenerationAssetSnapshot } from "./team-canvas-generation-assets";
import { applyPreparedTeamFirstFrame } from "./team-canvas-first-frame-nodes";
import { remapTeamVideoPromptReferences, remapTeamVideoReferenceOrder, teamVideoFrameRoles, verifyTeamVideoFrameQuote } from "./team-canvas-video-frames";
import { isTeamDrawingImage, normalizeTeamConversionSources, verifyTeamDrawingReferences } from "./team-canvas-generation-special-references";

type MediaMode = "image" | "video" | "audio";
type TeamPromptMetadata = CanvasNodeMetadata & { teamGenerationPromptInput?: string; teamGenerationCompiledPrompt?: string; teamGenerationAssetId?: string; teamGenerationAssetRevision?: string };
type TeamReferenceIds = Record<MediaMode, string[]> & { audioCharacterNodeId?: string };
type TeamQuoteExpectation = { mode: MediaMode; modelKey: string; references: TeamReferenceIds; nodes: CanvasNodeData[]; connections?: CanvasConnection[] };
type TeamVideoSelection = Pick<CanvasNodeMetadata, "videoStartFrameNodeId" | "videoEndFrameNodeId" | "videoMiddleFrameNodeId" | "videoMiddleFrameTime" | "videoReferenceOrder"> & { videoEditOperation: "image_to_video" | "reference_to_video" };

class TeamConversionQuoteMismatchError extends TeamGenerationQuoteError {}

function isTeamConversionImage(node: CanvasNodeData, nodes: CanvasNodeData[], connections: CanvasConnection[]) {
    const state = node.metadata?.mediaConversion;
    const key = state?.resultStorageKey || "";
    const incoming = connections.filter((edge) => edge.toNodeId === node.id);
    const source = incoming.length === 1 ? nodes.find((item) => item.id === incoming[0].fromNodeId) : undefined;
    return node.type === CanvasNodeType.MediaConversion && state?.status === "completed" && state.outputKind === "image"
        && Boolean(resourceIdFromStorageKey(key).trim()) && node.metadata?.storageKey === key
        && Boolean(source && (source.type === CanvasNodeType.Image || source.type === CanvasNodeType.Video)
            && state.sourceNodeId === source.id && state.sourceFingerprint === mediaConversionSourceFingerprint(source));
}

function hasConversionReference(expected: TeamQuoteExpectation | undefined) {
    return Boolean(expected?.references.image.some((id) => expected.nodes.some((node) => node.id === id && node.type === CanvasNodeType.MediaConversion)));
}

function conversionQuoteError(error: unknown, expected: TeamQuoteExpectation | undefined) {
    return error instanceof TeamGenerationQuoteError && !(error instanceof TeamConversionQuoteMismatchError) && hasConversionReference(expected)
        ? new TeamGenerationQuoteError(error, "团队转换图片暂时无法完成积分报价，本次尚未提交生成，请稍后重试。")
        : error;
}

function drawingReferenceIds(expected: TeamQuoteExpectation) {
    return expected.references.image.filter((id) => expected.nodes.some((node) => node.id === id && node.type === CanvasNodeType.Drawing));
}

async function verifySavedSpecialReferences(session: TeamCanvasSession, expected: TeamQuoteExpectation[], revision: number, signal: AbortSignal, read: typeof teamCanvas) {
    const special = expected.flatMap((item) => item.references.image.filter((id) => item.nodes.some((node) => node.id === id && (node.type === CanvasNodeType.Drawing || node.type === CanvasNodeType.MediaConversion))).map((id) => ({ id, item })));
    if (!special.length) return;
    const saved: TeamCanvas = await read(session.auth.session, session.canvasId, signal);
    signal.throwIfAborted();
    requireCurrentTeamCanvasSession(session);
    if (saved.id !== session.canvasId || saved.revision !== revision || !Array.isArray(saved.nodes) || !Array.isArray(saved.connections)) throw new Error("团队画布保存版本尚未确认，请重新报价");
    for (const { id, item } of special) {
        const original = item.nodes.find((node) => node.id === id);
        const current = saved.nodes.find((node) => node.id === id);
        if (!original || !current || original.type !== current.type) throw new Error("参考素材与已保存画布不一致，请重新报价");
        if (current.type === CanvasNodeType.MediaConversion) {
            if (!isTeamConversionImage(current, saved.nodes, saved.connections) || canonicalize(current.metadata?.mediaConversion) !== canonicalize(original.metadata?.mediaConversion) || current.metadata?.storageKey !== original.metadata?.storageKey) throw new Error("转换来源与已保存画布不一致，请重新转换");
        } else if (!isTeamDrawingImage(current) || current.metadata?.drawingId !== original.metadata?.drawingId || current.metadata?.drawingRevision !== original.metadata?.drawingRevision || current.metadata?.drawingShapeCount !== original.metadata?.drawingShapeCount || current.metadata?.drawingPageCount !== original.metadata?.drawingPageCount) throw new Error("绘图与已保存画布不一致，请重新报价");
    }
}

type TeamGenerationInput = {
    session: TeamCanvasSession;
    nodeId: string;
    mode: "text" | MediaMode;
    prompt: string;
    config: AiConfig;
    nodesRef: { current: CanvasNodeData[] };
    connectionsRef: { current: CanvasConnection[] };
    setNodes: Dispatch<SetStateAction<CanvasNodeData[]>>;
    setConnections: Dispatch<SetStateAction<CanvasConnection[]>>;
    signal: AbortSignal;
    confirm(quote: TeamGenerationQuote | TeamTextGenerationQuote, count: number, points: number, actualPrompt?: string): Promise<boolean>;
};

export async function syncTeamGenerationCanvas(session: TeamCanvasSession, charges: TeamGenerationCharge[], assertCurrent?: () => void) {
    const owner = captureCanvasSaveOwner();
    const assertActive = () => {
        assertCurrent?.();
        requireCurrentTeamCanvasSession(session);
        if (owner.team !== session) throw new DOMException("Aborted", "AbortError");
        assertCanvasSaveOwner(owner, session.canvasId);
    };
    assertActive();
    await refreshLocalCanvasProjectIfChanged(session.canvasId, assertActive);
    assertActive();
    const project = useCanvasStore.getState().openProject(session.canvasId);
    if (!project || charges.some((charge) => !project.nodes.some((node) => node.id === charge.nodeId && node.metadata?.taskId === charge.taskId))) {
        throw new Error("画布尚未同步原生成任务，请继续核对");
    }
}

function normalizeTeamVideoSource(source: CanvasNodeData, mode: MediaMode): CanvasNodeData {
    if (mode !== "video" || source.metadata?.videoEditOperation !== "text_to_video") return source;
    const metadata = { ...source.metadata };
    delete metadata.videoEditOperation;
    return { ...source, metadata };
}

function assertSupported(source: CanvasNodeData, mode: MediaMode, prompt: string, nodes: CanvasNodeData[], connections: CanvasConnection[]) {
    const meta = source.metadata || {};
    const fields = meta as Record<string, unknown>;
    if ((meta.promptTemplateOperation || meta.promptTemplateVariables) && (!meta.promptTemplateVariables || !((mode === "image" && meta.promptTemplateOperation === PromptTemplateOperation.StoryboardFirstFrame) || (mode === "video" && meta.promptTemplateOperation === PromptTemplateOperation.StoryboardVideo)))) throw new Error("当前提示词模板暂不支持团队积分生成");
    if (meta.stylePresetId || meta.styleProfileJson || meta.styleExecutionPlan || meta.skillIds?.length || meta.skillVersions?.length || meta.skillFiles?.length || fields.skillSnapshot != null || meta.portraitTexture || meta.cameraControl?.enabled) throw new Error("当前提示词增强功能暂不支持团队积分生成");
    if (mode === "audio" && meta.audioInstructions?.trim()) throw new Error("声音指令暂不支持团队积分生成");
    if (mode === "video" && (meta.videoEditOperation || fields.videoOperation || fields.videoMiddleFrameTime || fields.videoReferenceOrder || fields.videoH3Options || fields.providerOptions || fields.videoStartFrameNodeId || fields.videoEndFrameNodeId || fields.videoMiddleFrameNodeId || parseVideoBoolean(meta.watermark) || parseVideoBoolean(meta.draft) || parseVideoBoolean(meta.returnLastFrame))) throw new Error("当前视频高级选项暂不支持团队积分生成");
    if (mode === "image" && (fields.providerOptions || meta.seedreamMode || meta.seedreamMaxImages || meta.seedreamOutputFormat || meta.seedreamOptimize || parseVideoBoolean(meta.seedreamWatermark))) throw new Error("当前图片高级选项暂不支持团队积分生成");
    const referenced = new Set(connections.filter((edge) => edge.toNodeId === source.id).map((edge) => edge.fromNodeId));
    const mentionedNodes = [...prompt.matchAll(/@\[node:([^\]]+)\]/gu)].map((match) => match[1]);
    if (nodes.some((node) => node.type === CanvasNodeType.Skill && (referenced.has(node.id) || mentionedNodes.includes(node.id)))) throw new Error("技能引用暂不支持当前团队生成");
    const recipients = new Set([source.id, ...connections.filter((edge) => edge.fromNodeId === source.id && nodes.some((node) => node.id === edge.toNodeId && node.type === CanvasNodeType.Config)).map((edge) => edge.toNodeId)]);
    const conversions = connections.filter((edge) => recipients.has(edge.toNodeId)).map((edge) => nodes.find((node) => node.id === edge.fromNodeId)).filter((node): node is CanvasNodeData => node?.type === CanvasNodeType.MediaConversion);
    if (conversions.some((node) => !isTeamConversionImage(node, nodes, connections))) throw new Error("转换结果尚未保存为可核对的团队图片，请重新转换");
    const drawings = connections.filter((edge) => recipients.has(edge.toNodeId)).map((edge) => nodes.find((node) => node.id === edge.fromNodeId)).filter((node): node is CanvasNodeData => node?.type === CanvasNodeType.Drawing);
    if (drawings.some((node) => !isTeamDrawingImage(node))) throw new Error("绘图尚未确认保存，请先保存绘图");
}

function originalTeamGenerationPrompt(source: CanvasNodeData, prompt: string) {
    const metadata = (source.metadata || {}) as TeamPromptMetadata;
    return metadata.teamGenerationCompiledPrompt === prompt && typeof metadata.teamGenerationPromptInput === "string" ? metadata.teamGenerationPromptInput : prompt;
}

function teamGenerationAssetNode(snapshot: TeamGenerationAssetSnapshot, source: CanvasNodeData, nodes: CanvasNodeData[]): CanvasNodeData {
    const { asset, revision } = snapshot;
    const metadata: TeamPromptMetadata = { assetId: asset.id, teamGenerationAssetId: asset.id, teamGenerationAssetRevision: revision, status: "success" };
    if (asset.kind === "text") metadata.content = asset.data.content;
    else if (asset.kind === "image") Object.assign(metadata, { content: asset.data.dataUrl, storageKey: asset.data.storageKey, mimeType: asset.data.mimeType, bytes: asset.data.bytes, naturalWidth: asset.data.width, naturalHeight: asset.data.height });
    else if (asset.kind === "video") Object.assign(metadata, { content: asset.data.url, storageKey: asset.data.storageKey, mimeType: asset.data.mimeType, bytes: asset.data.bytes, naturalWidth: asset.data.width, naturalHeight: asset.data.height, durationMs: asset.data.durationMs });
    else if (asset.kind === "audio") Object.assign(metadata, { content: asset.data.url, storageKey: asset.data.storageKey, mimeType: asset.data.mimeType, bytes: asset.data.bytes, durationMs: asset.data.durationMs });
    else throw new Error("当前素材类型暂不支持团队生成");
    const type = asset.kind === "text" ? CanvasNodeType.Text : asset.kind === "image" ? CanvasNodeType.Image : asset.kind === "video" ? CanvasNodeType.Video : CanvasNodeType.Audio;
    const target = createCanvasNode(type, { x: 0, y: 0 }, metadata);
    const existing = nodes.find((node) => node.type === type && canonicalize(node.metadata) === canonicalize(target.metadata));
    if (existing) return existing;
    target.id = createClientId();
    target.title = asset.title || "团队素材";
    target.position = findAvailableGenerationGroupPosition(nodes, { x: source.position.x - target.width - 120, y: source.position.y }, target);
    return target;
}

export function prepareTeamGenerationNode(input: {
    session: TeamCanvasSession;
    source: CanvasNodeData;
    mode: MediaMode;
    prompt: string;
    config: AiConfig;
    nodes: CanvasNodeData[];
    connections: CanvasConnection[];
    previousMayRetry: boolean;
    assetSnapshots?: TeamGenerationAssetSnapshot[];
}, videoSelection?: TeamVideoSelection): { nodes: CanvasNodeData[]; connections: CanvasConnection[]; nodeId: string; count: number; modelKey: string; references: TeamReferenceIds } {
    const { session, mode, prompt, config, nodes, connections } = input;
    if (mode === "video" && (input.source.metadata?.videoEditOperation === "image_to_video" || input.source.metadata?.videoEditOperation === "reference_to_video" || input.source.metadata?.videoStartFrameNodeId || input.source.metadata?.videoEndFrameNodeId || input.source.metadata?.videoMiddleFrameNodeId || input.source.metadata?.videoReferenceOrder != null)) {
        const source = input.source;
        const meta = source.metadata!;
        const hasRoleConnection = getMentionResourceNodes(source.id, nodes, connections).some((node) => node.metadata?.workflowKind === "character");
        const frameId = meta.videoStartFrameNodeId;
        const frameIds = [...new Set([frameId, meta.videoEndFrameNodeId, meta.videoMiddleFrameNodeId].filter((id): id is string => Boolean(id)))];
        if (hasRoleConnection && !frameIds.length && meta.videoEditOperation !== "reference_to_video") throw new Error("角色视频的自定义参考顺序需要参考生视频模式");
        if (hasRoleConnection && (Boolean(meta.videoMiddleFrameNodeId) !== (meta.videoMiddleFrameTime != null))) throw new Error("请为中间帧填写其出现时间");
        if (meta.videoEditOperation && !["image_to_video", "reference_to_video", "text_to_video"].includes(meta.videoEditOperation)) throw new Error("当前视频操作暂不支持团队积分生成");
        const operation: "reference_to_video" | "image_to_video" = meta.videoEditOperation === "reference_to_video" ? "reference_to_video" : "image_to_video";
        if (source.type !== CanvasNodeType.Video || (!frameIds.length && operation !== "reference_to_video") || new Set(nodes.map((node) => node.id)).size !== nodes.length) throw new Error("视频参考素材身份不明确，请先核对");
        for (const id of frameIds) {
            const frame = nodes.find((node) => node.id === id && node.type === CanvasNodeType.Image && node.metadata?.workflowKind !== "character");
            if (!frame?.metadata?.storageKey?.startsWith("resource:") || !resourceIdFromStorageKey(frame.metadata.storageKey) || frame.metadata.status === "loading" || ["queued", "running"].includes(frame.metadata.taskStatus || "") || ["submitting", "unknown"].includes(frame.metadata.generationSubmissionState || "")) throw new Error("视频关键帧尚未保存，请先核对");
            if (connections.filter((edge) => edge.toNodeId === source.id && edge.fromNodeId === id).length !== 1) throw new Error("视频与关键帧的连接已变化，请先核对");
        }
        const rows = nodes.flatMap((node) => node.type === CanvasNodeType.Script ? (node.metadata?.storyboard?.rows || []).filter((row) => row.videoNodeId === source.id).map((row) => ({ node, row })) : []);
        const storyboardEdges = connections.filter((edge) => edge.toNodeId === source.id && edge.fromHandleId?.startsWith("row:"));
        const storyboard = rows.length > 0 || storyboardEdges.length > 0;
        if (storyboard) {
            if (!meta.taskId || !input.previousMayRetry || meta.content || meta.storageKey || meta.status === "loading" || ["submitting", "unknown"].includes(meta.generationSubmissionState || "")) throw new Error("镜头原任务尚未确认可以重做，请先核对原操作");
            if (!frameId || rows.length !== 1 || !rows[0].row.id || rows[0].row.imageNodeId !== frameId || storyboardEdges.length !== 1 || storyboardEdges[0].fromNodeId !== rows[0].node.id || storyboardEdges[0].fromHandleId !== `row:${rows[0].row.id}`) throw new Error("镜头与首帧的连接已变化，请先核对");
        }
        const cleanMetadata = { ...meta };
        delete cleanMetadata.videoEditOperation;
        delete cleanMetadata.videoStartFrameNodeId;
        delete cleanMetadata.videoEndFrameNodeId;
        delete cleanMetadata.videoMiddleFrameNodeId;
        delete cleanMetadata.videoMiddleFrameTime;
        delete cleanMetadata.videoReferenceOrder;
        const cleanSource = { ...source, metadata: cleanMetadata };
        const selection = { videoEditOperation: operation, videoStartFrameNodeId: frameId, videoEndFrameNodeId: meta.videoEndFrameNodeId, videoMiddleFrameNodeId: meta.videoMiddleFrameNodeId, videoMiddleFrameTime: meta.videoMiddleFrameTime, videoReferenceOrder: meta.videoReferenceOrder };
        const prepared = prepareTeamGenerationNode({ ...input, source: cleanSource, nodes: nodes.map((node) => node.id === source.id ? cleanSource : node) }, hasRoleConnection && !storyboard ? selection : undefined);
        const hasCharacters = prepared.references.image.some((id) => nodes.find((node) => node.id === id)?.metadata?.workflowKind === "character");
        const model = teamCanvasModel(session, prepared.modelKey);
        const videoProfile = model?.capabilityConfig?.video;
        if ((model?.protocol === "newapi-channel-2" || model?.protocol === "newapi-video-references") && operation === "reference_to_video" && !frameIds.length && meta.videoMiddleFrameTime == null && !hasCharacters && !storyboard && videoProfile?.operations.includes(operation)) {
            const order = remapTeamVideoReferenceOrder(meta.videoReferenceOrder, prepared.references, prepared.nodes) || [];
            const referenceOrder = [...new Set([...order, ...prepared.references.image, ...prepared.references.video, ...prepared.references.audio])];
            const nextConnections = reorderCanvasResourceConnections(prepared.nodeId, referenceOrder, prepared.nodes, prepared.connections);
            const references = {
                image: referenceOrder.filter((id) => prepared.references.image.includes(id)),
                video: referenceOrder.filter((id) => prepared.references.video.includes(id)),
                audio: referenceOrder.filter((id) => prepared.references.audio.includes(id)),
            };
            const nextNodes = prepared.nodes.map((node) => {
                if (node.id === prepared.nodeId) {
                    const metadata: TeamPromptMetadata = { ...node.metadata };
                    const compiled = remapTeamVideoPromptReferences(metadata.composerContent || metadata.prompt || "", prepared.references, { videoReferenceOrder: order });
                    return { ...node, metadata: { ...metadata, prompt: compiled, composerContent: compiled, teamGenerationCompiledPrompt: compiled } };
                }
                return node.id === source.id ? source : node;
            });
            return { ...prepared, nodes: nextNodes, connections: nextConnections, references };
        }
        if (!prepared.modelKey.startsWith("beeftv::") || !videoProfile?.operations.includes(operation) || (frameIds.length > 0 && !teamModelSupportsFirstFrame(model))) throw new Error("当前团队模型暂不支持所选视频操作");
        if (hasCharacters && (!model?.videoCapabilitiesVersion?.trim() || (frameIds.length && !videoProfile.operationFrameRoles?.[operation]?.includes(teamVideoFrameRoles(meta))))) throw new Error("当前团队模型未声明所选角色和关键帧组合");
        if (storyboard) {
            const restored = applyPreparedTeamFirstFrame(prepared, cleanSource, frameId!, prompt, input.assetSnapshots || []);
            Object.assign(prepared, restored, { nodeId: source.id });
        }
        if (prepared.count !== 1 || (!frameIds.length && prepared.references.image.length + prepared.references.video.length + prepared.references.audio.length === 0) || frameIds.some((id) => prepared.references.image.filter((item) => item === id).length !== 1 || prepared.connections.filter((edge) => edge.toNodeId === prepared.nodeId && edge.fromNodeId === id).length !== 1)) throw new Error("视频参考素材或生成数量与报价不一致，请重新选择");
        if (hasRoleConnection && !storyboard) return { ...prepared, nodes: prepared.nodes.map((node) => prepared.nodeId !== source.id && node.id === source.id ? source : node) };
        const referenceOrder = remapTeamVideoReferenceOrder(meta.videoReferenceOrder, prepared.references, prepared.nodes);
        const restoredNodes = prepared.nodes.map((node): CanvasNodeData => {
            if (node.id === prepared.nodeId) {
                const metadata: CanvasNodeMetadata = { ...node.metadata, ...selection, videoReferenceOrder: referenceOrder };
                if (hasCharacters) return { ...node, metadata };
                const compiled = remapTeamVideoPromptReferences(metadata.composerContent || metadata.prompt || "", prepared.references, metadata);
                return { ...node, metadata: { ...metadata, prompt: compiled, composerContent: compiled, teamGenerationCompiledPrompt: compiled } as TeamPromptMetadata };
            }
            return prepared.nodeId !== source.id && node.id === source.id ? source : node;
        });
        return { ...prepared, nodes: restoredNodes };
    }
    const source = normalizeTeamVideoSource(input.source, mode);
    const originalPrompt = originalTeamGenerationPrompt(source, prompt);
    if (!originalPrompt.trim()) throw new Error("请输入生成内容");
    assertSupported(source, mode, originalPrompt, nodes, connections);
    const assetIds = referencedAssetIdsInPrompt(originalPrompt);
    const snapshots = input.assetSnapshots || [];
    if (JSON.stringify(assetIds) !== JSON.stringify(snapshots.map((item) => item.asset.id))) throw new Error("团队素材尚未核对，请重新选择引用");
    if (snapshots.some(({ asset }) => nodes.some((node) => node.id === asset.id))) throw new Error("素材与画布节点标识冲突，请重新选择引用");
    const catalog = teamCanvasCatalog(session);
    if (catalog.status !== "ready") throw new Error("团队模型目录尚未就绪，请稍后重试");
    const key = (source.type === mode || source.type === CanvasNodeType.Config ? source.metadata?.model : undefined) || (mode === "image" ? config.imageModel : mode === "video" ? config.videoModel : config.audioModel);
    const model = teamCanvasModel(session, key);
    if (!model || model.capability !== mode) throw new Error("当前团队模型不可用，请重新选择");
    if (mode === "image" && (model.capabilityConfig?.image?.fixedOutputs || 0) > 1) throw new Error("该模型的多产物生成暂不支持团队积分结算");
    const sourceMetadata = source.metadata as TeamPromptMetadata | undefined;
    const retryingSavedPrompt = sourceMetadata?.teamGenerationCompiledPrompt === prompt && sourceMetadata?.teamGenerationPromptInput === originalPrompt;
    const assetNodeIds = new Set(retryingSavedPrompt ? nodes.filter((node) => assetIds.includes((node.metadata as TeamPromptMetadata | undefined)?.teamGenerationAssetId || "") && !originalPrompt.includes(`@[node:${node.id}]`)).map((node) => node.id) : []);
    const contextConnections = connections.filter((edge) => edge.toNodeId !== source.id || !assetNodeIds.has(edge.fromNodeId));
    const mentionNodes = getMentionResourceNodes(source.id, nodes, contextConnections);
    const connectedRoles = mentionNodes.filter((node) => node.metadata?.workflowKind === "character");
    const audioCharacterNodeId = mode === "audio" ? connectedRoles[0]?.id : undefined;
    if (audioCharacterNodeId) {
        if (connectedRoles.length !== 1 || contextConnections.filter((edge) => edge.toNodeId === source.id).length !== 1) throw new Error("团队角色配音只接受一个已连接角色卡");
        if (!key.startsWith("beeftv::")) throw new Error("团队角色配音需要托管配音模型");
        if (assetIds.length || canvasGenerationMentionMatches(originalPrompt).length > 0) throw new Error("角色配音会朗读输入文字，请从文案中移除素材提及");
    }
    const contextPrompt = mentionNodes.some((node) => node.metadata?.workflowKind === "character")
        ? originalPrompt.replace(/@(图片|视频|音频|文本|角色|绘图)\s+(\d+)/gu, (match, kind: string, index: string, offset: number, text: string) => hasCanvasMentionBoundary(text, offset + match.length) ? `@${kind}${index}` : match)
        : originalPrompt;
    let context = buildNodeGenerationContext(source.id, nodes, contextConnections, contextPrompt, snapshots.map((item) => item.asset), mode === "video", { preserveMediaBindings: mode === "video" && snapshots.length > 0 });
    const hasCharacters = context.characterReferences.length > 0;
    if (hasCharacters && (snapshots.length > 0 || (source.type !== mode && source.type !== CanvasNodeType.Config) || source.metadata?.imageMaskNodeId || source.metadata?.emotionEdit || source.metadata?.promptTemplateOperation || mentionNodes.some((node) => node.metadata?.workflowKind !== "character" && ([CanvasNodeType.Text, CanvasNodeType.Markdown, CanvasNodeType.Html, CanvasNodeType.Svg, CanvasNodeType.Skill] as string[]).includes(node.type)))) throw new Error("角色媒体暂不支持与文字、素材、蒙版或提示词增强组合");
    if (audioCharacterNodeId && (context.characterReferences.length !== 1 || context.characterReferences[0].nodeId !== audioCharacterNodeId || context.referenceImages.length || context.referenceVideos.length || context.referenceAudios.length)) throw new Error("角色或配音引用的连接已变化，请重新选择");
    if (mode === "video" && snapshots.length) {
        const selectedConfig = { ...config, model: key };
        context = compileNodeGenerationReferences(context, selectedConfig, buildVideoGenerationMetadata(source, context, selectedConfig).videoEditOperation);
    }
    // The server resolves character slots against saved edge order. Keep the
    // authored tokens intact instead of renumbering them by mention order.
    const effectivePrompt = (hasCharacters ? originalPrompt : context.prompt).trim();
    if (!effectivePrompt) throw new Error("请输入生成内容");
    let preparedNodes = nodes;
    const assetNodes = new Map<string, CanvasNodeData>();
    for (const snapshot of snapshots) {
        const node = teamGenerationAssetNode(snapshot, source, preparedNodes);
        if (!preparedNodes.some((item) => item.id === node.id)) preparedNodes = [...preparedNodes, node];
        assetNodes.set(snapshot.asset.id, node);
    }
    const mapReferences = (kind: MediaMode, ids: string[]) => ids.map((id) => {
        const node = assetNodes.get(id) || nodes.find((item) => item.id === id);
        if (node?.type === CanvasNodeType.MediaConversion) {
            if (kind !== "image" || !isTeamConversionImage(node, nodes, connections)) throw new Error("转换结果尚未保存为可核对的团队图片，请重新转换");
            return node.id;
        }
        if (node?.type === CanvasNodeType.Drawing) {
            if (kind !== "image" || mode === "audio" || !isTeamDrawingImage(node)) throw new Error("绘图尚未确认保存，请先保存绘图");
            return node.id;
        }
        if (!node || node.type !== kind) throw new Error("当前参考素材暂不支持团队积分生成");
        return node.id;
    });
    const references: TeamReferenceIds = { image: mapReferences("image", context.referenceImages.map((item) => item.id)), video: mapReferences("video", context.referenceVideos.map((item) => item.id)), audio: mapReferences("audio", context.referenceAudios.map((item) => item.id)) };
    if (audioCharacterNodeId) {
        references.audioCharacterNodeId = audioCharacterNodeId;
    } else if (hasCharacters) {
        const images = new Set(references.image);
        const characters = new Set(context.characterReferences.map((item) => item.nodeId));
        const orderedImages = mentionNodes.filter((node) => images.has(node.id)).map((node) => node.id);
        const orderedCharacters = mentionNodes.filter((node) => characters.has(node.id)).map((node) => node.id);
        if (orderedImages.length !== images.size || orderedCharacters.length !== characters.size) throw new Error("角色或参考图片的连接已变化，请重新选择");
        references.image = [...orderedImages, ...orderedCharacters];
    }
    if ((["image", "video", "audio"] as const).some((kind) => new Set(references[kind]).size !== references[kind].length)) throw new Error("重复引用的素材无法确认顺序，请重新选择");
    const meta = source.metadata || {};
    const count = mode === "image" ? Number(meta.count ?? config.canvasImageCount ?? config.count ?? 1) : mode === "video" ? Number(meta.videoOutputCount ?? 1) : 1;
    if (!Number.isSafeInteger(count) || count < 1 || count > 24) throw new Error("生成数量超出团队支持范围");
    const imageRate = catalog.imageRates.find((rate) => rate.modelKey === key);
    const videoRate = catalog.videoRates.find((rate) => rate.modelKey === key);
    const audioRate = catalog.audioRates.find((rate) => rate.modelKey === key);
    if ((mode === "image" && !imageRate) || (mode === "video" && !videoRate) || (mode === "audio" && !audioRate)) throw new Error("当前模型尚未配置团队积分");
    const settings: TeamPromptMetadata = { model: key, prompt: effectivePrompt, composerContent: effectivePrompt, teamGenerationPromptInput: originalPrompt, teamGenerationCompiledPrompt: effectivePrompt, count: 1 };
    if (mode === "image") {
        if (meta.promptTemplateOperation) {
            settings.promptTemplateOperation = meta.promptTemplateOperation;
            settings.promptTemplateVariables = meta.promptTemplateVariables;
        }
        settings.size = meta.size || imageRate!.size;
        settings.quality = meta.quality || imageRate!.quality;
        settings.transparentBackground = parseVideoBoolean(meta.transparentBackground ?? config.transparentBackground) ? "true" : "false";
        settings.imageMaskNodeId = meta.imageMaskNodeId;
        if (meta.emotionEdit) {
            if (count !== 1 || references.image.length !== 2 || references.image[0] !== meta.emotionEdit.cropNodeId || references.image[1] !== meta.emotionEdit.characterNodeId || references.video.length || references.audio.length) throw new Error("表情参考素材已变化，请重新打开表情编辑");
            settings.emotionEdit = meta.emotionEdit;
        }
    } else if (mode === "video") {
        if (videoSelection) {
            Object.assign(settings, videoSelection, { videoReferenceOrder: remapTeamVideoReferenceOrder(videoSelection.videoReferenceOrder, references, preparedNodes) });
            if (!hasCharacters) {
                const compiled = remapTeamVideoPromptReferences(effectivePrompt, references, settings);
                settings.prompt = settings.composerContent = settings.teamGenerationCompiledPrompt = compiled;
            }
        }
        if (meta.promptTemplateOperation) {
            settings.promptTemplateOperation = meta.promptTemplateOperation;
            settings.promptTemplateVariables = meta.promptTemplateVariables;
        }
        const modelVideoRates = catalog.videoRates.filter((rate) => rate.modelKey === key);
        const videoProfile = model.capabilityConfig?.video || modelCapabilityConfigFor(config, key).video;
        const displayResolution = videoProfile ? resolveVideoResolutionValue(videoProfile, config.vquality) : (config.vquality || "");
        const matchedVideoRate = modelVideoRates.find((rate) => isVideoResolutionMatch(rate.resolution, displayResolution));
        settings.vquality = meta.vquality || matchedVideoRate?.resolution || videoRate!.resolution;
        const effectiveVideoRate = modelVideoRates.find((rate) => isVideoResolutionMatch(rate.resolution, settings.vquality || "")) || matchedVideoRate || videoRate;
        const displayRatio = videoProfile ? resolveVideoRatioValue(videoProfile, config.size) : (config.size || "");
        settings.size = meta.size || (displayRatio === "9:16" && effectiveVideoRate?.allowPortrait ? "9:16" : "16:9");
        settings.seconds = meta.seconds || config.videoSeconds || "6";
        if (parseVideoBoolean(meta.watermark ?? config.videoWatermark) || parseVideoBoolean(meta.draft ?? config.videoDraft) || parseVideoBoolean(meta.returnLastFrame ?? config.videoReturnLastFrame)) throw new Error("当前视频高级选项暂不支持团队积分生成");
        settings.generateAudio = String(teamFixedVideoAudio(model) ?? parseVideoBoolean(meta.generateAudio ?? config.videoGenerateAudio));
    } else {
        if ((meta.audioInstructions ?? config.audioInstructions)?.trim()) throw new Error("声音指令暂不支持团队积分生成");
        if (!audioCharacterNodeId) settings.audioVoice = meta.audioVoice || (key === config.audioModel ? config.audioVoice : "") || audioRate!.voice;
        settings.audioFormat = meta.audioFormat || (key === config.audioModel ? config.audioFormat : "") || audioRate!.format;
        settings.audioSpeed = meta.audioSpeed || config.audioSpeed || "1";
        settings.audioPitch = meta.audioPitch || config.audioPitch || "0";
        settings.audioVolume = meta.audioVolume || config.audioVolume || "1";
    }
    const usableInPlace = !hasCharacters && snapshots.length === 0 && source.type === mode && !meta.content && !meta.storageKey && (!meta.taskId || input.previousMayRetry) && count === 1 && (mode === "video" || effectivePrompt === originalPrompt);
    if (!meta.taskId && (meta.taskClientOperationId || meta.status === "loading" || meta.generationSubmissionState === "submitting" || meta.generationSubmissionState === "unknown")) throw new Error("原生成状态尚未确认，请先核对");
    if (usableInPlace) {
        const clean = { ...meta, ...settings };
        if (mode === "video" && !parseVideoBoolean(clean.watermark)) delete clean.watermark;
        if (mode === "image" && !parseVideoBoolean(clean.seedreamWatermark)) delete clean.seedreamWatermark;
        return { nodes: nodes.map((node) => node.id === source.id ? { ...node, metadata: clean } : node), connections, nodeId: source.id, count, modelKey: key, references };
    }
    const target = createCanvasNode(mode === "image" ? CanvasNodeType.Image : mode === "video" ? CanvasNodeType.Video : CanvasNodeType.Audio,
        { x: 0, y: 0 }, { ...settings, generatedFromNodeId: source.id });
    target.id = createClientId();
    target.position = findAvailableGenerationGroupPosition(preparedNodes, { x: source.position.x + source.width + 120, y: source.position.y }, { width: target.width + (count - 1) * 300, height: target.height });
    const textTypes: string[] = [CanvasNodeType.Text, CanvasNodeType.Markdown, CanvasNodeType.Html, CanvasNodeType.Svg];
    const incomingText = contextConnections.filter((edge) => {
        const node = nodes.find((item) => item.id === edge.fromNodeId);
        return edge.toNodeId === source.id && node?.metadata?.workflowKind !== "character" && textTypes.includes(node?.type || "");
    })
        .map((edge) => ({ ...edge, id: createClientId(), toNodeId: target.id }));
    const assetText = snapshots.filter((snapshot) => snapshot.asset.kind === "text").map((snapshot) => ({ id: createClientId(), fromNodeId: assetNodes.get(snapshot.asset.id)!.id, toNodeId: target.id }));
    const mediaIds = [...references.image, ...references.video, ...references.audio];
    const incomingMedia = (hasCharacters ? mentionNodes.map((node) => node.id) : mediaIds).map((id) => ({ id: createClientId(), fromNodeId: id, toNodeId: target.id }));
    const fromSource = textTypes.includes(source.type) ? [{ id: createClientId(), fromNodeId: source.id, toNodeId: target.id }] : [];
    const expectedEdges: CanvasConnection[] = [...incomingText, ...assetText, ...incomingMedia, ...fromSource];
    const edgeSignature = (edge: CanvasConnection) => [edge.fromNodeId, edge.fromHandleId, edge.toHandleId, edge.fromAnchorRatio, edge.toAnchorRatio, edge.relation, edge.storyboardRowId];
    const reusable = preparedNodes.find((node) => {
        const candidate = node.metadata;
        if (node.id === source.id || node.type !== target.type || candidate?.generatedFromNodeId !== source.id || candidate.taskId || candidate.taskClientOperationId || candidate.storageKey || candidate.content || candidate.status === "loading" || ["submitting", "unknown"].includes(candidate.generationSubmissionState || "")) return false;
        if (canonicalize(candidate) !== canonicalize(target.metadata)) return false;
        const incoming = connections.filter((edge) => edge.toNodeId === node.id);
        return canonicalize(incoming.map(edgeSignature)) === canonicalize(expectedEdges.map(edgeSignature));
    });
    if (reusable) return { nodes: preparedNodes, connections, nodeId: reusable.id, count, modelKey: key, references };
    return { nodes: [...preparedNodes, target], connections: [...connections, ...expectedEdges], nodeId: target.id, count, modelKey: key, references };
}

export function verifyTeamGenerationQuote(quote: TeamGenerationQuote, expected: TeamQuoteExpectation) {
    let expectedImageCount = expected.references.image.length;
    if (quote.pricing.modelKey !== expected.modelKey || quote.pricing.kind !== expected.mode) throw new Error("团队报价与所选模型不一致，请重新报价");
    const target = expected.nodes.find((node) => node.id === quote.nodeId);
    const authoredPrompt = target?.metadata?.composerContent || target?.metadata?.prompt || "";
    const expectedAudioCharacter = expected.references.audioCharacterNodeId;
    const hasCompiledPrompt = quote.promptFingerprint !== undefined || quote.effectivePrompt !== undefined;
    if ((hasCompiledPrompt && (!quote.promptFingerprint || !/^[a-f0-9]{64}$/u.test(quote.promptFingerprint) || !quote.effectivePrompt?.trim())) || (/@\[skill:/u.test(authoredPrompt) && !hasCompiledPrompt)) throw new Error("团队报价的提示词与画布输入不一致，请重新报价");
    const hasCharacters = expected.references.image.some((id) => expected.nodes.some((node) => node.id === id && node.metadata?.workflowKind === "character"));
    if (hasCharacters && (!hasCompiledPrompt || !Number.isSafeInteger(quote.pricing.referenceImages) || quote.pricing.referenceImages! < expectedImageCount)) throw new Error("团队角色报价的提示词或参考图片数量不一致，请重新报价");
    if (hasCharacters && expected.mode === "video" && ((quote.pricing.referenceVideos || 0) !== expected.references.video.length || (quote.pricing.referenceAudios || 0) < expected.references.audio.length)) throw new Error("团队角色报价的参考视频或声音数量不一致，请重新报价");
    if (expected.mode === "image") {
        const target = expected.nodes.find((node) => node.id === quote.nodeId);
        const maskId = target?.metadata?.imageMaskNodeId || "";
        if (!target || (quote.maskNodeId || "") !== maskId || Boolean(quote.pricing.hasMask) !== Boolean(maskId)) throw new Error("团队报价的蒙版与画布输入不一致，请重新报价");
        const template = target.metadata?.promptTemplateOperation === PromptTemplateOperation.StoryboardFirstFrame;
        if (template && !hasCompiledPrompt) throw new Error("团队报价的提示词与画布输入不一致，请重新报价");
        const emotionEdit = target.metadata?.emotionEdit;
        if (emotionEdit ? !quote.emotionSourceSha256 || !/^[a-f0-9]{64}$/u.test(quote.emotionSourceSha256) : quote.emotionSourceSha256 !== undefined) throw new Error("团队报价的表情原图与画布输入不一致，请重新报价");
        if (Boolean(quote.pricing.transparentBackground) !== (parseVideoBoolean(target.metadata?.transparentBackground) === true)) throw new Error("团队报价的透明背景设置与画布输入不一致，请重新报价");
    }
    if (expected.mode === "video") {
        const target = expected.nodes.find((node) => node.id === quote.nodeId);
        if (!target || typeof quote.pricing.generateAudio !== "boolean" || quote.pricing.generateAudio !== parseVideoBoolean(target.metadata?.generateAudio)) throw new Error("团队报价的声音设置与画布不一致，请重新报价");
        expectedImageCount = verifyTeamVideoFrameQuote(quote, target, expected.references, expected.nodes);
    }
    if (expected.mode === "audio") {
        const prompt = quote.effectivePrompt ?? authoredPrompt;
        if (!prompt || quote.pricing.textCharacters !== Array.from(prompt).length) throw new Error("团队报价的文字长度与画布内容不一致，请重新报价");
    }
    if (expectedAudioCharacter) {
        const role = quote.audioCharacter;
        const voice = quote.pricing.audioVoice;
        if (!role || role.nodeId !== expectedAudioCharacter || typeof role.usesSample !== "boolean"
            || quote.referenceNodeIds?.length !== 1 || quote.referenceNodeIds[0] !== expectedAudioCharacter
            || !hasCompiledPrompt || quote.effectivePrompt !== authoredPrompt.trim()
            || typeof voice !== "string" || !voice.trim() || voice.startsWith("sample:") || (role.usesSample && voice !== "auto")
            || quote.pricing.audioFormat !== "mp3" || (quote.pricing.referenceImages ?? 0) !== 0
            || (quote.pricing.referenceVideos ?? 0) !== 0 || (quote.pricing.referenceAudios ?? 0) !== Number(role.usesSample)) {
            throw new Error("团队角色配音的文案、音色或样本报价与画布不一致，请重新报价");
        }
    } else if (quote.audioCharacter !== undefined) {
        throw new Error("团队报价包含无法确认的配音角色，请重新报价");
    }
    const actual: TeamReferenceIds = { image: [], video: [], audio: [] };
    for (const id of quote.referenceNodeIds || []) {
        if (id === expectedAudioCharacter) continue;
        const node = expected.nodes.find((item) => item.id === id);
        const kind = node && (node.metadata?.workflowKind === "character" || (node.type === CanvasNodeType.MediaConversion && expected.connections && isTeamConversionImage(node, expected.nodes, expected.connections)) || isTeamDrawingImage(node)) ? "image" : node?.type;
        if (kind !== "image" && kind !== "video" && kind !== "audio") throw new Error("团队报价包含无法确认的参考素材");
        actual[kind as MediaMode].push(id);
    }
    const verifiedCharacterOrder = hasCharacters && expected.mode === "video" && quote.videoFramePlan;
    if (!verifiedCharacterOrder && (["image", "video", "audio"] as const).some((kind) => JSON.stringify(actual[kind]) !== JSON.stringify(expected.references[kind]))) {
        if (hasConversionReference(expected)) throw new TeamConversionQuoteMismatchError(undefined, "团队转换图片报价的参考素材与画布输入不一致，本次尚未提交生成。");
        throw new Error("团队报价的参考素材与画布输入不一致，请重新选择引用");
    }
    if (hasConversionReference(expected) && ((expected.mode !== "image" && expected.mode !== "video") || quote.pricing.referenceImages !== expectedImageCount)) {
        throw new TeamConversionQuoteMismatchError(undefined, "团队转换图片报价的参考数量与画布输入不一致，本次尚未提交生成。");
    }
    if (expected.references.image.some((id) => expected.nodes.some((node) => node.id === id && node.type === CanvasNodeType.Drawing)) && quote.pricing.referenceImages !== expectedImageCount) throw new Error("团队绘图报价的参考数量与画布输入不一致，请重新报价");
}

export function prepareTeamTextGenerationNode(input: { session: TeamCanvasSession; source: CanvasNodeData; prompt: string; config: AiConfig; nodes: CanvasNodeData[]; connections: CanvasConnection[]; previousState?: "ready" | "refunded" }) {
    const { session, source, prompt, config, nodes, connections, previousState } = input;
    const meta = source.metadata || {};
    const fields = meta as Record<string, unknown>;
    if (source.type !== CanvasNodeType.Text || meta.workflowKind === "character" || nodes.filter((node) => node.id === source.id).length !== 1) throw new Error("团队文本生成仅支持单个文本节点");
    if (!prompt.trim()) throw new Error("请输入生成内容");
    if (meta.storageKey || (meta.taskId && !previousState) || (!meta.taskId && (meta.taskClientOperationId || meta.taskStatus || meta.generationSubmissionState || meta.status === "loading"))) throw new Error("原文本任务状态尚未确认，请勿重新生成");
    const content = meta.content?.trim() || "";
    if ((previousState === "ready" && !content) || (previousState === "refunded" && content)) throw new Error("原文本结果与任务状态不一致，请先核对");
    const incoming = connections.filter((edge) => edge.toNodeId === source.id);
    const hasReference = (value: string) => canvasGenerationMentionMatches(value).length > 0 || /@\[(?:node|asset|skill):|@(图片|视频|音频|文本|角色|绘图|技能)\s*\d+/u.test(value);
    if (meta.textCount !== undefined && meta.textCount !== 1) throw new Error("团队文本生成一次只支持一份");
    const unsupportedSource = incoming.some((edge) => {
        const node = nodes.find((candidate) => candidate.id === edge.fromNodeId);
        return edge.fromNodeId === source.id || (node?.type !== CanvasNodeType.Text && node?.metadata?.workflowKind !== "character");
    });
    if (hasReference(content) || /@\[skill:|@(图片|视频|音频|绘图|技能)\s*\d+/u.test(prompt) || unsupportedSource) throw new Error("团队文本生成的引用无法确认");
    if (meta.promptTemplateOperation || meta.promptTemplateVariables || meta.stylePresetId || meta.styleProfileJson || meta.styleExecutionPlan || meta.skillIds?.length || meta.skillVersions?.length || meta.skillFiles?.length || meta.references?.length || ["providerOptions", "textOptions", "systemPrompt", "skillSnapshot", "agentRequests", "referenceImages", "referenceVideos", "referenceAudios"].some((key) => fields[key] != null)) throw new Error("提示词增强和高级参数暂不支持团队文本生成");
    const catalog = teamCanvasCatalog(session);
    if (catalog.textStatus !== "ready") throw new Error("团队文本模型目录尚未就绪，请稍后重试");
    const key = meta.model || config.textModel;
    const model = teamCanvasModel(session, key);
    if (!model || model.capability !== "text" || model.protocol !== "chat-completion" || !Number.isSafeInteger(model.maxOutputTokens) || !model.maxOutputTokens || model.maxOutputTokens > 1000000) throw new Error("当前团队文本模型不可用，请重新选择");
    const effectivePrompt = content ? buildTextRewritePrompt(content, prompt.trim()) : prompt.trim();
    if (new TextEncoder().encode(effectivePrompt).length > 1 << 20) throw new Error("文本生成内容过长，请缩短后重试");
    if (content || meta.taskId) {
        const target = createCanvasNode(CanvasNodeType.Text, { x: 0, y: 0 }, { model: key, prompt: effectivePrompt, composerContent: effectivePrompt, teamGenerationPromptInput: prompt.trim(), teamGenerationCompiledPrompt: effectivePrompt, generatedFromNodeId: source.id, textCount: 1, status: "idle", fontSize: 14 } as TeamPromptMetadata);
        const edgeSignature = (edge: CanvasConnection) => [edge.fromNodeId, edge.pathD, edge.fromHandleId, edge.toHandleId, edge.fromAnchorRatio, edge.toAnchorRatio, edge.relation, edge.storyboardRowId];
        const reusable = nodes.find((node) => node.id !== source.id && node.type === CanvasNodeType.Text && !connections.some((edge) => edge.fromNodeId === node.id) && canonicalize(node.metadata) === canonicalize(target.metadata) && canonicalize(connections.filter((edge) => edge.toNodeId === node.id).map(edgeSignature)) === canonicalize(incoming.map(edgeSignature)));
        if (reusable) return { nodes, connections, nodeId: reusable.id, modelKey: key, maxOutputTokens: model.maxOutputTokens, hasReferences: incoming.length > 0 || canvasGenerationMentionMatches(effectivePrompt).length > 0 };
        target.id = createClientId();
        target.title = prompt.trim().slice(0, 32) || "生成文本";
        target.position = findAvailableGenerationGroupPosition(nodes, { x: source.position.x + source.width + 120, y: source.position.y }, target);
        const targetConnections = incoming.map((edge) => ({ ...edge, id: createClientId(), toNodeId: target.id }));
        return { nodes: [...nodes, target], connections: [...connections, ...targetConnections], nodeId: target.id, modelKey: key, maxOutputTokens: model.maxOutputTokens, hasReferences: incoming.length > 0 || canvasGenerationMentionMatches(effectivePrompt).length > 0 };
    }
    const metadata = { ...meta, model: key, prompt: effectivePrompt, composerContent: effectivePrompt, textCount: 1 };
    return { nodes: nodes.map((node) => node.id === source.id ? { ...node, metadata } : node), connections, nodeId: source.id, modelKey: key, maxOutputTokens: model.maxOutputTokens, hasReferences: incoming.length > 0 || canvasGenerationMentionMatches(effectivePrompt).length > 0 };
}

type TeamGenerationExecutionPorts = {
    generate: typeof teamCanvasGeneration.generate;
    generateText?: typeof teamCanvasGeneration.generateText;
    queryTextTask?: (id: string, options: { signal: AbortSignal }) => Promise<GenerationTask>;
    persist: typeof persistCanvasDocument;
    project(id: string): { revision?: number } | null | undefined;
    sync: typeof syncTeamGenerationCanvas;
    readCanvas?: typeof teamCanvas;
};

const generationExecutionPorts: TeamGenerationExecutionPorts = {
    generate: teamCanvasGeneration.generate,
    generateText: teamCanvasGeneration.generateText,
    persist: persistCanvasDocument,
    project: (id) => useCanvasStore.getState().openProject(id),
    sync: syncTeamGenerationCanvas,
};

export async function executeTeamCanvasGeneration(input: TeamGenerationInput, ports: TeamGenerationExecutionPorts = generationExecutionPorts) {
    const { session } = input;
    if (input.mode === "text") {
        if (!ports.generateText) throw new Error("团队文本生成暂不可用");
        let snapshot = "";
        let actualPrompt = "";
        return ports.generateText(session, {
            prepare: async () => {
                requireCurrentTeamCanvasSession(session);
                input.signal.throwIfAborted();
                const before = JSON.stringify([input.nodesRef.current, input.connectionsRef.current]);
                const source = input.nodesRef.current.find((node) => node.id === input.nodeId);
                if (!source) throw new Error("生成节点不存在");
                let previousState: "ready" | "refunded" | undefined;
                if (source.metadata?.taskId) {
                    const task = await (ports.queryTextTask || queryGenerationTask)(source.metadata.taskId, { signal: input.signal });
                    input.signal.throwIfAborted();
                    requireCurrentTeamCanvasSession(session);
                    if (task.id !== source.metadata.taskId || task.type !== "canvas_team_text" || task.projectId !== session.canvasId || task.clientContext?.nodeId !== source.id || !["allowed", "confirm"].includes(task.outcome?.regenerate || "")) throw new Error("原文本任务或积分仍在核对，请勿重新生成");
                    if (task.status === "succeeded" && task.teamChargeStatus === "settled" && task.outcome?.phase === "ready") previousState = "ready";
                    else if (["failed", "cancelled"].includes(task.status) && task.teamChargeStatus === "refunded" && task.outcome?.phase === "failed") previousState = "refunded";
                    else throw new Error("原文本任务或积分仍在核对，请勿重新生成");
                }
                if (before !== JSON.stringify([input.nodesRef.current, input.connectionsRef.current])) throw new Error("画布已变化，请重新报价");
                const prepared = prepareTeamTextGenerationNode({ session, source, prompt: input.prompt, config: input.config, nodes: input.nodesRef.current, connections: input.connectionsRef.current, previousState });
                actualPrompt = prepared.nodes.find((node) => node.id === prepared.nodeId)?.metadata?.composerContent || "";
                if (!actualPrompt) throw new Error("文本生成内容尚未确认");
                input.signal.throwIfAborted();
                input.nodesRef.current = prepared.nodes;
                input.connectionsRef.current = prepared.connections;
                input.setNodes(prepared.nodes);
                input.setConnections(prepared.connections);
                snapshot = JSON.stringify([input.nodesRef.current, input.connectionsRef.current]);
                await ports.persist(session.canvasId, { nodes: prepared.nodes, connections: prepared.connections });
                input.signal.throwIfAborted();
                requireCurrentTeamCanvasSession(session);
                if (snapshot !== JSON.stringify([input.nodesRef.current, input.connectionsRef.current])) throw new Error("画布已变化，请重新报价");
                const project = ports.project(session.canvasId);
                if (!project || !Number.isSafeInteger(project.revision) || (project.revision || 0) < 1) throw new Error("画布保存结果未确认，未提交生成");
                return { nodeId: prepared.nodeId, revision: project.revision!, modelKey: prepared.modelKey, maxOutputTokens: prepared.maxOutputTokens, hasReferences: prepared.hasReferences };
            },
            confirm: (quote, count, points) => input.confirm(quote, count, points, quote.effectivePrompt ?? actualPrompt),
            unchanged: () => !input.signal.aborted && snapshot === JSON.stringify([input.nodesRef.current, input.connectionsRef.current]),
            sync: async (_document, charges) => ports.sync(session, charges),
        });
    }
    let snapshot = "";
    let assetPrompt = "";
    let assetSnapshots: TeamGenerationAssetSnapshot[] = [];
    let expectedQuote: TeamQuoteExpectation | undefined;
    let drawingGuard: TeamDrawingExportGuard | undefined;
    const result = await ports.generate(session, {
        prepare: async () => {
            requireCurrentTeamCanvasSession(session);
            const before = JSON.stringify([input.nodesRef.current, input.connectionsRef.current]);
            const source = input.nodesRef.current.find((node) => node.id === input.nodeId);
            if (!source) throw new Error("生成节点不存在");
            let previousMayRetry = false;
            if (source.metadata?.taskId) {
                if (source.type === CanvasNodeType.Text) throw new Error("文本任务状态尚未接入，请先核对原任务");
                const status = await teamGenerationStatusByTask(session.auth.session, source.metadata.taskId, input.signal);
                requireCurrentTeamCanvasSession(session);
                if (status.charge.taskId !== source.metadata.taskId || status.charge.canvasId !== session.canvasId || status.charge.nodeId !== source.id || (status.charge.teamId && status.charge.teamId !== session.auth.member.teamId)) throw new Error("原任务不属于当前画布节点");
                if (!["settled", "refunded"].includes(status.charge.status) || !status.outcome || ["running", "fetching", "retrievable"].includes(status.outcome.phase) || status.outcome.regenerate === "blocked") throw new Error("原任务或积分仍在核对，请稍后再试");
                previousMayRetry = ["failed", "cancelled"].includes(status.taskStatus) && status.outcome.phase === "failed" && ["allowed", "confirm"].includes(status.outcome.regenerate);
            }
            assetPrompt = originalTeamGenerationPrompt(source, input.prompt);
            assetSnapshots = await loadTeamGenerationAssets(session, assetPrompt, input.signal);
            input.signal.throwIfAborted();
            requireCurrentTeamCanvasSession(session);
            if (before !== JSON.stringify([input.nodesRef.current, input.connectionsRef.current])) throw new Error("画布已变化，请重新报价");
            const normalizedNodes = normalizeTeamConversionSources(input.nodesRef.current, input.connectionsRef.current, [source.id]);
            const normalizedSource = normalizedNodes.find((node) => node.id === source.id)!;
            const prepared = prepareTeamGenerationNode({ session, source: normalizedSource, mode: input.mode as MediaMode, prompt: input.prompt, config: input.config, nodes: normalizedNodes, connections: input.connectionsRef.current, previousMayRetry, assetSnapshots });
            expectedQuote = { mode: input.mode as MediaMode, modelKey: prepared.modelKey, references: prepared.references, nodes: prepared.nodes, connections: prepared.connections };
            const drawingIds = drawingReferenceIds(expectedQuote);
            if (drawingIds.length) {
                drawingGuard = await acquireTeamDrawingExportGuard(session.canvasId);
                await verifyTeamDrawingReferences(session, prepared.nodes, drawingIds, drawingGuard, input.signal);
                if (before !== JSON.stringify([input.nodesRef.current, input.connectionsRef.current])) throw new Error("画布已变化，请重新报价");
            }
            input.signal.throwIfAborted();
            input.nodesRef.current = prepared.nodes;
            input.connectionsRef.current = prepared.connections;
            input.setNodes(prepared.nodes);
            input.setConnections(prepared.connections);
            snapshot = JSON.stringify([input.nodesRef.current, input.connectionsRef.current]);
            await ports.persist(session.canvasId, { nodes: prepared.nodes, connections: prepared.connections });
            input.signal.throwIfAborted();
            requireCurrentTeamCanvasSession(session);
            if (snapshot !== JSON.stringify([input.nodesRef.current, input.connectionsRef.current])) throw new Error("画布已变化，请重新报价");
            const project = ports.project(session.canvasId);
            if (!project || !Number.isSafeInteger(project.revision) || (project.revision || 0) < 1) throw new Error("画布保存结果未确认，未提交生成");
            await verifySavedSpecialReferences(session, [expectedQuote], project.revision!, input.signal, ports.readCanvas || teamCanvas);
            drawingGuard?.assertHeld();
            if (snapshot !== JSON.stringify([input.nodesRef.current, input.connectionsRef.current])) throw new Error("画布已变化，请重新报价");
            return { nodeId: prepared.nodeId, count: prepared.count, revision: project.revision! };
        },
        confirm: async (quote, count, points) => {
            if (!expectedQuote) throw new Error("团队生成目标尚未准备");
            verifyTeamGenerationQuote(quote, expectedQuote);
            const target = expectedQuote.nodes.find((node) => node.id === quote.nodeId);
            const metadata = target?.metadata as TeamPromptMetadata | undefined;
            const actualPrompt = quote.effectivePrompt || (metadata?.teamGenerationPromptInput !== metadata?.teamGenerationCompiledPrompt ? metadata?.teamGenerationCompiledPrompt : undefined);
            if (!(await input.confirm(quote, count, points, actualPrompt))) return false;
            await verifyTeamGenerationAssetsUnchanged(session, assetPrompt, assetSnapshots, input.signal);
            if (drawingGuard) await verifyTeamDrawingReferences(session, expectedQuote.nodes, drawingReferenceIds(expectedQuote), drawingGuard, input.signal);
            return true;
        },
        unchanged: () => {
            try { drawingGuard?.assertHeld(); } catch { return false; }
            return !input.signal.aborted && snapshot === JSON.stringify([input.nodesRef.current, input.connectionsRef.current]);
        },
        sync: async (_document, charges) => ports.sync(session, charges),
    }).catch((error: unknown) => { throw conversionQuoteError(error, expectedQuote); }).finally(() => drawingGuard?.release());
    return result;
}

export async function executeTeamStoryboardBatch(input: {
    session: TeamCanvasSession;
    mode: "image" | "video";
    config: AiConfig;
    nodesRef: { current: CanvasNodeData[] };
    connectionsRef: { current: CanvasConnection[] };
    setNodes: Dispatch<SetStateAction<CanvasNodeData[]>>;
    setConnections: Dispatch<SetStateAction<CanvasConnection[]>>;
    prepareTargets(): string[] | Promise<string[]>;
    signal: AbortSignal;
    confirm(quote: TeamGenerationBatchQuote): Promise<boolean>;
}, ports: {
    generate: typeof teamCanvasGeneration.generateBatch;
    capabilities: typeof teamGenerationCapabilities;
    persist: typeof persistCanvasDocument;
    project(id: string): { revision?: number } | null | undefined;
    sync: typeof syncTeamGenerationCanvas;
    readCanvas?: typeof teamCanvas;
} = { generate: teamCanvasGeneration.generateBatch, capabilities: teamGenerationCapabilities, persist: persistCanvasDocument, project: (id) => useCanvasStore.getState().openProject(id), sync: syncTeamGenerationCanvas }) {
    const { session } = input;
    let snapshot = "";
    const assetsToVerify: Array<{ prompt: string; snapshots: TeamGenerationAssetSnapshot[] }> = [];
    const expected = new Map<string, TeamQuoteExpectation>();
    let drawingGuard: TeamDrawingExportGuard | undefined;
    return ports.generate(session, {
        prepare: async () => {
            requireCurrentTeamCanvasSession(session);
            input.signal.throwIfAborted();
            const capabilities = await ports.capabilities(session.auth.session, input.signal);
            requireCurrentTeamCanvasSession(session);
            if (!capabilities?.batch) throw new Error("团队批量生成暂不可用，请逐个生成");
            const ids = await input.prepareTargets();
            input.signal.throwIfAborted();
            requireCurrentTeamCanvasSession(session);
            if (!ids.length || ids.length > 24 || new Set(ids).size !== ids.length) throw new Error("团队批量一次支持 1 至 24 个独立目标");
            const selected = new Set(ids);
            if (input.connectionsRef.current.some((edge) => selected.has(edge.fromNodeId) && selected.has(edge.toNodeId))) throw new Error("批量镜头之间存在依赖，请分开生成");
            const before = JSON.stringify([input.nodesRef.current, input.connectionsRef.current]);
            let nodes = normalizeTeamConversionSources(input.nodesRef.current, input.connectionsRef.current, ids);
            let connections = input.connectionsRef.current;
            for (const id of ids) {
                const source = nodes.find((node) => node.id === id);
                if (!source || source.type !== input.mode || source.metadata?.content || source.metadata?.storageKey || source.metadata?.taskId || source.metadata?.taskClientOperationId || source.metadata?.status === "loading" || source.metadata?.generationSubmissionState) throw new Error("批量目标已有结果或未决任务，请先核对");
                if (input.mode === "video" && (source.metadata?.videoStartFrameNodeId || source.metadata?.videoEndFrameNodeId || source.metadata?.videoMiddleFrameNodeId || (source.metadata?.videoEditOperation && source.metadata.videoEditOperation !== "text_to_video"))) throw new Error("指定首帧及视频高级模式暂不支持团队分镜批量生成");
                const cleanSource = normalizeTeamVideoSource(source, input.mode);
                nodes = nodes.map((node) => node.id === id ? cleanSource : node);
                const prompt = originalTeamGenerationPrompt(cleanSource, cleanSource.metadata?.composerContent || cleanSource.metadata?.prompt || "");
                const snapshots = await loadTeamGenerationAssets(session, prompt, input.signal);
                input.signal.throwIfAborted();
                requireCurrentTeamCanvasSession(session);
                if (before !== JSON.stringify([input.nodesRef.current, input.connectionsRef.current])) throw new Error("画布已变化，请重新报价");
                const assetIds = new Set(snapshots.map((item) => item.asset.id));
                const autoAssetNodes = new Set(nodes.filter((node) => assetIds.has((node.metadata as TeamPromptMetadata | undefined)?.teamGenerationAssetId || "") && !prompt.includes(`@[node:${node.id}]`)).map((node) => node.id));
                connections = connections.filter((edge) => edge.toNodeId !== id || !autoAssetNodes.has(edge.fromNodeId));
                const prepared = prepareTeamGenerationNode({ session, source: cleanSource, mode: input.mode, prompt, config: input.config, nodes, connections, previousMayRetry: false, assetSnapshots: snapshots });
                const rowInputs = cleanSource.metadata?.batchInputNodeIds?.filter(Boolean);
                if (rowInputs?.length && JSON.stringify(prepared.references.image.slice(0, rowInputs.length)) !== JSON.stringify(rowInputs)) throw new Error("批量创作表的参考图顺序无法确认，请检查引用");
                if (prepared.count !== 1) throw new Error("每个批量目标只能生成一个结果");
                nodes = prepared.nodes;
                connections = prepared.connections;
                if (prepared.nodeId !== id) {
                    const generated = nodes.find((node) => node.id === prepared.nodeId);
                    if (!generated) throw new Error("批量生成目标无法核对");
                    const incoming = connections.filter((edge) => edge.toNodeId === prepared.nodeId);
                    const sourceEdges = connections.filter((edge) => edge.toNodeId === id);
                    if (sourceEdges.some((edge) => ![CanvasNodeType.Text, CanvasNodeType.Markdown, CanvasNodeType.Html, CanvasNodeType.Svg, CanvasNodeType.Image, CanvasNodeType.Video, CanvasNodeType.Audio, CanvasNodeType.MediaConversion, CanvasNodeType.Drawing, CanvasNodeType.Script, CanvasNodeType.BatchTable].includes(nodes.find((node) => node.id === edge.fromNodeId)?.type as CanvasNodeType))) throw new Error("当前连接暂不支持团队批量生成");
                    connections = connections.filter((edge) => edge.toNodeId !== prepared.nodeId && (edge.toNodeId !== id || [CanvasNodeType.Script, CanvasNodeType.BatchTable].includes(nodes.find((node) => node.id === edge.fromNodeId)?.type as CanvasNodeType)));
                    const storyboardRowId = sourceEdges.find((edge) => edge.relation === "storyboard-output")?.storyboardRowId;
                    connections = [...connections, ...incoming.map((edge) => {
                        const sourceAssetId = (nodes.find((node) => node.id === edge.fromNodeId)?.metadata as TeamPromptMetadata | undefined)?.teamGenerationAssetId;
                        const automatic = storyboardRowId && sourceAssetId && assetIds.has(sourceAssetId) && !prompt.includes(`@[node:${edge.fromNodeId}]`);
                        return { ...edge, toNodeId: id, ...(automatic ? { relation: "storyboard-asset-reference" as const, storyboardRowId } : {}) };
                    })];
                    const { generatedFromNodeId: _generatedFromNodeId, ...generatedMetadata } = generated.metadata || {};
                    nodes = nodes.filter((node) => node.id !== prepared.nodeId).map((node) => node.id === id ? { ...node, metadata: { ...cleanSource.metadata, ...generatedMetadata } } : node);
                }
                assetsToVerify.push({ prompt, snapshots });
                expected.set(id, { mode: input.mode, modelKey: prepared.modelKey, references: prepared.references, nodes, connections });
            }
            if (connections.some((edge) => selected.has(edge.fromNodeId) && selected.has(edge.toNodeId))) throw new Error("批量镜头之间存在依赖，请分开生成");
            const drawingIds = [...new Set([...expected.values()].flatMap(drawingReferenceIds))];
            if (drawingIds.length) {
                drawingGuard = await acquireTeamDrawingExportGuard(session.canvasId);
                await verifyTeamDrawingReferences(session, nodes, drawingIds, drawingGuard, input.signal);
                if (before !== JSON.stringify([input.nodesRef.current, input.connectionsRef.current])) throw new Error("画布已变化，请重新报价");
            }
            input.nodesRef.current = nodes;
            input.connectionsRef.current = connections;
            input.setNodes(nodes);
            input.setConnections(connections);
            snapshot = JSON.stringify([nodes, connections]);
            await ports.persist(session.canvasId, { nodes, connections });
            input.signal.throwIfAborted();
            requireCurrentTeamCanvasSession(session);
            if (snapshot !== JSON.stringify([input.nodesRef.current, input.connectionsRef.current])) throw new Error("画布已变化，请重新报价");
            const project = ports.project(session.canvasId);
            if (!project || !Number.isSafeInteger(project.revision) || (project.revision || 0) < 1) throw new Error("画布保存结果未确认，未提交生成");
            await verifySavedSpecialReferences(session, [...expected.values()], project.revision!, input.signal, ports.readCanvas || teamCanvas);
            drawingGuard?.assertHeld();
            if (snapshot !== JSON.stringify([input.nodesRef.current, input.connectionsRef.current])) throw new Error("画布已变化，请重新报价");
            return { revision: project.revision!, items: ids.map((id) => ({ nodeId: id, modelKey: expected.get(id)!.modelKey, kind: input.mode })) };
        },
        confirm: async (quote) => {
            for (const item of quote.items) {
                const itemQuote = item.quote as TeamGenerationQuote;
                const target = expected.get(itemQuote.nodeId);
                if (!target) throw new Error("批量报价包含无法确认的目标");
                verifyTeamGenerationQuote(itemQuote, { ...target, nodes: input.nodesRef.current, connections: input.connectionsRef.current });
            }
            if (!(await input.confirm(quote))) return false;
            for (const entry of assetsToVerify) await verifyTeamGenerationAssetsUnchanged(session, entry.prompt, entry.snapshots, input.signal);
            if (drawingGuard) await verifyTeamDrawingReferences(session, input.nodesRef.current, [...new Set([...expected.values()].flatMap(drawingReferenceIds))], drawingGuard, input.signal);
            return true;
        },
        unchanged: () => {
            try { drawingGuard?.assertHeld(); } catch { return false; }
            return !input.signal.aborted && snapshot === JSON.stringify([input.nodesRef.current, input.connectionsRef.current]);
        },
        sync: async (_document, charges) => ports.sync(session, charges),
    }).catch((error: unknown) => { throw conversionQuoteError(error, [...expected.values()].find(hasConversionReference)); }).finally(() => drawingGuard?.release());
}
