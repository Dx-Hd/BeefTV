import type { Dispatch, SetStateAction } from "react";
import { canonicalize } from "json-canonicalize";

import { NODE_DEFAULT_SIZE } from "@/constant/canvas";
import { findAvailableGenerationGroupPosition } from "@/lib/canvas/canvas-generation-layout";
import { createCanvasNode, storyboardPromptTemplateMetadata } from "@/lib/canvas/canvas-project-domain";
import { buildGenerationConfig } from "@/lib/canvas/canvas-project-generation";
import { reconcileStoryboardTargetConnections, storyboardComposerContent, storyboardRowReferenceNodeIds } from "@/lib/canvas/canvas-storyboard-materializer";
import { createClientId } from "@/lib/client-id";
import { onStorageNamespaceChange } from "@/lib/user-scope";
import { teamGenerationCapabilities, type TeamGenerationBatchQuote, type TeamGenerationCharge, type TeamGenerationQuote } from "@/services/api/team-member";
import { assertCanvasSaveOwner, captureCanvasSaveOwner } from "@/services/canvas-backend-save-owner";
import { persistCanvasDocument } from "@/services/local-workspace-repository";
import { teamCanvasGeneration } from "@/services/team-canvas-generation";
import { teamCanvasCatalog, teamCanvasModel } from "@/services/team-canvas-models";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import { flushCanvasStorePersistence, useCanvasStore, type CanvasProject } from "@/stores/canvas/use-canvas-store";
import type { AiConfig } from "@/stores/use-config-store";
import { CanvasNodeType, type CanvasConnection, type CanvasNodeData, type CanvasNodeMetadata } from "@/types/canvas";
import { loadTeamGenerationAssets, verifyTeamGenerationAssetsUnchanged, type TeamGenerationAssetSnapshot } from "./team-canvas-generation-assets";
import { applyPreparedTeamFirstFrame } from "./team-canvas-first-frame-nodes";
import { prepareTeamGenerationNode, syncTeamGenerationCanvas, verifyTeamGenerationQuote } from "./team-canvas-generation-executor";
import { remapTeamVideoPromptReferences, remapTeamVideoReferenceOrder } from "./team-canvas-video-frames";

type FirstFrameInput = {
    session: TeamCanvasSession;
    scriptNodeId: string;
    rowIds: string[];
    config: AiConfig;
    nodesRef: { current: CanvasNodeData[] };
    connectionsRef: { current: CanvasConnection[] };
    readLiveCanvasContent(): Pick<CanvasProject, "nodes" | "connections" | "chatSessions" | "activeChatId">;
    setNodes: Dispatch<SetStateAction<CanvasNodeData[]>>;
    setConnections: Dispatch<SetStateAction<CanvasConnection[]>>;
    signal: AbortSignal;
    confirm(quote: TeamGenerationBatchQuote): Promise<boolean>;
};

type FirstFramePorts = {
    generate: typeof teamCanvasGeneration.generateBatch;
    capabilities: typeof teamGenerationCapabilities;
    persist: typeof persistCanvasDocument;
    project(id: string): ({ revision?: number } & Partial<Pick<CanvasProject, "nodes" | "connections">>) | null | undefined;
    sync: typeof syncTeamGenerationCanvas;
    preserveLive(id: string, content: ReturnType<FirstFrameInput["readLiveCanvasContent"]>): Promise<void>;
    loadAssets: typeof loadTeamGenerationAssets;
    verifyAssets: typeof verifyTeamGenerationAssetsUnchanged;
};

type ExpectedVideo = {
    frameId: string;
    modelKey: string;
    references: { image: string[]; video: string[]; audio: string[] };
    nodes: CanvasNodeData[];
    connections: CanvasConnection[];
};

function hasUnsettledVideo(meta: CanvasNodeMetadata | undefined) {
    return Boolean(meta?.taskId || meta?.taskClientOperationId || meta?.taskClientOperationInput || meta?.taskClientOperationTerminal || meta?.taskReceiptRecorded || meta?.taskOutcome || meta?.taskStatus || meta?.generationSubmissionState || meta?.retryOf || meta?.attemptGroupId || meta?.status === "loading" || meta?.status === "error");
}

const recoveryPorts = {
    project: (id: string) => useCanvasStore.getState().openProject(id),
    sync: syncTeamGenerationCanvas,
    preserveLive: async (id: string, content: ReturnType<FirstFrameInput["readLiveCanvasContent"]>) => {
        useCanvasStore.getState().updateProject(id, content);
        await flushCanvasStorePersistence();
    },
};

