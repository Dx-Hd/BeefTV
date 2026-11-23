import { canonicalize } from "json-canonicalize";
import { nanoid } from "nanoid";
import type { Dispatch, SetStateAction } from "react";

import { sameCanvasDocument } from "@/lib/canvas/canvas-content";
import { normalizeCanvasNodeTimestamps } from "@/lib/canvas/canvas-node-timestamps";
import { normalizeCanvasMediaNodeSemanticsList } from "@/lib/canvas/canvas-node-semantics";
import { resetInterruptedGeneration } from "@/lib/canvas/canvas-project-generation";
import { fitNodeSize } from "@/lib/canvas/canvas-node-size";
import { getUpscaleOutputPosition } from "@/lib/canvas/canvas-upscale";
import { onStorageNamespaceChange } from "@/lib/user-scope";
import type { TeamCanvas } from "@/services/api/team-member";
import type { TeamUpscaleBatchQuote, TeamUpscaleCharge, TeamUpscaleQuote } from "@/services/api/team-upscale";
import { assertCanvasSaveOwner, captureCanvasSaveOwner } from "@/services/canvas-backend-save-owner";
import { getUnconfirmedCanvasDiagnostic, hasUnconfirmedCanvasEdits, persistCanvasDocument, syncLocalCanvasProjectToBackend } from "@/services/local-workspace-repository";
import { normalizeTeamCanvasProject } from "@/services/team-canvas-document";
import { teamUpscaleSharedCoordinator } from "@/services/team-canvas-generation";
import { readTeamCanvasProject } from "@/services/team-canvas-repository";
import { createTeamUpscaleCoordinator, readTeamUpscaleIntent } from "@/services/team-canvas-upscale";
import { createTeamUpscaleBatchCoordinator } from "@/services/team-canvas-upscale-batch";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import { useCanvasStore, type CanvasProject } from "@/stores/canvas/use-canvas-store";
import { useSyncProgressStore } from "@/stores/use-sync-progress-store";
import { CanvasNodeType, type CanvasConnection, type CanvasNodeData } from "@/types/canvas";
import { syncTeamGenerationCanvas } from "./team-canvas-generation-executor";

const coordinator = createTeamUpscaleCoordinator(teamUpscaleSharedCoordinator);
const batchCoordinator = createTeamUpscaleBatchCoordinator(teamUpscaleSharedCoordinator);
export type TeamUpscaleEditorContent = Pick<CanvasProject, "nodes" | "connections" | "chatSessions" | "activeChatId">;
type Guard = { signal: AbortSignal; check(): void; close(): void };

function ownerGuard(session: TeamCanvasSession, signal?: AbortSignal, assertCurrent?: () => void): Guard {
    const owner = captureCanvasSaveOwner();
    if (owner.team !== session) throw new DOMException("Aborted", "AbortError");
    const namespace = new AbortController();
    const close = onStorageNamespaceChange(() => namespace.abort());
    const combined = signal ? AbortSignal.any([signal, namespace.signal]) : namespace.signal;
    const check = () => {
        combined.throwIfAborted();
        assertCurrent?.();
        requireCurrentTeamCanvasSession(session);
        assertCanvasSaveOwner(owner, session.canvasId);
    };
    try { check(); } catch (error) { close(); throw error; }
    return { signal: combined, check, close };
}

function editorSnapshot(readLive: () => TeamUpscaleEditorContent) {
    const live = readLive();
    return canonicalize([live.nodes, live.connections, live.chatSessions || [], live.activeChatId ?? null]);
}

function syncSnapshot(readLive: () => TeamUpscaleEditorContent, nodeIds: string | string[]) {
    const live = readLive();
    const selected = new Set(Array.isArray(nodeIds) ? nodeIds : [nodeIds]);
    const nodes = live.nodes.map(node => {
        if (!selected.has(node.id)) return node;
        const metadata = { ...node.metadata };
        for (const key of ["taskId", "taskStatus", "status", "taskClientOperationId", "generationSubmissionState"]) delete (metadata as Record<string, unknown>)[key];
        return { ...node, metadata };
    });
    return canonicalize([nodes, live.connections, live.chatSessions || [], live.activeChatId ?? null]);
}

