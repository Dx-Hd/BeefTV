import { canonicalize } from "json-canonicalize";
import { isolateCopiedNodeMetadata } from "@/lib/canvas/canvas-node-copy";
import { createCanvasNode } from "@/lib/canvas/canvas-project-domain";
import { workflowLevels } from "@/lib/canvas/reusable-workflow-instance";
import { CanvasNodeType, type CanvasConnection, type CanvasNodeData, type Position } from "@/types/canvas";

export type TeamCanvasDraft = { revision: number; title: string; nodes: CanvasNodeData[]; connections?: CanvasConnection[] };

export function expandTeamCanvasWorkflow(draft: TeamCanvasDraft, nodeId: string, generated: (kind: CanvasNodeType.Image | CanvasNodeType.Video | CanvasNodeType.Audio, prompt: string, position: Position, parameters: Record<string, string>) => CanvasNodeData): TeamCanvasDraft {
    const source = draft.nodes.find(node => node.id === nodeId);
    const definition = source?.metadata?.reusableWorkflow?.definition;
    if (!source || !definition?.nodes.length) throw new Error("请先添加工作流步骤。");
    const ids = new Set(definition.nodes.map(node => node.id));
    if (ids.size !== definition.nodes.length || definition.edges.some(edge => !ids.has(edge.fromNodeId) || !ids.has(edge.toNodeId))) throw new Error("工作流连接包含不存在或重复的步骤。");
    const level = workflowLevels(definition);
    const rows = new Map<number, number>();
    const mapping = new Map<string, string>();
    const mediaTypes = { text: CanvasNodeType.Text, image: CanvasNodeType.Image, video: CanvasNodeType.Video, audio: CanvasNodeType.Audio } as const;
    const parameterKeys = ["size", "quality", "count", "seconds", "vquality", "generateAudio", "watermark", "audioVoice", "audioFormat", "audioSpeed", "audioPitch", "audioVolume", "audioInstructions", "transparentBackground"];
    const nodes = definition.nodes.map(step => {
        if (step.role !== "input" && step.role !== "constant" && step.role !== "generation") throw new Error(`「${step.title}」是处理步骤，请在工作流编辑中保留原定义；当前展开支持输入、固定素材和生成步骤。`);
        const column = level(step.id), row = rows.get(column) || 0;
        rows.set(column, row + 1);
        const position = { x: source.position.x + 500 + column * 340, y: source.position.y + row * 280 };
        const kind = mediaTypes[step.mediaType];
        let node: CanvasNodeData;
        if (step.role === "generation") {
            if (kind === CanvasNodeType.Text) throw new Error("团队工作流的文字请使用输入或固定文字步骤。");
            const parameters = Object.fromEntries(parameterKeys.filter(key => step.config?.[key] !== undefined).map(key => [key, String(step.config![key])]));
            if (typeof step.config?.modelOption === "string") parameters.model = step.config.modelOption;
            node = generated(kind, typeof step.config?.prompt === "string" ? step.config.prompt : "", position, parameters);
        } else {
            node = { ...createCanvasNode(kind, position, { status: step.resourceId || step.text ? "success" : "idle", ...(step.resourceId ? { storageKey: `resource:${step.resourceId}` } : {}), ...(step.text !== undefined ? { content: step.text } : {}) }), id: crypto.randomUUID() };
        }
        mapping.set(step.id, node.id);
        return { ...node, title: step.title || node.title };
    });
    const connections = definition.edges.map(edge => ({ id: crypto.randomUUID(), fromNodeId: mapping.get(edge.fromNodeId)!, toNodeId: mapping.get(edge.toNodeId)! }));
    return { ...draft, nodes: [...draft.nodes, ...nodes], connections: [...(draft.connections || []), ...connections] };
}

export function sameTeamCanvasDocument(a: TeamCanvasDraft, b: TeamCanvasDraft) {
    return canonicalize([a.title, a.nodes, a.connections || []]) === canonicalize([b.title, b.nodes, b.connections || []]);
}