async function syncFirstFrameRecovery(session: TeamCanvasSession, charges: TeamGenerationCharge[], readLive: FirstFrameInput["readLiveCanvasContent"], assertCurrent: () => void, ports: Pick<FirstFramePorts, "project" | "sync" | "preserveLive">) {
    assertCurrent();
    const { nodes, connections, chatSessions, activeChatId } = readLive();
    const live = { nodes, connections, chatSessions, activeChatId };
    const chatSnapshot = canonicalize([chatSessions, activeChatId]);
    const graphSnapshot = canonicalize([nodes, connections]);
    const assertDraft = () => {
        assertCurrent();
        const current = readLive();
        if (chatSnapshot !== canonicalize([current.chatSessions, current.activeChatId])) throw new Error("聊天草稿已变化，请重新核对原操作");
        const currentGraph = canonicalize([current.nodes, current.connections]);
        if (graphSnapshot !== currentGraph) {
            const project = ports.project(session.canvasId);
            if (!project?.nodes || !project.connections || currentGraph !== canonicalize([project.nodes, project.connections])) throw new Error("画布草稿已变化，请重新核对原操作");
        }
    };
    await ports.preserveLive(session.canvasId, live);
    assertDraft();
    await ports.sync(session, charges, assertDraft);
    assertDraft();
}

export async function syncTeamStoryboardFirstFrameRecovery(session: TeamCanvasSession, charges: TeamGenerationCharge[], readLiveCanvasContent: FirstFrameInput["readLiveCanvasContent"], assertCurrent: () => void, ports: Pick<FirstFramePorts, "project" | "sync" | "preserveLive"> = recoveryPorts) {
    const owner = captureCanvasSaveOwner();
    const assertOwner = () => {
        assertCurrent();
        requireCurrentTeamCanvasSession(session);
        if (owner.team !== session) throw new DOMException("Aborted", "AbortError");
        assertCanvasSaveOwner(owner, session.canvasId);
    };
    await syncFirstFrameRecovery(session, charges, readLiveCanvasContent, assertOwner, ports);
}