function liveMatchesSaved(saved: CanvasProject, live: CanvasProject) {
    if (saved.nodes.length !== live.nodes.length) return false;
    const opened = normalizeCanvasMediaNodeSemanticsList(normalizeCanvasNodeTimestamps(resetInterruptedGeneration(saved.nodes), { createdAt: saved.createdAt, updatedAt: saved.updatedAt }));
    const nodes = live.nodes.map((node, index) => saved.nodes[index].id === node.id && canonicalize(opened[index]) === canonicalize(node) ? saved.nodes[index] : node);
    return sameCanvasDocument(saved, { ...live, nodes });
}

export async function syncTeamUpscaleReceipts(session: TeamCanvasSession, charges: TeamUpscaleCharge[], readLive: () => TeamUpscaleEditorContent, assertCurrent: () => void, sync = syncTeamGenerationCanvas) {
    assertCurrent();
    if (!charges.length || new Set(charges.map(charge => charge.nodeId)).size !== charges.length || new Set(charges.map(charge => charge.taskId)).size !== charges.length) throw new Error("超分回执不完整，请核对原操作");
    const nodeIds = charges.map(charge => charge.nodeId);
    const project = useCanvasStore.getState().openProject(session.canvasId);
    if (!project) throw new Error("画布尚未就绪，请先核对原超分操作");
    const saved = normalizeTeamCanvasProject(project, true);
    const live = normalizeTeamCanvasProject({ ...project, ...readLive() }, true);
    if (!sameCanvasDocument(saved, live) && !liveMatchesSaved(saved, live) && syncSnapshot(() => saved, nodeIds) !== syncSnapshot(() => live, nodeIds)) throw new Error("画布已有未保存改动，请先保存后核对原超分操作");
    const stable = syncSnapshot(readLive, nodeIds);
    const check = () => {
        assertCurrent();
        if (syncSnapshot(readLive, nodeIds) !== stable) throw new Error("画布已变化，请继续核对原超分操作");
    };
    const waitForSave = async () => {
        if (getUnconfirmedCanvasDiagnostic(session.canvasId)?.reason !== "pending") return;
        const waiting = new AbortController();
        const close = onStorageNamespaceChange(() => waiting.abort());
        try { await waitForPendingSave(session, { signal: waiting.signal, check, close }); }
        finally { close(); }
    };
    await waitForSave();
    check();
    const reason = getUnconfirmedCanvasDiagnostic(session.canvasId)?.reason;
    if (reason && reason !== "pendingProjection") throw new Error("画布仍有未保存内容，请先保存后核对原超分操作");
    await sync(session, charges, check);
    check();
    await waitForSave();
    check();
    if (hasUnconfirmedCanvasEdits(session.canvasId)) throw new Error("画布仍有未保存内容，请先保存后核对原超分操作");
}

export function syncTeamUpscaleReceipt(session: TeamCanvasSession, charge: TeamUpscaleCharge, readLive: () => TeamUpscaleEditorContent, assertCurrent: () => void, sync = syncTeamGenerationCanvas) {
    return syncTeamUpscaleReceipts(session, [charge], readLive, assertCurrent, sync);
}

async function waitForPendingSave(session: TeamCanvasSession, guard: Guard) {
    if (getUnconfirmedCanvasDiagnostic(session.canvasId)?.reason === "pending") {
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
                try { guard.check(); if (getUnconfirmedCanvasDiagnostic(session.canvasId)?.reason !== "pending") finish(); }
                catch (error) { finish(error); }
            };
            const abort = () => finish(new DOMException("Aborted", "AbortError"));
            const timer = setTimeout(() => finish(new Error("画布保存仍在进行，请稍后核对")), 10_000);
            const unsubscribe = useSyncProgressStore.subscribe(check);
            guard.signal.addEventListener("abort", abort, { once: true });
            check();
        });
    }
    guard.check();
}

