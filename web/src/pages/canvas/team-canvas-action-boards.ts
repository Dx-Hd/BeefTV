import { NODE_DEFAULT_SIZE } from "@/constant/canvas";
import { createCanvasNode } from "@/lib/canvas/canvas-project-domain";
import { createClientId } from "@/lib/client-id";
import { onStorageNamespaceChange } from "@/lib/user-scope";
import { teamGenerationCapabilities } from "@/services/api/team-member";
import { assertCanvasSaveOwner, captureCanvasSaveOwner } from "@/services/canvas-backend-save-owner";
import { persistCanvasDocument } from "@/services/local-workspace-repository";
import { teamCanvasGeneration } from "@/services/team-canvas-generation";
import { requireCurrentTeamCanvasSession } from "@/services/team-canvas-session";
import { useCanvasStore } from "@/stores/canvas/use-canvas-store";
import { CanvasNodeType, type CanvasConnection, type CanvasNodeData, type CanvasNodeMetadata, type StoryboardRow } from "@/types/canvas";
import { executeTeamStoryboardBatch, syncTeamGenerationCanvas } from "./team-canvas-generation-executor";

type BatchInput = Parameters<typeof executeTeamStoryboardBatch>[0];
type BatchPorts = Parameters<typeof executeTeamStoryboardBatch>[1];

type ActionBoardInput = Omit<BatchInput, "mode" | "prepareTargets"> & { scriptNodeId: string };

function actionBoardPrompt(row: StoryboardRow) {
    return [
        "生成一张电影动作拆分 12 宫格参考图，严格 3 列 4 行，12 个格子清晰分隔，保持同一角色、服装、场景和光线连续。",
        `镜头 ${row.shotNumber}：${row.plotDescription || row.videoMotionPrompt || "根据镜头剧情补全动作"}`,
        row.characters.length ? `角色：${row.characters.map((item) => item.characterName).join("、")}` : "",
        "按时间顺序展示动作起势、推进、转折、落点和结束姿态，不要添加文字、边框标题或额外画面。",
    ].filter(Boolean).join("\n");
}

function prepareActionBoards(scriptNodeId: string, nodes: CanvasNodeData[], connections: CanvasConnection[]) {
    if (new Set(nodes.map((node) => node.id)).size !== nodes.length) throw new Error("画布节点身份不唯一，请先核对画布");
    const script = nodes.find((node) => node.id === scriptNodeId && node.type === CanvasNodeType.Script);
    const rows = script?.metadata?.storyboard?.rows;
    if (!script || !Array.isArray(rows) || !rows.length) throw new Error("请先添加分镜镜头");
    if (rows.some((row) => !row || typeof row.id !== "string" || !row.id || !Number.isSafeInteger(row.shotNumber) || row.shotNumber < 1 || typeof row.plotDescription !== "string" || typeof row.videoMotionPrompt !== "string" || !Array.isArray(row.characters) || row.characters.some((character) => !character || typeof character.characterName !== "string")) || new Set(rows.map((row) => row.id)).size !== rows.length || new Set(rows.map((row) => row.shotNumber)).size !== rows.length) throw new Error("分镜镜头身份无效，请先核对");
    const byId = new Map(nodes.map((node) => [node.id, node]));
    const boards = nodes.filter((node) => node.type === CanvasNodeType.Image && node.metadata?.workflowKind === "action_board");
    const nextNodes = [...nodes];
    const nextConnections = [...connections];
    const targetIds: string[] = [];
    const imageSpec = NODE_DEFAULT_SIZE[CanvasNodeType.Image];
    const startX = script.position.x + script.width + 120;
    for (const row of rows) {
        const candidates = boards.filter((board) => connections.some((edge) => edge.fromNodeId === script.id && edge.fromHandleId === `row:${row.id}` && edge.toNodeId === board.id));
        if (candidates.length > 1) throw new Error("镜头关联了多个动作板，请先核对");
        const candidate = candidates[0];
        if (candidate) {
            const parents = connections.filter((edge) => edge.toNodeId === candidate.id && byId.get(edge.fromNodeId)?.type === CanvasNodeType.Script);
            if (parents.length !== 1 || parents[0].fromNodeId !== script.id || parents[0].fromHandleId !== `row:${row.id}`) throw new Error("动作板的分镜归属不明确，请先核对");
        } else if (boards.some((board) => board.metadata?.shotIndex === row.shotNumber && !connections.some((edge) => {
            const parent = byId.get(edge.fromNodeId);
            return edge.toNodeId === board.id && parent?.type === CanvasNodeType.Script && parent.metadata?.storyboard?.rows?.some((sourceRow) => edge.fromHandleId === `row:${sourceRow.id}`);
        }))) {
            throw new Error("已有动作板的分镜归属不明确，请先核对");
        }
        const metadata = candidate?.metadata;
        if (metadata?.content || metadata?.storageKey) continue;
        if (metadata?.taskId || metadata?.taskClientOperationId || metadata?.taskClientOperationInput || metadata?.taskClientOperationTerminal || metadata?.taskReceiptRecorded || metadata?.taskOutcome || metadata?.taskStatus || metadata?.generationSubmissionState || metadata?.retryOf || metadata?.attemptGroupId || metadata?.status === "loading" || metadata?.status === "error") throw new Error("动作板已有未决任务，请先核对原操作");
        const prompt = actionBoardPrompt(row);
        if (candidate) {
            const updated: CanvasNodeMetadata & { teamGenerationPromptInput?: string; teamGenerationCompiledPrompt?: string } = { ...metadata, prompt, composerContent: prompt, count: 1, workflowKind: "action_board", workflowTitle: `镜头 ${row.shotNumber} 动作板`, shotIndex: row.shotNumber, actionBoardRows: 4, actionBoardColumns: 3 };
            delete updated.teamGenerationPromptInput;
            delete updated.teamGenerationCompiledPrompt;
            nextNodes[nextNodes.findIndex((node) => node.id === candidate.id)] = { ...candidate, title: `镜头 ${row.shotNumber} · 动作板`, metadata: updated };
            targetIds.push(candidate.id);
        } else {
            const node = createCanvasNode(CanvasNodeType.Image, { x: startX + imageSpec.width / 2, y: script.position.y + targetIds.length * (imageSpec.height + 36) + imageSpec.height / 2 }, { prompt, composerContent: prompt, count: 1, workflowKind: "action_board", workflowTitle: `镜头 ${row.shotNumber} 动作板`, shotIndex: row.shotNumber, actionBoardRows: 4, actionBoardColumns: 3, status: "idle" });
            node.id = createClientId();
            node.title = `镜头 ${row.shotNumber} · 动作板`;
            if (byId.has(node.id) || targetIds.includes(node.id)) throw new Error("动作板身份冲突，请重试");
            nextNodes.push(node);
            nextConnections.push({ id: createClientId(), fromNodeId: script.id, toNodeId: node.id, fromHandleId: `row:${row.id}` });
            targetIds.push(node.id);
        }
    }
    if (!targetIds.length) throw new Error("动作拆分板已存在");
    if (targetIds.length > 24) throw new Error("团队动作拆分一次最多生成 24 个镜头");
    return { nodes: nextNodes, connections: nextConnections, targetIds };
}

