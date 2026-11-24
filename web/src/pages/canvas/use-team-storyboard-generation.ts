import { withTeamAvailablePoints } from "@/components/team/team-available-points";
import { createElement, useCallback, useEffect, useRef, type Dispatch, type SetStateAction } from "react";
import { App } from "antd";
import { canonicalize } from "json-canonicalize";

import { isEmbeddedRuntime } from "@/lib/embedded-runtime";
import { sameCanvasDocument } from "@/lib/canvas/canvas-content";
import { normalizeCanvasNodeTimestamps } from "@/lib/canvas/canvas-node-timestamps";
import { normalizeCanvasMediaNodeSemanticsList } from "@/lib/canvas/canvas-node-semantics";
import { getActiveUserScope, onStorageNamespaceChange } from "@/lib/user-scope";
import type { Skill } from "@/services/api/skills";
import { getUnconfirmedCanvasDiagnostic, hasUnconfirmedCanvasEdits, persistCanvasDocument, refreshLocalCanvasProjectIfChanged, syncLocalCanvasProjectToBackend } from "@/services/local-workspace-repository";
import { normalizeTeamCanvasProject } from "@/services/team-canvas-document";
import { readTeamCanvasProject } from "@/services/team-canvas-repository";
import { teamCanvasCatalog, teamCanvasModel } from "@/services/team-canvas-models";
import { getTeamCanvasSession, requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import { teamCanvasStoryboard, TeamStoryboardPendingError, TeamStoryboardResultError, type TeamStoryboardControls, type TeamStoryboardReceipt } from "@/services/team-canvas-storyboard";
import { useCanvasStore, type CanvasProject } from "@/stores/canvas/use-canvas-store";
import { useEffectiveConfig } from "@/stores/use-config-store";
import { useSyncProgressStore } from "@/stores/use-sync-progress-store";
import { CanvasNodeType, type CanvasNodeData } from "@/types/canvas";
import { confirmCanvasGeneration } from "./canvas-generation-preflight";

type EditorContent = Pick<CanvasProject, "nodes" | "connections" | "chatSessions" | "activeChatId">;
type TeamStoryboardOptions = {
    projectId: string;
    addedSkills: Skill[];
    readLiveCanvasContent(): EditorContent;
    saveCanvasProject(): Promise<boolean>;
    setNodes: Dispatch<SetStateAction<CanvasNodeData[]>>;
};

type Guard = { session: TeamCanvasSession; signal: AbortSignal; scope: string; check(): void; close(): void };

function createGuard(projectId: string, lifetime: AbortSignal, callerSignal?: AbortSignal): Guard {
    const session = getTeamCanvasSession();
    if (!session || session.canvasId !== projectId) throw new Error("团队画布已切换，请重新打开");
    requireCurrentTeamCanvasSession(session);
    const scope = getActiveUserScope();
    const expected = isEmbeddedRuntime() ? `embedded-workspace-v1:${session.scope}` : session.scope;
    if (scope !== expected) throw new Error("团队画布作用域不匹配，请重新打开");
    const scopeController = new AbortController();
    const close = onStorageNamespaceChange(() => scopeController.abort());
    const signal = AbortSignal.any([lifetime, scopeController.signal, ...(callerSignal ? [callerSignal] : [])]);
    const check = () => {
        signal.throwIfAborted();
        requireCurrentTeamCanvasSession(session);
        if (getActiveUserScope() !== scope) throw new Error("团队画布作用域已切换，请重新打开");
        if (!session.auth.member.active || !["editor", "admin"].includes(session.auth.member.role)) throw new Error("当前成员没有分镜生成权限");
    };
    return { session, signal, scope, check, close };
}

function editorSnapshot(readLive: () => EditorContent) {
    const live = readLive();
    return canonicalize([live.nodes, live.connections, live.chatSessions || [], live.activeChatId ?? null]);
}

function liveMatchesSaved(saved: CanvasProject, live: CanvasProject) {
    if (saved.nodes.length !== live.nodes.length) return false;
    const opened = normalizeCanvasMediaNodeSemanticsList(normalizeCanvasNodeTimestamps(saved.nodes, { createdAt: saved.createdAt, updatedAt: saved.updatedAt }));
    const nodes = live.nodes.map((node, index) => saved.nodes[index].id === node.id && canonicalize(opened[index]) === canonicalize(node) ? saved.nodes[index] : node);
    return sameCanvasDocument(saved, { ...live, nodes });
}

async function waitForPendingSave(guard: Guard) {
    if (getUnconfirmedCanvasDiagnostic(guard.session.canvasId)?.reason !== "pending") return;
    await new Promise<void>((resolve, reject) => {
        let finished = false;
        const finish = (error?: unknown) => {
            if (finished) return;
            finished = true;
            clearTimeout(timer);
            unsubscribe();
            guard.signal.removeEventListener("abort", abort);
            if (error) reject(error); else resolve();
        };
        const check = () => {
            try {
                guard.check();
                if (getUnconfirmedCanvasDiagnostic(guard.session.canvasId)?.reason !== "pending") finish();
            } catch (error) { finish(error); }
        };
        const abort = () => finish(new DOMException("Aborted", "AbortError"));
        const timer = setTimeout(() => finish(new Error("画布保存仍在进行，请稍后核对")), 10_000);
        const unsubscribe = useSyncProgressStore.subscribe(check);
        guard.signal.addEventListener("abort", abort, { once: true });
        check();
    });
}

async function confirmedEditor(guard: Guard, readLive: () => EditorContent, flushPending = false) {
    guard.check();
    if (flushPending && hasUnconfirmedCanvasEdits(guard.session.canvasId)) {
        await syncLocalCanvasProjectToBackend(guard.session.canvasId);
        guard.check();
    }
    await waitForPendingSave(guard);
    guard.check();
    const remote = await readTeamCanvasProject(guard.session, guard.session.canvasId);
    guard.check();
    const project = useCanvasStore.getState().openProject(guard.session.canvasId);
    if (!project || !Number.isSafeInteger(project.revision) || (project.revision || 0) < 1 || hasUnconfirmedCanvasEdits(project.id)) throw new Error("画布仍有未保存内容或冲突，请先处理后重试");
    const saved = normalizeTeamCanvasProject(project, true);
    const baseline = normalizeTeamCanvasProject(remote, true);
    const live = normalizeTeamCanvasProject({ ...project, ...readLive() }, true);
    if (saved.revision !== baseline.revision || !sameCanvasDocument(saved, baseline) || (!sameCanvasDocument(saved, live) && !liveMatchesSaved(saved, live))) throw new Error("画布内容在保存期间发生变化，请重新核对");
    return saved;
}

function assertSupported(node: CanvasNodeData, prompt: string) {
    if (!prompt.trim()) throw new Error("请填写分镜剧情内容");
    const meta = node.metadata || {};
    const values = meta as Record<string, unknown>;
    if (/@技能\s*\d+/u.test(prompt) || meta.skillIds?.length || meta.skillVersions?.length || meta.skillFiles?.length || meta.references?.length || ["providerOptions", "textOptions", "systemPrompt", "skillSnapshot", "agentRequests", "referenceImages", "referenceVideos", "referenceAudios", "promptTemplateOperation"].some((key) => values[key] != null)) {
        throw new Error("当前引用或高级参数暂不支持团队分镜生成");
    }
}

export function useTeamStoryboardGeneration(options: TeamStoryboardOptions) {
    const { modal } = App.useApp();
    const config = useEffectiveConfig();
    const latest = useRef({ options, config });
    latest.current = { options, config };
    const lifetime = useRef(new AbortController());
    const active = useRef(false);
    useEffect(() => {
        const controller = new AbortController();
        lifetime.current = controller;
        return () => controller.abort();
    }, [options.projectId]);

    const run = useCallback(async (mode: "generate" | "restore", nodeId = "", prompt = "", callerSignal?: AbortSignal): Promise<boolean> => {
        if (active.current) return false;
        const { options: initial } = latest.current;
        let guard: Guard | undefined;
        try {
            guard = createGuard(initial.projectId, lifetime.current.signal, callerSignal);
            guard.check();
            active.current = true;
            const owner = guard;
            let submittedSnapshot = "";
            const controls: TeamStoryboardControls = {
                signal: owner.signal,
                prepare: async () => {
                    owner.check();
                    const { options: current, config: effective } = latest.current;
                    const before = current.readLiveCanvasContent();
                    const source = before.nodes.find((node) => node.id === nodeId && node.type === CanvasNodeType.Script);
                    if (!source || before.nodes.filter((node) => node.id === nodeId).length !== 1) throw new Error("分镜节点不存在，请重新打开画布");
                    assertSupported(source, prompt);
                    if (teamCanvasCatalog(owner.session).textStatus !== "ready") throw new Error("团队文本模型目录尚未就绪，请稍后重试");
                    const modelKey = source.metadata?.model || effective.textModel;
                    const model = teamCanvasModel(owner.session, modelKey);
                    if (!model || model.capability !== "text" || model.protocol !== "chat-completion" || !Number.isSafeInteger(model.maxOutputTokens) || !model.maxOutputTokens || model.maxOutputTokens > 1_000_000) throw new Error("当前团队文本模型不可用，请重新选择");
                    if (!await current.saveCanvasProject()) throw new Error("画布保存未完成，尚未提交生成");
                    owner.check();
                    await confirmedEditor(owner, current.readLiveCanvasContent, true);
                    const live = current.readLiveCanvasContent();
                    const savedSource = live.nodes.find((node) => node.id === nodeId && node.type === CanvasNodeType.Script);
                    if (!savedSource) throw new Error("分镜节点已变化，请重新报价");
                    assertSupported(savedSource, prompt);
                    const currentModel = savedSource.metadata?.model || effective.textModel;
                    if (currentModel !== modelKey) throw new Error("分镜模型已变化，请重新报价");
                    const nodes = live.nodes.map((node) => node.id === nodeId ? { ...node, metadata: { ...node.metadata, model: modelKey, prompt, composerContent: prompt } } : node);
                    current.setNodes(nodes);
                    const changed = current.readLiveCanvasContent();
                    submittedSnapshot = editorSnapshot(current.readLiveCanvasContent);
                    await persistCanvasDocument(owner.session.canvasId, { nodes: changed.nodes, connections: changed.connections, chatSessions: changed.chatSessions, activeChatId: changed.activeChatId });
                    owner.check();
                    if (submittedSnapshot !== editorSnapshot(current.readLiveCanvasContent)) throw new Error("画布已变化，请重新报价");
                    const saved = await confirmedEditor(owner, current.readLiveCanvasContent, true);
                    const actual = saved.nodes.find((node) => node.id === nodeId && node.type === CanvasNodeType.Script);
                    if (actual?.metadata?.model !== modelKey || actual.metadata?.composerContent !== prompt) throw new Error("分镜输入尚未保存，请重新报价");
                    return { nodeId, revision: saved.revision!, modelKey, maxOutputTokens: model.maxOutputTokens };
                },
                unchanged: () => {
                    try { owner.check(); return Boolean(submittedSnapshot) && submittedSnapshot === editorSnapshot(latest.current.options.readLiveCanvasContent) && !hasUnconfirmedCanvasEdits(owner.session.canvasId); }
                    catch { return false; }
                },
                confirm: (quote) => confirmCanvasGeneration((callbacks) => modal.confirm({
                    title: "确认团队分镜生成",
                    content: withTeamAvailablePoints(`本次生成预计使用 ${quote.pricing.points} 积分。已有镜头将被替换，原图片和视频会保留。引用的媒体素材仅以标题、标签和文字描述参与，模型不会读取图片、视频、音频或绘图内容。`, quote.pricing.points),
                    okText: "确认生成", cancelText: "取消", centered: true, ...callbacks,
                }), owner.signal),
                prepareApply: async (receipt: TeamStoryboardReceipt) => {
                    owner.check();
                    const current = latest.current.options;
                    if (!receipt.appliedRevision) {
                        if (!await current.saveCanvasProject()) throw new Error("画布保存未完成，请先处理草稿");
                        owner.check();
                    }
                    const project = await confirmedEditor(owner, current.readLiveCanvasContent, !receipt.appliedRevision);
                    const snapshot = editorSnapshot(current.readLiveCanvasContent);
                    return {
                        revision: project.revision!,
                        unchanged: () => {
                            try { owner.check(); return snapshot === editorSnapshot(latest.current.options.readLiveCanvasContent) && !hasUnconfirmedCanvasEdits(owner.session.canvasId); }
                            catch { return false; }
                        },
                    };
                },
                sync: async (receipt, unchanged) => {
                    owner.check();
                    if (!unchanged()) return false;
                    await refreshLocalCanvasProjectIfChanged(owner.session.canvasId, owner.check);
                    owner.check();
                    const project = await confirmedEditor(owner, latest.current.options.readLiveCanvasContent);
                    const script = project.nodes.find((node) => node.id === receipt.nodeId && node.type === CanvasNodeType.Script);
                    return Boolean(project.revision && project.revision >= receipt.appliedRevision && script && Array.isArray(script.metadata?.storyboard?.rows) && script.metadata.storyboard.rows.length);
                },
            };
            const result = mode === "generate" ? await teamCanvasStoryboard.generate(owner.session, controls) : await teamCanvasStoryboard.restore(owner.session, controls);
            owner.check();
            if (result.state === "refunded") modal.info({ title: "原分镜操作已结束", content: "原操作未发送，预留积分已退回。", okText: "知道了", centered: true });
            if (result.state === "applied" && (mode === "restore" || ("recovered" in result && result.recovered))) modal.info({ title: "已恢复原分镜操作", content: "原分镜结果已同步，本次没有重新生成。", okText: "知道了", centered: true });
            return result.state === "applied";
        } catch (error) {
            if (!guard?.signal.aborted && (!guard || getTeamCanvasSession() === guard.session)) {
                if (error instanceof TeamStoryboardResultError) {
                    modal.warning({ title: "原分镜结果未写入", content: createElement("div", null, createElement("p", null, error.message), createElement("pre", { style: { maxHeight: 240, overflow: "auto", whiteSpace: "pre-wrap", userSelect: "text" } }, error.resultText)), okText: "知道了", centered: true });
                } else if (error instanceof TeamStoryboardPendingError) {
                    modal.warning({ title: "原分镜操作待核对", content: error.message, okText: "知道了", centered: true });
                } else {
                    modal.warning({ title: "团队分镜生成提示", content: error instanceof Error ? error.message : "分镜生成未完成，请稍后重试。", okText: "知道了", centered: true });
                }
            }
            return false;
        } finally {
            guard?.close();
            active.current = false;
        }
    }, [modal]);
    const generate = useCallback((nodeId: string, prompt: string, callerSignal?: AbortSignal) => run("generate", nodeId, prompt, callerSignal), [run]);
    const restore = useCallback((callerSignal?: AbortSignal) => run("restore", "", "", callerSignal), [run]);
    return { generate, restore };
}