async function confirmedEditor(session: TeamCanvasSession, guard: Guard, readLive: () => TeamUpscaleEditorContent, flushPending = false) {
    guard.check();
    if (flushPending && hasUnconfirmedCanvasEdits(session.canvasId)) {
        await syncLocalCanvasProjectToBackend(session.canvasId);
        guard.check();
    }
    await waitForPendingSave(session, guard);
    guard.check();
    const remote = await readTeamCanvasProject(session, session.canvasId);
    guard.check();
    const project = useCanvasStore.getState().openProject(session.canvasId);
    if (!project || !Number.isSafeInteger(project.revision) || (project.revision || 0) < 1 || hasUnconfirmedCanvasEdits(project.id)) throw new Error("画布仍有未保存内容或冲突，请先处理后重试");
    const saved = normalizeTeamCanvasProject(project, true);
    const baseline = normalizeTeamCanvasProject(remote, true);
    const live = normalizeTeamCanvasProject({ ...project, ...readLive() }, true);
    if (saved.revision !== baseline.revision || !sameCanvasDocument(saved, baseline) || (!sameCanvasDocument(saved, live) && !liveMatchesSaved(saved, live))) throw new Error("画布内容在保存期间发生变化，请重新核对");
    return saved;
}

export type TeamUpscaleExecutionInput = {
    session: TeamCanvasSession;
    processorNodeId: string;
    sourceNodeId: string;
    nodesRef: { current: CanvasNodeData[] };
    connectionsRef: { current: CanvasConnection[] };
    setNodes: Dispatch<SetStateAction<CanvasNodeData[]>>;
    setConnections: Dispatch<SetStateAction<CanvasConnection[]>>;
    readLiveCanvasContent(): TeamUpscaleEditorContent;
    saveCanvasProject(options: { requireRemote: true }): Promise<boolean>;
    signal: AbortSignal;
    assertCurrent?(): void;
    confirm(quote: TeamUpscaleQuote, signal: AbortSignal): Promise<boolean>;
};

export type TeamUpscaleExecutionPorts = {
    generate: typeof coordinator.generate;
    persist: typeof persistCanvasDocument;
    confirmed: typeof confirmedEditor;
    pending: typeof readTeamUpscaleIntent;
    exclusive: typeof teamUpscaleSharedCoordinator.exclusive;
    sync: typeof syncTeamGenerationCanvas;
};
const ports: TeamUpscaleExecutionPorts = { generate: coordinator.generate, persist: persistCanvasDocument, confirmed: confirmedEditor, pending: readTeamUpscaleIntent, exclusive: teamUpscaleSharedCoordinator.exclusive, sync: syncTeamGenerationCanvas };