export function reconcileTeamStoryboardDraft(before: TeamCanvasDraft, after: TeamCanvasDraft): TeamCanvasDraft {
    let changed = false;
    let connections = after.connections || [];
    const nodes = after.nodes.map(node => {
        const storyboard = node.type === CanvasNodeType.Script ? node.metadata?.storyboard : undefined;
        const previousRows = before.nodes.find(item => item.id === node.id && item.type === CanvasNodeType.Script)?.metadata?.storyboard?.rows;
        if (!storyboard || !previousRows) return node;
        const previous = new Map(previousRows.map(row => [row.id, row]));
        const remaining = new Set(storyboard.rows.map(row => row.id));
        const removed = new Set(previousRows.filter(row => !remaining.has(row.id)).map(row => row.id));
        let rowsChanged = false;
        const rows = storyboard.rows.map((row, index) => {
            const old = previous.get(row.id);
            const clearImage = old && old.imageGenerationPrompt !== row.imageGenerationPrompt && row.imagePromptTemplateVariables !== undefined;
            const clearVideo = old && old.videoMotionPrompt !== row.videoMotionPrompt && row.videoPromptTemplateVariables !== undefined;
            const renumber = removed.size > 0 && row.shotNumber !== index + 1;
            if (!clearImage && !clearVideo && !renumber) return row;
            const next = { ...row, ...(renumber ? { shotNumber: index + 1 } : {}) };
            if (clearImage) delete next.imagePromptTemplateVariables;
            if (clearVideo) delete next.videoPromptTemplateVariables;
            rowsChanged = true;
            return next;
        });
        if (removed.size) {
            const kept = connections.filter(edge => !(
                ((edge.fromNodeId === node.id || edge.toNodeId === node.id) && edge.storyboardRowId && removed.has(edge.storyboardRowId)) ||
                (edge.fromNodeId === node.id && edge.fromHandleId?.startsWith("row:") && removed.has(edge.fromHandleId.slice(4))) ||
                (edge.toNodeId === node.id && edge.toHandleId?.startsWith("row:") && removed.has(edge.toHandleId.slice(4)))
            ));
            if (kept.length !== connections.length) { connections = kept; changed = true; }
        }
        if (!rowsChanged) return node;
        changed = true;
        return { ...node, metadata: { ...node.metadata, storyboard: { ...storyboard, rows } } };
    });
    return changed ? { ...after, nodes, connections } : after;
}

export function connectTeamCanvas(draft: TeamCanvasDraft, fromNodeId: string, toNodeId: string): TeamCanvasDraft {
    if (fromNodeId === toNodeId || !draft.nodes.some(node => node.id === fromNodeId) || !draft.nodes.some(node => node.id === toNodeId)) throw new Error("请选择两个不同的现有节点。");
    const connections = draft.connections || [];
    if (connections.some(edge => edge.fromNodeId === fromNodeId && edge.toNodeId === toNodeId)) return draft;
    const visited = new Set<string>();
    const pending = [toNodeId];
    while (pending.length) {
        const id = pending.pop()!;
        if (id === fromNodeId) throw new Error("这条连线会形成循环，请调整连接方向。");
        if (visited.has(id)) continue;
        visited.add(id);
        connections.filter(edge => edge.fromNodeId === id).forEach(edge => pending.push(edge.toNodeId));
    }
    return { ...draft, connections: [...connections, { id: crypto.randomUUID(), fromNodeId, toNodeId }] };
}

export function moveTeamCanvasNodes(draft: TeamCanvasDraft, positions: Record<string, Position>): TeamCanvasDraft {
    if (!draft.nodes.some(node => positions[node.id] && (positions[node.id].x !== node.position.x || positions[node.id].y !== node.position.y))) return draft;
    return { ...draft, nodes: draft.nodes.map(node => positions[node.id] ? { ...node, position: positions[node.id] } : node) };
}

export function deleteTeamCanvasNodes(draft: TeamCanvasDraft, ids: ReadonlySet<string>): TeamCanvasDraft {
    if (!draft.nodes.some(node => ids.has(node.id))) return draft;
    return { ...draft, nodes: draft.nodes.filter(node => !ids.has(node.id)), connections: (draft.connections || []).filter(edge => !ids.has(edge.fromNodeId) && !ids.has(edge.toNodeId)) };
}

export function duplicateTeamCanvasNodes(draft: TeamCanvasDraft, ids: ReadonlySet<string>): TeamCanvasDraft {
    const sources = draft.nodes.filter(node => ids.has(node.id));
    if (!sources.length) return draft;
    const idMap = new Map(sources.map(node => [node.id, crypto.randomUUID()]));
    const nodes = sources.map(source => {
        const metadata = isolateCopiedNodeMetadata(source, idMap);
        if (metadata.reusableWorkflow) {
            metadata.reusableWorkflow = structuredClone(metadata.reusableWorkflow);
            delete metadata.reusableWorkflow.run;
            delete metadata.reusableWorkflow.intent;
            delete metadata.reusableWorkflow.error;
            delete metadata.reusableWorkflow.runApplied;
        }
        if (metadata.workflowSlot) {
            metadata.workflowSlot = { ...metadata.workflowSlot, instanceId: idMap.get(metadata.workflowSlot.instanceId) || metadata.workflowSlot.instanceId, status: undefined, error: undefined };
        }
        return { ...source, id: idMap.get(source.id)!, title: `${source.title || "节点"} 副本`, position: { x: source.position.x + 48, y: source.position.y + 48 }, parentId: source.parentId ? idMap.get(source.parentId) : undefined, metadata };
    });
    const connections = (draft.connections || []).filter(edge => ids.has(edge.toNodeId)).map(edge => ({ ...edge, id: crypto.randomUUID(), fromNodeId: idMap.get(edge.fromNodeId) || edge.fromNodeId, toNodeId: idMap.get(edge.toNodeId)! }));
    return { ...draft, nodes: [...draft.nodes, ...nodes], connections: [...(draft.connections || []), ...connections] };
}
