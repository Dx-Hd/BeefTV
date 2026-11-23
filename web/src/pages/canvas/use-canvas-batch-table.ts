import { useCallback, useEffect, useRef, type Dispatch, type SetStateAction } from "react";
import { App } from "antd";
import { nanoid } from "nanoid";

import { NODE_DEFAULT_SIZE } from "@/constant/canvas";
import { batchInputColumns, batchPromptForRow, batchReferenceColumns, batchReferenceHandleId, createBatchRowsFromColumns, createInheritedBatchRow, moveBatchReferenceCell, removeLastBatchReferenceColumn, reorderBatchReferenceColumns } from "@/lib/canvas/canvas-batch-table";
import { createCanvasNode } from "@/lib/canvas/canvas-project-domain";
import { buildGenerationConfig, resetGenerationTaskMetadata } from "@/lib/canvas/canvas-project-generation";
import { batchTableCostTargets, estimateBatchCostSummaryText } from "@/lib/generation-cost-estimate";
import { referencedAssetIdsInPrompt } from "@/lib/canvas/canvas-resource-references";
import { isCanvasNodeGenerating } from "@/lib/canvas/canvas-node-task-state";
import { navigateToSettings } from "@/lib/settings-navigation";
import { teamGenerationStatusByTask, type TeamGenerationStatus } from "@/services/api/team-member";
import { getTeamCanvasSession, requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import { confirmCanvasGeneration, showTeamGenerationFeedback } from "./canvas-generation-preflight";
import { teamBatchGenerationConfirmation } from "./team-canvas-generation-confirmation";
import { modelDisplayName, useConfigStore, useEffectiveConfig } from "@/stores/use-config-store";
import { CanvasNodeType, type CanvasBatchRow, type CanvasBatchTableData, type CanvasConnection, type CanvasGenerationBatchMode, type CanvasNodeData } from "@/types/canvas";
import type { CanvasPageUiStoreHook } from "@/stores/canvas/use-canvas-page-ui-store";

type Options = {
    pageUi: CanvasPageUiStoreHook;
    projectId: string;
    nodesRef: { current: CanvasNodeData[] };
    connectionsRef: { current: CanvasConnection[] };
    setNodes: Dispatch<SetStateAction<CanvasNodeData[]>>;
    setConnections: Dispatch<SetStateAction<CanvasConnection[]>>;
    enqueueGenerationBatch: (sourceNodeId: string, mode: CanvasGenerationBatchMode, targets: Array<{ rowId: string; nodeId: string }>, options?: { concurrency?: number }) => string | undefined;
};

function selectReadyBatchRows(sourceNode: CanvasNodeData, table: CanvasBatchTableData, allNodes: CanvasNodeData[], requested: Set<string> | null): CanvasBatchRow[] {
    const activeNodeIds = new Set(
        (sourceNode.metadata?.generationBatches || [])
            .filter((batch) => batch.mode === "batch_image")
            .flatMap((batch) => batch.items.filter((item) => ["waiting", "submitting", "queued", "running"].includes(item.status)).map((item) => item.nodeId)),
    );
    return table.rows.filter((row) => {
        const inputNodeIds = row.inputNodeIds.filter(Boolean);
        if (!row.enabled || (requested && !requested.has(row.id)) || !batchPromptForRow(table, row).trim()) return false;
        if (table.operation === "try_on" && inputNodeIds.length < 2) return false;
        if (!inputNodeIds.length || inputNodeIds.some((id) => !allNodes.some((node) => node.id === id && node.type === CanvasNodeType.Image && Boolean(node.metadata?.content || node.metadata?.storageKey)))) return false;
        const output = row.outputNodeId ? allNodes.find((node) => node.id === row.outputNodeId) : undefined;
        if (output && activeNodeIds.has(output.id)) return false;
        // 操作列的单行生成允许对已完成结果重新生成；顶部批量按钮仍只提交未完成项。
        if (requested) return true;
        return !output?.metadata?.content;
    });
}

function batchSubmissionSignature(table: CanvasBatchTableData, rows: CanvasBatchRow[], imageModel: string): string {
    return JSON.stringify({
        imageModel,
        operation: table.operation,
        concurrency: table.concurrency,
        rows: rows.map((row) => ({
            id: row.id,
            prompt: batchPromptForRow(table, row).trim(),
            inputNodeIds: row.inputNodeIds.filter(Boolean),
            outputNodeId: row.outputNodeId || "",
        })),
    });
}

export async function prepareTeamBatchTableTargets(input: {
    session: TeamCanvasSession;
    nodeId: string;
    requestedRowIds?: string[];
    imageModel: string;
    nodesRef: { current: CanvasNodeData[] };
    connectionsRef: { current: CanvasConnection[] };
    signal: AbortSignal;
    queryStatus?: (session: string, taskId: string, signal?: AbortSignal) => Promise<TeamGenerationStatus>;
}) {
    const { session, nodeId, imageModel, nodesRef, connectionsRef, signal } = input;
    requireCurrentTeamCanvasSession(session);
    signal.throwIfAborted();
    const before = JSON.stringify([nodesRef.current, connectionsRef.current]);
    const source = nodesRef.current.find((node) => node.id === nodeId && node.type === CanvasNodeType.BatchTable);
    const table = source?.metadata?.batchTable;
    if (!source || !table || !["try_on", "creative"].includes(table.operation)) throw new Error("批量创作表内容无法确认");
    const requested = input.requestedRowIds?.length ? new Set(input.requestedRowIds) : null;
    if (requested && requested.size !== input.requestedRowIds?.length) throw new Error("批量任务行重复，请重新选择");
    const rows = selectReadyBatchRows(source, table, nodesRef.current, requested).filter((row) => requested || !nodesRef.current.find((node) => node.id === row.outputNodeId)?.metadata?.storageKey);
    if (!rows.length || (requested && rows.length !== requested.size)) throw new Error("没有可提交的任务，请检查参考图和提示词");
    if (rows.length > 24 || new Set(rows.map((row) => row.id)).size !== rows.length) throw new Error("团队批量一次支持 1 至 24 个独立任务");
    if (!Number.isSafeInteger(table.concurrency) || table.concurrency < 1 || rows.length > table.concurrency) throw new Error("任务数超过表格并发上限，请分批生成或调整并发数");
    if (source.metadata?.generationBatches?.some((batch) => batch.mode === "batch_image" && batch.items.some((item) => ["waiting", "submitting", "queued", "running"].includes(item.status)))) throw new Error("表格中已有任务未完成，请先核对");
    const outputIds = table.rows.map((row) => row.outputNodeId).filter((id): id is string => Boolean(id));
    if (new Set(outputIds).size !== outputIds.length) throw new Error("多行共用了结果节点，请先核对");
    const checked = new Set<string>();
    const checkOutput = async (output: CanvasNodeData) => {
        if (checked.has(output.id)) return;
        checked.add(output.id);
        const meta = output.metadata;
        if (!meta?.taskId && (meta?.taskClientOperationId || meta?.generationSubmissionState || meta?.taskStatus || meta?.status === "loading")) throw new Error("表格中有任务状态尚未确认，请先核对");
        if (!meta?.taskId) return;
        const status = await (input.queryStatus || teamGenerationStatusByTask)(session.auth.session, meta.taskId, signal);
        signal.throwIfAborted();
        requireCurrentTeamCanvasSession(session);
        const charge = status?.charge as (TeamGenerationStatus["charge"] & { teamId?: string; kind?: string }) | undefined;
        if (!charge?.id || charge.teamId !== session.auth.member.teamId || !charge.memberId || charge.canvasId !== session.canvasId || charge.nodeId !== output.id || charge.taskId !== meta.taskId || charge.kind !== "image" || !["allowed", "confirm"].includes(status.outcome?.regenerate || "")) throw new Error("原任务或积分仍在核对，请勿重新生成");
        const ready = status.taskStatus === "succeeded" && charge.status === "settled" && status.outcome?.phase === "ready" && Boolean(meta.content || meta.storageKey);
        const refunded = ["failed", "cancelled"].includes(status.taskStatus) && charge.status === "refunded" && status.outcome?.phase === "failed";
        if (!ready && !refunded) throw new Error("原任务或积分仍在核对，请勿重新生成");
    };
    for (const row of table.rows) {
        if (!row.outputNodeId) continue;
        const output = nodesRef.current.find((node) => node.id === row.outputNodeId && node.type === CanvasNodeType.Image);
        if (!output) throw new Error("原结果节点无法确认，请先核对");
        await checkOutput(output);
    }
    for (const row of rows) {
        const ids = row.inputNodeIds.filter(Boolean);
        if (new Set(ids).size !== ids.length || row.inputNodeIds.slice(0, ids.length).some((id) => !id)) throw new Error("参考图位置或顺序无法确认，请先整理");
        if ([...batchPromptForRow(table, row).matchAll(/@参考图(\d+)/gu)].some((match) => Number(match[1]) < 1 || Number(match[1]) > ids.length)) throw new Error("提示词引用的参考图不存在");
        if (ids.some((id) => {
            const node = nodesRef.current.find((item) => item.id === id);
            return !node || node.type !== CanvasNodeType.Image || !node.metadata?.storageKey?.startsWith("resource:") || isCanvasNodeGenerating(node);
        })) throw new Error("参考图尚未保存为可用的团队素材，请先核对");
    }
    if (before !== JSON.stringify([nodesRef.current, connectionsRef.current])) throw new Error("表格或参考图已变化，请重新生成");
    const nodes = [...nodesRef.current];
    const connections = [...connectionsRef.current];
    const outputs = new Map<string, string>();
    const imageSpec = NODE_DEFAULT_SIZE[CanvasNodeType.Image];
    rows.forEach((row, index) => {
        const prompt = batchPromptForRow(table, row).trim();
        const existing = row.outputNodeId ? nodes.find((node) => node.id === row.outputNodeId) : undefined;
        const meta = existing?.metadata as (CanvasNodeData["metadata"] & { teamGenerationPromptInput?: string; teamGenerationCompiledPrompt?: string }) | undefined;
        const savedPrompt = meta?.teamGenerationCompiledPrompt === meta?.composerContent ? meta?.teamGenerationPromptInput : meta?.composerContent || meta?.prompt;
        const assetIds = referencedAssetIdsInPrompt(prompt);
        const incoming = existing ? connections.filter((edge) => edge.toNodeId === existing.id) : [];
        const rowEdges = incoming.filter((edge) => row.inputNodeIds.includes(edge.fromNodeId)).map((edge) => edge.fromNodeId);
        const reusable = existing && !meta?.taskId && !meta?.taskClientOperationId && !meta?.content && !meta?.storageKey && !meta?.generationSubmissionState && !meta?.taskStatus && meta?.status === "idle" && meta.batchSourceNodeId === nodeId && meta.batchRowId === row.id && meta.batchOperation === table.operation && meta.model === imageModel && savedPrompt === prompt && JSON.stringify(meta.batchInputNodeIds) === JSON.stringify(row.inputNodeIds) && JSON.stringify(rowEdges) === JSON.stringify(row.inputNodeIds.filter(Boolean)) && incoming.filter((edge) => edge.fromNodeId === nodeId && edge.relation === "batch-output" && edge.storyboardRowId === row.id).length === 1 && incoming.every((edge) => edge.fromNodeId === nodeId || row.inputNodeIds.includes(edge.fromNodeId) || assetIds.includes((nodes.find((node) => node.id === edge.fromNodeId)?.metadata as { teamGenerationAssetId?: string } | undefined)?.teamGenerationAssetId || ""));
        if (reusable) { outputs.set(row.id, existing.id); return; }
        const output = createCanvasNode(CanvasNodeType.Image, { x: source.position.x + source.width + 120 + imageSpec.width / 2, y: source.position.y + index * (imageSpec.height + 32) + imageSpec.height / 2 }, { prompt, composerContent: prompt, model: imageModel, generationMode: "image", generationType: "edit", workflowKind: "final", workflowTitle: `${table.operation === "try_on" ? "换装" : "创意"}任务 ${index + 1}`, status: "idle", batchSourceNodeId: nodeId, batchRowId: row.id, batchOperation: table.operation, batchInputNodeIds: row.inputNodeIds });
        output.title = `${table.operation === "try_on" ? "换装" : "创意"} · ${index + 1}`;
        nodes.push(output);
        row.inputNodeIds.filter(Boolean).forEach((id) => connections.push({ id: nanoid(), fromNodeId: id, toNodeId: output.id }));
        connections.push({ id: nanoid(), fromNodeId: nodeId, toNodeId: output.id, relation: "batch-output", storyboardRowId: row.id });
        outputs.set(row.id, output.id);
    });
    const sourceIndex = nodes.findIndex((node) => node.id === nodeId);
    nodes[sourceIndex] = { ...source, metadata: { ...source.metadata, batchTable: { ...table, rows: table.rows.map((row) => outputs.has(row.id) ? { ...row, outputNodeId: outputs.get(row.id) } : row) } } };
    return { nodes, connections, targetIds: rows.map((row) => outputs.get(row.id)!) };
}

export function useCanvasBatchTable({pageUi,  projectId, nodesRef, connectionsRef, setNodes, setConnections, enqueueGenerationBatch }: Options) {
    const { message, modal } = App.useApp();
    const effectiveConfig = useEffectiveConfig();
    const isAiConfigReady = useConfigStore((state) => state.isAiConfigReady);
    const batchLifetime = useRef(new AbortController());
    const confirmingRef = useRef(false);
    useEffect(() => {
        const controller = new AbortController();
        batchLifetime.current = controller;
        return () => controller.abort();
    }, [projectId]);

    const patchTable = useCallback((nodeId: string, patch: Partial<CanvasBatchTableData>) => {
        setNodes((current) => current.map((node) => node.id !== nodeId ? node : { ...node, metadata: { ...node.metadata, batchTable: { operation: "try_on", concurrency: 10, rows: [], ...node.metadata?.batchTable, ...patch } } }));
    }, [setNodes]);

    const updateRow = useCallback((nodeId: string, rowId: string, patch: Partial<CanvasBatchRow>) => {
        const node = nodesRef.current.find((item) => item.id === nodeId);
        if (!node?.metadata?.batchTable) return;
        patchTable(nodeId, { rows: node.metadata.batchTable.rows.map((row) => row.id === rowId ? { ...row, ...patch } : row) });
    }, [nodesRef, patchTable]);

    const addRow = useCallback((nodeId: string) => {
        const table = nodesRef.current.find((item) => item.id === nodeId)?.metadata?.batchTable;
        if (!table) return;
        patchTable(nodeId, { rows: [...table.rows, createInheritedBatchRow(table.operation, table.rows)] });
    }, [nodesRef, patchTable]);

    const removeRow = useCallback((nodeId: string, rowId: string) => {
        const table = nodesRef.current.find((item) => item.id === nodeId)?.metadata?.batchTable;
        if (!table) return;
        patchTable(nodeId, { rows: table.rows.filter((row) => row.id !== rowId) });
    }, [nodesRef, patchTable]);

    const addReferenceColumn = useCallback((nodeId: string) => {
        const table = nodesRef.current.find((item) => item.id === nodeId)?.metadata?.batchTable;
        if (!table) return;
        const columns = batchReferenceColumns(table);
        if (columns.length >= 6) return message.info("最多支持 6 组参考图");
        const nextIndex = columns.length + 1;
        patchTable(nodeId, { referenceColumns: [...columns, { id: `reference-${nanoid()}`, label: `参考图 ${nextIndex}` }] });
    }, [message, nodesRef, patchTable]);

    const removeReferenceColumn = useCallback((nodeId: string) => {
        const table = nodesRef.current.find((item) => item.id === nodeId)?.metadata?.batchTable;
        if (!table) return;
        const columns = batchReferenceColumns(table);
        const nextTable = removeLastBatchReferenceColumn(table);
        if (!nextTable) return message.info("至少保留 1 组参考图");
        const removed = columns.at(-1);
        patchTable(nodeId, nextTable);
        if (removed) {
            const handleId = batchReferenceHandleId(removed.id);
            setConnections((current) => current.filter((connection) => !(connection.toNodeId === nodeId && connection.toHandleId === handleId)));
        }
    }, [message, nodesRef, patchTable, setConnections]);

    const syncRowsFromConnections = useCallback((nodeId: string, silent = false) => {
        const node = nodesRef.current.find((item) => item.id === nodeId);
        const table = node?.metadata?.batchTable;
        if (!node || !table) return false;
        const nodeById = new Map(nodesRef.current.map((item) => [item.id, item]));
        const columns = batchInputColumns(node, connectionsRef.current).map((column) => column.filter((inputNodeId) => {
            const input = nodeById.get(inputNodeId);
            return input?.type === CanvasNodeType.Image && Boolean(input.metadata?.content || input.metadata?.storageKey);
        }));
        if (!columns.some((column) => column.length)) {
            if (!silent) message.warning("请先把图片节点连接到批量创作表");
            return false;
        }
        const rows = createBatchRowsFromColumns(table.operation, columns, table.rows);
        if (!rows.length) {
            if (!silent) message.warning("批量换装至少需要一张人物图和一张服装图");
            return false;
        }
        if (JSON.stringify(rows) === JSON.stringify(table.rows)) return true;
        patchTable(nodeId, { rows });
        if (!silent) {
            const added = Math.max(0, rows.length - table.rows.length);
            message.success(added ? `已同步连线并新增 ${added} 行，原有任务均已保留` : "已同步最新连线，原有任务均已保留");
        }
        return true;
    }, [connectionsRef, message, nodesRef, patchTable]);

    const fillRowsFromConnections = useCallback((nodeId: string) => {
        syncRowsFromConnections(nodeId);
    }, [syncRowsFromConnections]);

    const reorderReferenceColumns = useCallback((nodeId: string, fromColumnId: string, toColumnId: string) => {
        const table = nodesRef.current.find((item) => item.id === nodeId)?.metadata?.batchTable;
        if (!table) return;
        const nextTable = reorderBatchReferenceColumns(table, fromColumnId, toColumnId);
        if (nextTable !== table) patchTable(nodeId, nextTable);
    }, [nodesRef, patchTable]);

    const moveReferenceCell = useCallback((nodeId: string, sourceRowId: string, sourceColumnIndex: number, targetRowId: string, targetColumnIndex: number) => {
        const table = nodesRef.current.find((item) => item.id === nodeId)?.metadata?.batchTable;
        if (!table) return;
        const nextTable = moveBatchReferenceCell(table, sourceRowId, sourceColumnIndex, targetRowId, targetColumnIndex);
        if (nextTable !== table) patchTable(nodeId, { rows: nextTable.rows });
    }, [nodesRef, patchTable]);

    const generateRows = useCallback(async (nodeId: string, requestedRowIds?: string[]) => {
        if (confirmingRef.current) return;
        const team = getTeamCanvasSession();
        if (team) {
            const signal = batchLifetime.current.signal;
            confirmingRef.current = true;
            let targets: string[] = [];
            try {
                if (team.canvasId !== projectId) throw new Error("当前团队画布已切换，请重新打开");
                const { executeTeamStoryboardBatch } = await import("./team-canvas-generation-executor");
                const result = await executeTeamStoryboardBatch({
                    session: team, mode: "image", config: effectiveConfig, nodesRef, connectionsRef, setNodes, setConnections, signal,
                    prepareTargets: async () => {
                        const imageModel = buildGenerationConfig(effectiveConfig, undefined, "image").model;
                        if (!isAiConfigReady(effectiveConfig, imageModel)) throw new Error("当前没有可用的团队图片模型");
                        const prepared = await prepareTeamBatchTableTargets({ session: team, nodeId, requestedRowIds, imageModel, nodesRef, connectionsRef, signal });
                        nodesRef.current = prepared.nodes; connectionsRef.current = prepared.connections;
                        setNodes(prepared.nodes); setConnections(prepared.connections);
                        targets = prepared.targetIds;
                        return targets;
                    },
                    confirm: (quote) => confirmCanvasGeneration((callbacks) => modal.confirm({ title: "确认团队批量生成", content: teamBatchGenerationConfirmation(quote), okText: "确认生成", cancelText: "取消", centered: true, ...callbacks }), signal),
                });
                requireCurrentTeamCanvasSession(team);
                if (result.recovered) modal.info({ title: "已核对原生成操作", content: "已恢复上次团队生成，请查看画布任务状态；本次没有重新生成。", okText: "知道了", centered: true });
                else if (result.submitted) { pageUi.getState().setSelectedNodeIds(new Set(targets)); message.success("批量任务已提交"); }
            } catch (error) {
                if (!signal.aborted) showTeamGenerationFeedback(modal, team, error, "团队批量生成未完成", "团队批量生成提示");
            } finally { confirmingRef.current = false; }
            return;
        }
        const sourceNode = nodesRef.current.find((item) => item.id === nodeId);
        const table = sourceNode?.metadata?.batchTable;
        if (!sourceNode || !table) return;
        const imageModel = buildGenerationConfig(effectiveConfig, undefined, "image").model;
        if (!isAiConfigReady(effectiveConfig, imageModel)) {
            navigateToSettings({ continueCreation: true });
            return;
        }
        const requested = requestedRowIds?.length ? new Set(requestedRowIds) : null;
        const rows = selectReadyBatchRows(sourceNode, table, nodesRef.current, requested);
        if (!rows.length) return message.info("没有可提交的未完成任务，请检查参考图和提示词");
        const initialSignature = batchSubmissionSignature(table, rows, imageModel);

        const signal = batchLifetime.current.signal;
        confirmingRef.current = true;
        let currentRows = rows;
        let latestSourceNode = sourceNode;
        let latestTable = table;
        try {
            const cost = await estimateBatchCostSummaryText(batchTableCostTargets(effectiveConfig, rows, nodesRef.current), signal);
            if (signal.aborted) return;
            const afterEstimateNode = nodesRef.current.find((item) => item.id === nodeId);
            const afterEstimateTable = afterEstimateNode?.metadata?.batchTable;
            if (!afterEstimateNode || !afterEstimateTable) return;
            const afterEstimateModel = buildGenerationConfig(effectiveConfig, undefined, "image").model;
            const afterEstimateRows = selectReadyBatchRows(afterEstimateNode, afterEstimateTable, nodesRef.current, requested);
            if (batchSubmissionSignature(afterEstimateTable, afterEstimateRows, afterEstimateModel) !== initialSignature) {
                return message.info("表格内容刚发生变动，请重新确认后再生成");
            }

            const confirmed = await new Promise<boolean>((resolve) => {
                let settled = false;
                let detachAbort = () => {};
                const finish = (value: boolean) => {
                    if (settled) return;
                    settled = true;
                    detachAbort();
                    resolve(value);
                };
                const dialog = modal.confirm({
                    title: `确认提交 ${afterEstimateRows.length} 个批量图片任务`,
                    content: [`模型：${modelDisplayName(effectiveConfig, afterEstimateModel)}；并发上限：${afterEstimateTable.concurrency}`, cost].filter(Boolean).join("。") + "。",
                    okText: "确认生成",
                    cancelText: "取消",
                    centered: true,
                    onOk: () => finish(true),
                    onCancel: () => finish(false),
                });
                const onAbort = () => {
                    dialog.destroy();
                    finish(false);
                };
                detachAbort = () => signal.removeEventListener("abort", onAbort);
                if (signal.aborted) {
                    onAbort();
                    return;
                }
                signal.addEventListener("abort", onAbort, { once: true });
            });
            if (!confirmed || signal.aborted) return;

            const postConfirmNode = nodesRef.current.find((item) => item.id === nodeId);
            const postConfirmTable = postConfirmNode?.metadata?.batchTable;
            if (!postConfirmNode || !postConfirmTable) return;
            const postConfirmModel = buildGenerationConfig(effectiveConfig, undefined, "image").model;
            const postConfirmRows = selectReadyBatchRows(postConfirmNode, postConfirmTable, nodesRef.current, requested);
            if (batchSubmissionSignature(postConfirmTable, postConfirmRows, postConfirmModel) !== initialSignature) {
                return message.info("表格内容已变更，请重新确认后再生成");
            }
            latestSourceNode = postConfirmNode;
            latestTable = postConfirmTable;
            currentRows = postConfirmRows;
        } finally {
            confirmingRef.current = false;
        }

        const imageSpec = NODE_DEFAULT_SIZE[CanvasNodeType.Image];
        const nextNodes = [...nodesRef.current];
        let nextConnections = [...connectionsRef.current];
        const outputByRowId = new Map<string, string>();
        const targets: Array<{ rowId: string; nodeId: string }> = [];
        currentRows.forEach((row, index) => {
            const existingIndex = row.outputNodeId ? nextNodes.findIndex((node) => node.id === row.outputNodeId && node.type === CanvasNodeType.Image) : -1;
            const prompt = batchPromptForRow(latestTable, row).trim();
            const metadata = {
                ...(existingIndex >= 0 ? resetGenerationTaskMetadata(nextNodes[existingIndex].metadata) : {}),
                prompt,
                composerContent: prompt,
                model: buildGenerationConfig(effectiveConfig, undefined, "image").model,
                generationMode: "image" as const,
                generationType: "edit" as const,
                workflowKind: "final" as const,
                workflowTitle: `${latestTable.operation === "try_on" ? "换装" : "创意"}任务 ${index + 1}`,
                status: "idle" as const,
                batchSourceNodeId: nodeId,
                batchRowId: row.id,
                batchOperation: latestTable.operation,
                batchInputNodeIds: row.inputNodeIds,
            };
            const output = existingIndex >= 0
                ? { ...nextNodes[existingIndex], metadata }
                : createCanvasNode(CanvasNodeType.Image, { x: latestSourceNode.position.x + latestSourceNode.width + 120 + imageSpec.width / 2, y: latestSourceNode.position.y + index * (imageSpec.height + 32) + imageSpec.height / 2 }, metadata);
            output.title = `${latestTable.operation === "try_on" ? "换装" : "创意"} · ${index + 1}`;
            if (existingIndex >= 0) nextNodes[existingIndex] = output;
            else nextNodes.push(output);
            nextConnections = nextConnections.filter((connection) => connection.toNodeId !== output.id);
            row.inputNodeIds.filter(Boolean).forEach((inputNodeId) => nextConnections.push({ id: nanoid(), fromNodeId: inputNodeId, toNodeId: output.id }));
            nextConnections.push({ id: nanoid(), fromNodeId: latestSourceNode.id, toNodeId: output.id, relation: "batch-output", storyboardRowId: row.id });
            outputByRowId.set(row.id, output.id);
            targets.push({ rowId: row.id, nodeId: output.id });
        });
        const sourceIndex = nextNodes.findIndex((node) => node.id === latestSourceNode.id);
        if (sourceIndex < 0) return;
        nextNodes[sourceIndex] = { ...latestSourceNode, metadata: { ...latestSourceNode.metadata, batchTable: { ...latestTable, rows: latestTable.rows.map((row) => outputByRowId.has(row.id) ? { ...row, outputNodeId: outputByRowId.get(row.id) } : row) } } };
        nodesRef.current = nextNodes;
        connectionsRef.current = nextConnections;
        setNodes(nextNodes);
        setConnections(nextConnections);
        pageUi.getState().setSelectedNodeIds(new Set(targets.map((target) => target.nodeId)));
        if (enqueueGenerationBatch(nodeId, "batch_image", targets, { concurrency: latestTable.concurrency })) message.success(`${targets.length} 个任务已加入并发队列`);
    }, [pageUi, connectionsRef, effectiveConfig, enqueueGenerationBatch, isAiConfigReady, message, modal, nodesRef, setConnections, setNodes]);

    return { addReferenceColumn, addRow, fillRowsFromConnections, generateRows, moveReferenceCell, patchTable, removeReferenceColumn, removeRow, reorderReferenceColumns, syncRowsFromConnections, updateRow };
}