export async function executeTeamUpscale(input: TeamUpscaleExecutionInput, deps: TeamUpscaleExecutionPorts = ports) {
    const { session } = input;
    const guard = ownerGuard(session, input.signal, input.assertCurrent);
    let snapshot = "";
    let submittedSyncSnapshot = "";
    let outputId = "";
    let edgeId = "";
    let saved = false;
    let submitted = false;
    const current = () => editorSnapshot(input.readLiveCanvasContent);
    const cleanup = async () => deps.exclusive(session, async () => {
        guard.check();
        if (!saved || !outputId || current() !== snapshot || await deps.pending(session)) return;
        guard.check();
        if (current() !== snapshot) return;
        await deps.confirmed(session, guard, input.readLiveCanvasContent);
        guard.check();
        if (current() !== snapshot) return;
        const previousNodes = input.nodesRef.current;
        const previousConnections = input.connectionsRef.current;
        const nodes = previousNodes.filter(node => node.id !== outputId);
        const connections = previousConnections.filter(edge => edge.id !== edgeId);
        input.nodesRef.current = nodes;
        input.connectionsRef.current = connections;
        input.setNodes(nodes);
        input.setConnections(connections);
        const changed = input.readLiveCanvasContent();
        const cleaned = current();
        try {
            await deps.persist(session.canvasId, { nodes: changed.nodes, connections: changed.connections, chatSessions: changed.chatSessions, activeChatId: changed.activeChatId });
            guard.check();
            if (current() !== cleaned) throw new Error("画布已变化，请核对临时超分节点");
        } catch (error) {
            if (!guard.signal.aborted && current() === cleaned) {
                input.nodesRef.current = previousNodes;
                input.connectionsRef.current = previousConnections;
                input.setNodes(previousNodes);
                input.setConnections(previousConnections);
            }
            throw error;
        }
    });
    try {
        const result = await deps.generate(session, {
            signal: guard.signal,
            assertCurrent: guard.check,
            prepare: async () => {
                guard.check();
                if (!await input.saveCanvasProject({ requireRemote: true })) throw new Error("画布保存未完成，尚未提交超分");
                guard.check();
                await deps.confirmed(session, guard, input.readLiveCanvasContent, true);
                guard.check();
                const live = input.readLiveCanvasContent();
                const processor = live.nodes.find(node => node.id === input.processorNodeId);
                const source = live.nodes.find(node => node.id === input.sourceNodeId);
                if (!processor || processor.type !== CanvasNodeType.Upscale || !source || (source.type !== CanvasNodeType.Image && source.type !== CanvasNodeType.Video) || !live.connections.some(edge => edge.fromNodeId === source.id && edge.toNodeId === processor.id)) throw new Error("超分素材或连接已变化，请重新选择");
                const size = fitNodeSize(source.metadata?.naturalWidth || source.width, source.metadata?.naturalHeight || source.height);
                outputId = `upscale-result-${nanoid()}`;
                edgeId = nanoid();
                const output: CanvasNodeData = { id: outputId, type: source.type, title: `${source.title || (source.type === CanvasNodeType.Video ? "视频" : "图片")} · AI超分`, position: getUpscaleOutputPosition(processor, 0, live.nodes, size), ...size, metadata: { generatedFromNodeId: source.id, generatedFromProcessingNodeId: processor.id } };
                const nodes = [...live.nodes, output];
                const connections = [...live.connections, { id: edgeId, fromNodeId: processor.id, toNodeId: outputId }];
                input.nodesRef.current = nodes;
                input.connectionsRef.current = connections;
                input.setNodes(nodes);
                input.setConnections(connections);
                const changed = input.readLiveCanvasContent();
                snapshot = current();
                submittedSyncSnapshot = syncSnapshot(input.readLiveCanvasContent, outputId);
                await deps.persist(session.canvasId, { nodes: changed.nodes, connections: changed.connections, chatSessions: changed.chatSessions, activeChatId: changed.activeChatId });
                guard.check();
                if (current() !== snapshot) throw new Error("画布已变化，请重新报价");
                const project = await deps.confirmed(session, guard, input.readLiveCanvasContent, true);
                guard.check();
                if (current() !== snapshot || !project.nodes.some(node => node.id === outputId && node.type === source.type) || !project.connections.some(edge => edge.id === edgeId && edge.fromNodeId === processor.id && edge.toNodeId === outputId)) throw new Error("画布保存未确认，请核对后重试");
                saved = true;
                return { canvasId: session.canvasId, processorNodeId: processor.id, sourceNodeId: source.id, outputNodeId: outputId, revision: project.revision!, mediaType: source.type === CanvasNodeType.Video ? "video" as const : "image" as const };
            },
            confirm: quote => input.confirm(quote, guard.signal),
            unchanged: () => { try { guard.check(); return Boolean(snapshot) && current() === snapshot && !hasUnconfirmedCanvasEdits(session.canvasId); } catch { return false; } },
            sync: async (_document, charge) => {
                guard.check();
                if (submittedSyncSnapshot && syncSnapshot(input.readLiveCanvasContent, charge.nodeId) !== submittedSyncSnapshot) throw new Error("画布已有新改动，请先核对原超分操作");
                await syncTeamUpscaleReceipt(session, charge, input.readLiveCanvasContent, guard.check, deps.sync);
            },
        });
        submitted = result.submitted;
        return result;
    } finally {
        try { if (saved && !submitted && !guard.signal.aborted) await cleanup(); }
        finally { guard.close(); }
    }
}