export async function executeTeamStoryboardFirstFrameVideos(input: FirstFrameInput, ports?: FirstFramePorts) {
    const { session } = input;
    if (!session.auth.member.active || session.auth.member.role === "viewer") throw new Error("当前成员没有生成权限");
    const owner = captureCanvasSaveOwner();
    const assertOwner = () => {
        input.signal.throwIfAborted();
        requireCurrentTeamCanvasSession(session);
        if (owner.team !== session) throw new DOMException("Aborted", "AbortError");
        assertCanvasSaveOwner(owner, session.canvasId);
    };
    assertOwner();
    const liveContent = () => {
        const { nodes, connections, chatSessions, activeChatId } = input.readLiveCanvasContent();
        return { nodes, connections, chatSessions, activeChatId };
    };
    const initial = canonicalize(liveContent());
    const namespace = new AbortController();
    const unsubscribe = onStorageNamespaceChange(() => namespace.abort());
    const signal = AbortSignal.any([input.signal, namespace.signal]);
    const actual = ports || { generate: teamCanvasGeneration.generateBatch, capabilities: teamGenerationCapabilities, persist: persistCanvasDocument, ...recoveryPorts, loadAssets: loadTeamGenerationAssets, verifyAssets: verifyTeamGenerationAssetsUnchanged };
    const expected = new Map<string, ExpectedVideo>();
    const assets: Array<{ prompt: string; snapshots: TeamGenerationAssetSnapshot[] }> = [];
    let snapshot = "";
    try {
        return await actual.generate(session, {
            prepare: async () => {
                assertOwner();
                const capabilities = await actual.capabilities(session.auth.session, signal);
                signal.throwIfAborted();
                assertOwner();
                if (!capabilities?.batch) throw new Error("团队批量生成暂不可用，请逐个生成");
                if (initial !== canonicalize(liveContent())) throw new Error("画布已变化，请重新选择镜头");
                let nodes = [...input.nodesRef.current];
                let connections = [...input.connectionsRef.current];
                if (new Set(nodes.map((node) => node.id)).size !== nodes.length) throw new Error("画布节点身份不唯一，请先核对");
                const sourceScript = nodes.find((node) => node.id === input.scriptNodeId && node.type === CanvasNodeType.Script);
                const allRows = sourceScript?.metadata?.storyboard?.rows || [];
                const selected = new Set(input.rowIds);
                const rows = allRows.filter((row) => selected.has(row.id));
                if (!sourceScript || !selected.size || selected.size !== input.rowIds.length || rows.length !== selected.size || new Set(allRows.map((row) => row.id)).size !== allRows.length) throw new Error("请选择有效且不重复的分镜镜头");
                let script: CanvasNodeData = sourceScript;
                if (rows.some((row) => !row.imageNodeId || !nodes.some((node) => node.id === row.imageNodeId && node.type === CanvasNodeType.Image && node.metadata?.content && node.metadata.storageKey?.startsWith("resource:") && node.metadata.status !== "loading" && node.metadata.taskStatus !== "queued" && node.metadata.taskStatus !== "running"))) throw new Error("请先生成并保存全部选中镜头的首帧");
                const videoModel = buildGenerationConfig(input.config, undefined, "video").model;
                const model = teamCanvasModel(session, videoModel);
                if (teamCanvasCatalog(session).status !== "ready" || !videoModel.startsWith("beeftv::") || model?.capability !== "video" || !model.capabilityConfig?.video?.operations?.includes("image_to_video")) throw new Error("当前团队模型暂不支持已核验的首帧视频生成");
                const targets: Array<{ id: string; frameId: string }> = [];
                const videoSpec = NODE_DEFAULT_SIZE[CanvasNodeType.Video];
                for (const [index, row] of rows.entries()) {
                    const frameId = row.imageNodeId!;
                    const existing = row.videoNodeId ? nodes.find((node) => node.id === row.videoNodeId) : undefined;
                    if (row.videoNodeId && (!existing || existing.type !== CanvasNodeType.Video)) throw new Error("分镜视频节点归属不明确，请先核对");
                    if (existing?.metadata?.content || existing?.metadata?.storageKey) continue;
                    if (hasUnsettledVideo(existing?.metadata)) throw new Error("镜头视频已有未决任务，请先核对原操作");
                    const meta = existing?.metadata;
                    if ((meta?.videoEditOperation && !["text_to_video", "image_to_video", "reference_to_video"].includes(meta.videoEditOperation)) || (meta?.videoStartFrameNodeId && meta.videoStartFrameNodeId !== frameId)) throw new Error("镜头已有不同的首帧或视频模式，请先核对");
                    const prompt = (row.videoMotionPrompt || row.plotDescription).trim();
                    if (!prompt) throw new Error("请先补充分镜视频提示词");
                    const refs = storyboardRowReferenceNodeIds(script, row, nodes, connections, true, existing?.id);
                    for (const id of [meta?.videoEndFrameNodeId, meta?.videoMiddleFrameNodeId]) {
                        if (!id) continue;
                        if (!nodes.some((node) => node.id === id && node.type === CanvasNodeType.Image)) throw new Error("镜头关键帧不存在，请重新选择");
                        if (!refs.includes(id)) refs.push(id);
                    }
                    if (refs.filter((id) => id === frameId).length !== 1) throw new Error("首帧引用无法确认，请重新选择镜头");
                    const composerContent = storyboardComposerContent(prompt, refs, nodes);
                    const metadata: CanvasNodeMetadata = { ...meta, prompt, composerContent, model: videoModel, ...storyboardPromptTemplateMetadata(row, "video"), workflowKind: "shot", workflowTitle: `镜头 ${row.shotNumber} 视频`, shotIndex: row.shotNumber, generationMode: "video", videoEditOperation: meta?.videoEditOperation === "reference_to_video" ? "reference_to_video" : "image_to_video", videoStartFrameNodeId: frameId, seconds: String(row.durationSeconds) };
                    const preferred = { x: script.position.x + script.width + 120, y: script.position.y + index * (videoSpec.height + 36) };
                    const position = existing ? existing.position : findAvailableGenerationGroupPosition(nodes, preferred, videoSpec);
                    const video = existing ? { ...existing, metadata } : createCanvasNode(CanvasNodeType.Video, { x: position.x + videoSpec.width / 2, y: position.y + videoSpec.height / 2 }, { ...metadata, status: "idle" });
                    if (!existing) {
                        video.id = createClientId();
                        if (nodes.some((node) => node.id === video.id)) throw new Error("视频节点身份冲突，请重试");
                        video.title = `镜头 ${row.shotNumber} · 视频`;
                        nodes.push(video);
                    } else nodes = nodes.map((node) => node.id === video.id ? video : node);
                    connections = reconcileStoryboardTargetConnections(connections, script, row, video.id, refs);
                    const currentScript = script;
                    script = { ...currentScript, metadata: { ...currentScript.metadata, storyboard: { ...currentScript.metadata!.storyboard!, rows: currentScript.metadata!.storyboard!.rows.map((item) => item.id === row.id ? { ...item, videoNodeId: video.id } : item) } } };
                    nodes = nodes.map((node) => node.id === script!.id ? script! : node);
                    targets.push({ id: video.id, frameId });
                }
                if (!targets.length) throw new Error("所选镜头视频已存在");
                if (targets.length > 24) throw new Error("团队分镜批量一次最多生成 24 个镜头");
                const targetIds = new Set(targets.map((item) => item.id));
                if (connections.some((edge) => targetIds.has(edge.fromNodeId) && targetIds.has(edge.toNodeId))) throw new Error("批量镜头之间存在依赖，请分开生成");
                for (const target of targets) {
                    const source = nodes.find((node) => node.id === target.id)!;
                    const cleanMetadata = { ...source.metadata };
                    delete cleanMetadata.videoEditOperation;
                    delete cleanMetadata.videoStartFrameNodeId;
                    delete cleanMetadata.videoEndFrameNodeId;
                    delete cleanMetadata.videoMiddleFrameNodeId;
                    delete cleanMetadata.videoMiddleFrameTime;
                    delete cleanMetadata.videoReferenceOrder;
                    const cleanSource = { ...source, metadata: cleanMetadata };
                    nodes = nodes.map((node) => node.id === target.id ? cleanSource : node);
                    const prompt = cleanSource.metadata?.composerContent || cleanSource.metadata?.prompt || "";
                    const snapshots = await actual.loadAssets(session, prompt, signal);
                    signal.throwIfAborted();
                    assertOwner();
                    if (initial !== canonicalize(liveContent())) throw new Error("画布已变化，请重新报价");
                    const prepared = prepareTeamGenerationNode({ session, source: cleanSource, mode: "video", prompt, config: input.config, nodes, connections, previousMayRetry: false, assetSnapshots: snapshots });
                    ({ nodes, connections } = applyPreparedTeamFirstFrame(prepared, cleanSource, target.frameId, prompt, snapshots));
                    const referenceOrder = remapTeamVideoReferenceOrder(source.metadata?.videoReferenceOrder, prepared.references, nodes);
                    nodes = nodes.map((node) => {
                        if (node.id !== target.id) return node;
                        const metadata = { ...node.metadata, videoEditOperation: source.metadata?.videoEditOperation, videoEndFrameNodeId: source.metadata?.videoEndFrameNodeId, videoMiddleFrameNodeId: source.metadata?.videoMiddleFrameNodeId, videoMiddleFrameTime: source.metadata?.videoMiddleFrameTime, videoReferenceOrder: referenceOrder };
                        const compiled = remapTeamVideoPromptReferences(metadata.composerContent || metadata.prompt || "", prepared.references, metadata);
                        return { ...node, metadata: { ...metadata, prompt: compiled, composerContent: compiled, teamGenerationCompiledPrompt: compiled } };
                    });
                    assets.push({ prompt, snapshots });
                    expected.set(target.id, { frameId: target.frameId, modelKey: prepared.modelKey, references: prepared.references, nodes, connections });
                }
                if (connections.some((edge) => targetIds.has(edge.fromNodeId) && targetIds.has(edge.toNodeId))) throw new Error("批量镜头之间存在依赖，请分开生成");
                signal.throwIfAborted();
                assertOwner();
                input.nodesRef.current = nodes;
                input.connectionsRef.current = connections;
                input.setNodes(nodes);
                input.setConnections(connections);
                const live = liveContent();
                snapshot = canonicalize(live);
                await actual.persist(session.canvasId, live);
                signal.throwIfAborted();
                assertOwner();
                if (snapshot !== canonicalize(liveContent())) throw new Error("画布已变化，请重新报价");
                const project = actual.project(session.canvasId);
                if (!project || !Number.isSafeInteger(project.revision) || (project.revision || 0) < 1) throw new Error("画布保存结果未确认，未提交生成");
                return { revision: project.revision!, items: targets.map((target) => ({ nodeId: target.id, modelKey: expected.get(target.id)!.modelKey, kind: "video" as const })) };
            },
            confirm: async (quote) => {
                assertOwner();
                for (const item of quote.items) {
                    const itemQuote = item.quote as TeamGenerationQuote;
                    const target = expected.get(itemQuote.nodeId);
                    if (!target) throw new Error("团队报价的镜头无法核对，请重新报价");
                    verifyTeamGenerationQuote(itemQuote, { mode: "video", ...target, nodes: input.nodesRef.current, connections: input.connectionsRef.current });
                    const pricing = itemQuote.pricing;
                    if (!itemQuote.videoFramePlan && ((pricing.referenceImages ?? 0) !== target.references.image.length || (pricing.referenceVideos ?? 0) !== target.references.video.length || (pricing.referenceAudios ?? 0) !== target.references.audio.length)) throw new Error("团队报价的参考数量不一致，请重新报价");
                }
                if (!(await input.confirm(quote))) return false;
                signal.throwIfAborted();
                assertOwner();
                for (const entry of assets) await actual.verifyAssets(session, entry.prompt, entry.snapshots, signal);
                signal.throwIfAborted();
                assertOwner();
                return true;
            },
            unchanged: () => {
                try { signal.throwIfAborted(); assertOwner(); } catch { return false; }
                return snapshot === canonicalize(liveContent());
            },
            sync: async (_document, charges) => syncFirstFrameRecovery(session, charges, liveContent, () => { signal.throwIfAborted(); assertOwner(); }, actual),
        });
    } finally {
        unsubscribe();
    }
}