export async function executeTeamActionBoards(input: ActionBoardInput, ports?: BatchPorts) {
    if (!input.session.auth.member.active || input.session.auth.member.role === "viewer") throw new Error("当前成员没有生成权限");
    const owner = captureCanvasSaveOwner();
    const assertOwner = () => {
        input.signal.throwIfAborted();
        requireCurrentTeamCanvasSession(input.session);
        if (owner.team !== input.session) throw new Error("团队已切换，请重新打开画布");
        assertCanvasSaveOwner(owner, input.session.canvasId);
    };
    assertOwner();
    const snapshot = JSON.stringify([input.nodesRef.current, input.connectionsRef.current]);
    const namespace = new AbortController();
    const unsubscribe = onStorageNamespaceChange(() => namespace.abort());
    const signal = AbortSignal.any([input.signal, namespace.signal]);
    const actual = ports || { generate: teamCanvasGeneration.generateBatch, capabilities: teamGenerationCapabilities, persist: persistCanvasDocument, project: (id: string) => useCanvasStore.getState().openProject(id), sync: syncTeamGenerationCanvas };
    try {
        return await executeTeamStoryboardBatch({
            ...input,
            mode: "image",
            signal,
            confirm: async (quote) => {
                assertOwner();
                const confirmed = await input.confirm(quote);
                assertOwner();
                return confirmed;
            },
            prepareTargets: () => {
                signal.throwIfAborted();
                assertOwner();
                if (snapshot !== JSON.stringify([input.nodesRef.current, input.connectionsRef.current])) throw new Error("画布已变化，请重新选择镜头");
                const prepared = prepareActionBoards(input.scriptNodeId, input.nodesRef.current, input.connectionsRef.current);
                input.nodesRef.current = prepared.nodes;
                input.connectionsRef.current = prepared.connections;
                input.setNodes(prepared.nodes);
                input.setConnections(prepared.connections);
                return prepared.targetIds;
            },
        }, {
            ...actual,
            persist: async (id, patch) => { assertOwner(); await actual.persist(id, patch); assertOwner(); },
            sync: async (session, charges) => { assertOwner(); await actual.sync(session, charges, assertOwner); assertOwner(); },
        });
    } finally {
        unsubscribe();
    }
}