export async function restoreTeamUpscale(session: TeamCanvasSession, sync: (document: TeamCanvas, charge: TeamUpscaleCharge, assertCurrent: () => void) => Promise<void>, controls: { signal?: AbortSignal; assertCurrent?(): void } = {}) {
    const guard = ownerGuard(session, controls.signal, controls.assertCurrent);
    try {
        return await coordinator.restore(session, async (document, charge) => {
            guard.check();
            await sync(document, charge, guard.check);
            guard.check();
        }, { signal: guard.signal, assertCurrent: guard.check });
    } finally { guard.close(); }
}

export type TeamUpscaleBatchExecutionInput = Omit<TeamUpscaleExecutionInput, "sourceNodeId" | "confirm"> & {
    sourceNodeIds: string[];
    confirm(quote: TeamUpscaleBatchQuote, signal: AbortSignal): Promise<boolean>;
};

export type TeamUpscaleBatchExecutionPorts = Omit<TeamUpscaleExecutionPorts, "generate"> & { generate: typeof batchCoordinator.generate };
const batchPorts: TeamUpscaleBatchExecutionPorts = { ...ports, generate: batchCoordinator.generate };

export async function executeTeamUpscaleBatch(input: TeamUpscaleBatchExecutionInput, deps: TeamUpscaleBatchExecutionPorts = batchPorts) {
    const { session } = input;
    const guard = ownerGuard(session, input.signal, input.assertCurrent);
    let snapshot = "";
    let submittedSyncSnapshot = "";
    const outputIds: string[] = [], edgeIds: string[] = [];
    let saved = false, submitted = false;
    const current = () => editorSnapshot(input.readLiveCanvasContent);
    const cleanup = async () => deps.exclusive(session, async () => {
        guard.check();
        if (!saved || !outputIds.length || current() !== snapshot || await deps.pending(session)) return;
        guard.check();
        if (current() !== snapshot) return;
        await deps.confirmed(session, guard, input.readLiveCanvasContent);
        guard.check();
        if (current() !== snapshot) return;
        const previousNodes = input.nodesRef.current, previousConnections = input.connectionsRef.current;
        const nodes = previousNodes.filter(node => !outputIds.includes(node.id));
        const connections = previousConnections.filter(edge => !edgeIds.includes(edge.id));
        input.nodesRef.current = nodes;
        input.connectionsRef.current = connections;
        input.setNodes(nodes);
        input.setConnections(connections);
        const changed = input.readLiveCanvasContent(), cleaned = current();
        try {
            await deps.persist(session.canvasId, { nodes: changed.nodes, connections: changed.connections, chatSessions: changed.chatSessions, activeChatId: changed.activeChatId });
            guard.check();
            if (current() !== cleaned) throw new Error("画布已变化，请核对临时超分节点");
        } catch (error) {
            if (!guard.signal.aborted && current() === cleaned) {
                input.nodesRef.current = previousNodes;
                input.connectionsRef.current = previousConnections;
                input.setNodes(previousNodes);
                input.setConnections(previousConnections);
            }
            throw error;
        }
    });
    try {
        const result = await deps.generate(session, {
            signal: guard.signal,
            assertCurrent: guard.check,
            prepare: async () => {
                guard.check();
                if (!Array.isArray(input.sourceNodeIds) || !input.sourceNodeIds.length || input.sourceNodeIds.length > 24 || input.sourceNodeIds.some(id => typeof id !== "string" || !id.trim()) || new Set(input.sourceNodeIds).size !== input.sourceNodeIds.length) throw new Error("请选择 1 至 24 个不同的图片或视频素材");
                if (!await input.saveCanvasProject({ requireRemote: true })) throw new Error("画布保存未完成，尚未提交批量超分");
                guard.check();
                await deps.confirmed(session, guard, input.readLiveCanvasContent, true);
                guard.check();
                const live = input.readLiveCanvasContent();
                const processors = live.nodes.filter(node => node.id === input.processorNodeId);
                if (processors.length !== 1 || processors[0].type !== CanvasNodeType.Upscale) throw new Error("超分处理节点已变化，请重新选择");
                const processor = processors[0];
                const sources = input.sourceNodeIds.map(id => {
                    const matches = live.nodes.filter(node => node.id === id);
                    const source = matches[0];
                    if (matches.length !== 1 || (source.type !== CanvasNodeType.Image && source.type !== CanvasNodeType.Video) || source.metadata?.status === "loading" || source.metadata?.status === "error" || typeof source.metadata?.storageKey !== "string" || !source.metadata.storageKey.startsWith("resource:") || live.connections.filter(edge => edge.fromNodeId === id && edge.toNodeId === processor.id).length !== 1) throw new Error("超分素材或连接已变化，请重新选择");
                    return source;
                });
                const nodes = [...live.nodes], connections = [...live.connections];
                const items = sources.map((source, index) => {
                    const size = fitNodeSize(source.metadata?.naturalWidth || source.width, source.metadata?.naturalHeight || source.height);
                    const outputId = `upscale-result-${nanoid()}`, edgeId = nanoid();
                    const output: CanvasNodeData = { id: outputId, type: source.type, title: `${source.title || (source.type === CanvasNodeType.Video ? "视频" : "图片")} · AI超分`, position: getUpscaleOutputPosition(processor, index, nodes, size), ...size, metadata: { generatedFromNodeId: source.id, generatedFromProcessingNodeId: processor.id } };
                    nodes.push(output);
                    connections.push({ id: edgeId, fromNodeId: processor.id, toNodeId: outputId });
                    outputIds.push(outputId);
                    edgeIds.push(edgeId);
                    return { processorNodeId: processor.id, sourceNodeId: source.id, outputNodeId: outputId };
                });
                input.nodesRef.current = nodes;
                input.connectionsRef.current = connections;
                input.setNodes(nodes);
                input.setConnections(connections);
                const changed = input.readLiveCanvasContent();
                snapshot = current();
                submittedSyncSnapshot = syncSnapshot(input.readLiveCanvasContent, outputIds);
                await deps.persist(session.canvasId, { nodes: changed.nodes, connections: changed.connections, chatSessions: changed.chatSessions, activeChatId: changed.activeChatId });
                guard.check();
                if (current() !== snapshot) throw new Error("画布已变化，请重新报价");
                const project = await deps.confirmed(session, guard, input.readLiveCanvasContent, true);
                guard.check();
                if (current() !== snapshot || items.some((item, index) => !project.nodes.some(node => node.id === item.outputNodeId && node.type === sources[index].type) || !project.connections.some(edge => edge.id === edgeIds[index] && edge.fromNodeId === processor.id && edge.toNodeId === item.outputNodeId))) throw new Error("画布保存未确认，请核对后重试");
                saved = true;
                return { canvasId: session.canvasId, revision: project.revision!, items, mediaTypes: sources.map(source => source.type === CanvasNodeType.Video ? "video" as const : "image" as const) };
            },
            confirm: quote => input.confirm(quote, guard.signal),
            unchanged: () => { try { guard.check(); return Boolean(snapshot) && current() === snapshot && !hasUnconfirmedCanvasEdits(session.canvasId); } catch { return false; } },
            sync: async (_document, charges) => {
                guard.check();
                if (submittedSyncSnapshot && syncSnapshot(input.readLiveCanvasContent, charges.map(charge => charge.nodeId)) !== submittedSyncSnapshot) throw new Error("画布已有新改动，请先核对原批次");
                await syncTeamUpscaleReceipts(session, charges, input.readLiveCanvasContent, guard.check, deps.sync);
            },
        });
        submitted = result.submitted;
        return result;
    } finally {
        try { if (saved && !submitted && !guard.signal.aborted) await cleanup(); }
        finally { guard.close(); }
    }
}

export async function restoreTeamUpscaleBatch(session: TeamCanvasSession, sync: (document: TeamCanvas, charges: TeamUpscaleCharge[], assertCurrent: () => void) => Promise<void>, controls: { signal?: AbortSignal; assertCurrent?(): void } = {}) {
    const guard = ownerGuard(session, controls.signal, controls.assertCurrent);
    try {
        return await batchCoordinator.restore(session, async (document, charges) => {
            guard.check();
            await sync(document, charges, guard.check);
            guard.check();
        }, { signal: guard.signal, assertCurrent: guard.check });
    } finally { guard.close(); }
}
