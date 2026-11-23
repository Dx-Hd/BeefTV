import { expect, test } from "bun:test";
import { createCanvasNode, createStoryboardRow } from "../src/lib/canvas/canvas-project-domain";
import { getActiveUserScope, setActiveUserScope } from "../src/lib/user-scope";
import { executeTeamActionBoards } from "../src/pages/canvas/team-canvas-action-boards";
import { apiClient } from "../src/services/api/request";
import type { TeamCanvas, TeamGenerationBatchRequest, TeamGenerationCharge, TeamGenerationQuote } from "../src/services/api/team-member";
import { createTeamCanvasGenerationCoordinator, teamCanvasIntentKey, type TeamCanvasGenerationPorts } from "../src/services/team-canvas-generation";
import { loadTeamCanvasCatalog, teamCanvasCatalog } from "../src/services/team-canvas-models";
import { endTeamCanvasSession, startTeamCanvasSession } from "../src/services/team-canvas-session";
import { teamCanvasModelConfig } from "../src/stores/use-config-store";
import { CanvasNodeType, type CanvasConnection, type CanvasNodeData } from "../src/types/canvas";

async function fixture(work: (fixture: any) => Promise<void>, role: "editor" | "viewer" = "editor") {
    const previous = apiClient.defaults.adapter;
    const requests: string[] = [];
    apiClient.defaults.adapter = async (request) => {
        const path = request.url || "";
        requests.push(path);
        if (!path.startsWith("/team/") || request.headers?.get("Authorization") !== "Bearer fixture") throw new Error("unexpected personal request");
        let data: unknown;
        if (path === "/team/models") data = { models: [{ modelKey: "fixture::image", displayName: "Image", capability: "image", protocol: "openai" }] };
        else if (path === "/team/image-point-rates") data = [{ modelKey: "fixture::image", size: "1024x1024", quality: "standard", pointsPerImage: 8, allowReferenceImage: true }];
        else if (path === "/team/point-rates" || path === "/team/audio-point-rates") data = [];
        else throw new Error(`unexpected route: ${path}`);
        return { config: request, data: { code: 0, data }, headers: {}, status: 200, statusText: "OK" };
    };
    const auth = { session: "fixture", member: { id: "member", teamId: "team", active: true, role } } as any;
    const previousScope = getActiveUserScope();
    const session = startTeamCanvasSession(auth, "canvas");
    setActiveUserScope(session.scope, { persist: false });
    try {
        await loadTeamCanvasCatalog(session);
        const config = teamCanvasModelConfig(teamCanvasCatalog(session));
        const script = createCanvasNode(CanvasNodeType.Script, { x: 0, y: 0 }, { storyboard: { rows: [createStoryboardRow(1, { id: "row-a", plotDescription: "红色小船" }), createStoryboardRow(2, { id: "row-b", plotDescription: "蓝色天空" })], visibleColumns: ["shotNumber"], referenceNodeIds: [] } });
        script.id = "script";
        const nodesRef: { current: CanvasNodeData[] } = { current: [script] };
        const connectionsRef: { current: CanvasConnection[] } = { current: [] };
        let server = { id: "canvas", revision: 2, nodes: nodesRef.current, connections: connectionsRef.current };
        const memory = new Map<string, unknown>();
        const events: string[] = [];
        const operations = new Map<string, { charges: TeamGenerationCharge[]; points: number }>();
        let lost = false;
        let confirms = 0;
        let confirmsValue = true;
        let cost = 0;
        let sequence = 0;
        let capabilityHook = async () => {};
        let persistHook = async () => {};
        let confirmHook = async () => {};
        let syncHook = async () => {};
        const deps: TeamCanvasGenerationPorts = {
            read: async (key) => memory.get(key), write: async (key, value) => { events.push("write"); memory.set(key, structuredClone(value)); }, remove: async (key) => { events.push("remove"); memory.delete(key); }, check: () => {}, createId: () => `operation-${++sequence}`,
            quote: async () => { throw new Error("unexpected personal or single quote"); }, submit: async () => { throw new Error("unexpected personal or single submit"); },
            quoteBatch: async (_token, canvasId, items) => {
                events.push("quote");
                const details = items.map((item) => {
                    const node = server.nodes.find((value) => value.id === item.nodeId)!;
                    const references = server.connections.filter((edge) => edge.toNodeId === node.id).map((edge) => server.nodes.find((value) => value.id === edge.fromNodeId)).filter((value) => value && ["image", "video", "audio"].includes(value.type)).map((value) => value!.id);
                    const points = references.length ? 12 : 8;
                    const quote = { canvasId, nodeId: node.id, canvasRevision: server.revision, configRevision: 4, referenceNodeIds: references, pricing: { rateRevision: 5, modelKey: node.metadata!.model!, kind: "image", referenceImages: references.length, points } } as TeamGenerationQuote;
                    return { count: 1, quote };
                });
                return { canvasId, canvasRevision: server.revision, totalTasks: items.length, totalPoints: details.reduce((sum, item) => sum + item.quote.pricing.points, 0), items: details };
            },
            submitBatch: async (_token, request: TeamGenerationBatchRequest) => {
                events.push(`submit:${request.operationId}`);
                let result = operations.get(request.operationId);
                const replayed = Boolean(result);
                if (!result) {
                    if (request.canvasRevision !== server.revision) throw new Error("canvas conflict");
                    const charges = request.items.map((item, index) => {
                        const refs = server.connections.filter((edge) => edge.toNodeId === item.nodeId).some((edge) => server.nodes.find((node) => node.id === edge.fromNodeId)?.type === "image");
                        return { id: `charge-${index}`, teamId: "team", memberId: "member", canvasId: "canvas", nodeId: item.nodeId, taskId: `task-${index}`, status: "reserved" as const, kind: "image", modelKey: "fixture::image", points: refs ? 12 : 8 };
                    });
                    result = { charges, points: charges.reduce((sum, charge) => sum + charge.points, 0) };
                    operations.set(request.operationId, result);
                    cost += result.points;
                    server = { ...server, revision: server.revision + 1, nodes: server.nodes.map((node) => { const charge = charges.find((item) => item.nodeId === node.id); return charge ? { ...node, metadata: { ...node.metadata, taskId: charge.taskId, taskStatus: "queued", status: "loading" as const } } : node; }) };
                }
                if (lost) { lost = false; throw new Error("lost response"); }
                return { ...result, replayed };
            },
            canvas: async () => server as TeamCanvas,
        };
        const coordinator = createTeamCanvasGenerationCoordinator(deps);
        const input = { session, scriptNodeId: "script", config, nodesRef, connectionsRef, setNodes: () => {}, setConnections: () => {}, signal: new AbortController().signal, confirm: async () => { confirms++; await confirmHook(); return confirmsValue; } };
        const executionPorts = { generate: coordinator.generateBatch, capabilities: async () => { await capabilityHook(); return { batch: true }; }, persist: async (_id: string, patch: any) => { events.push("persist"); await persistHook(); server = { ...server, ...structuredClone(patch), revision: server.revision + 1 }; }, project: () => server, sync: async (_session: unknown, _charges: unknown, assertCurrent?: () => void) => { events.push("sync"); await syncHook(); assertCurrent?.(); nodesRef.current = server.nodes; connectionsRef.current = server.connections; } };
        await work({ session, auth, input, executionPorts, nodesRef, connectionsRef, memory, operations, events, requests, server: () => server, cost: () => cost, confirms: () => confirms, cancel: () => { confirmsValue = false; }, accept: () => { confirmsValue = true; }, lose: () => { lost = true; }, onCapabilities: (fn: () => Promise<void>) => { capabilityHook = fn; }, onPersist: (fn: () => Promise<void>) => { persistHook = fn; }, onConfirm: (fn: () => Promise<void>) => { confirmHook = fn; }, onSync: (fn: () => Promise<void>) => { syncHook = fn; } });
    } finally {
        endTeamCanvasSession(session);
        setActiveUserScope(previousScope, { persist: false });
        apiClient.defaults.adapter = previous;
    }
}

test("动作板按镜头创建并在取消后复用草稿，报价确认才提交", async () => fixture(async (f) => {
    f.cancel();
    expect(await executeTeamActionBoards(f.input, f.executionPorts)).toEqual({ recovered: false, submitted: false });
    const boards = f.nodesRef.current.filter((node: CanvasNodeData) => node.metadata?.workflowKind === "action_board");
    expect(boards).toHaveLength(2);
    expect(boards.map((node: CanvasNodeData) => node.metadata?.shotIndex)).toEqual([1, 2]);
    for (const [index, board] of boards.entries()) {
        expect(board.metadata).toMatchObject({ actionBoardRows: 4, actionBoardColumns: 3, count: 1, model: "fixture::image" });
        expect(board.metadata.prompt).toContain("严格 3 列 4 行");
        expect(board.metadata.prompt).toContain(index === 0 ? "红色小船" : "蓝色天空");
        expect(f.connectionsRef.current.some((edge: CanvasConnection) => edge.fromNodeId === "script" && edge.fromHandleId === `row:row-${index ? "b" : "a"}` && edge.toNodeId === board.id)).toBe(true);
    }
    expect(f.operations.size).toBe(0);
    expect(f.memory.size).toBe(0);
    f.accept();
    expect(await executeTeamActionBoards(f.input, f.executionPorts)).toEqual({ recovered: false, submitted: true });
    expect(f.server().nodes.filter((node: CanvasNodeData) => node.metadata?.workflowKind === "action_board").map((node: CanvasNodeData) => node.id)).toEqual(boards.map((node: CanvasNodeData) => node.id));
    expect(f.cost()).toBe(16);
    expect(f.confirms()).toBe(2);
    expect(f.requests.every((path: string) => path.startsWith("/team/"))).toBe(true);
}));

test("丢失批量回执只恢复原操作，不新建节点或重复扣费", async () => fixture(async (f) => {
    f.lose();
    await expect(executeTeamActionBoards(f.input, f.executionPorts)).rejects.toThrow("尚未确认");
    const ids = f.nodesRef.current.filter((node: CanvasNodeData) => node.metadata?.workflowKind === "action_board").map((node: CanvasNodeData) => node.id);
    expect(f.memory.get(teamCanvasIntentKey(f.session))).toMatchObject({ kind: "batch", request: { operationId: "operation-1" } });
    expect(await executeTeamActionBoards(f.input, f.executionPorts)).toEqual({ recovered: true, submitted: false });
    expect(f.events.filter((event: string) => event.startsWith("submit:"))).toEqual(["submit:operation-1", "submit:operation-1"]);
    expect(f.operations.size).toBe(1);
    expect(f.cost()).toBe(16);
    expect(f.server().nodes.filter((node: CanvasNodeData) => node.metadata?.workflowKind === "action_board").map((node: CanvasNodeData) => node.id)).toEqual(ids);
    await expect(executeTeamActionBoards(f.input, f.executionPorts)).rejects.toThrow("未决任务");
    expect(f.cost()).toBe(16);
}));

test("回执同步时切换作用域保留原操作，切回后只恢复一次", async () => fixture(async (f) => {
    f.onSync(async () => { setActiveUserScope("other-team", { persist: false }); });
    await expect(executeTeamActionBoards(f.input, f.executionPorts)).rejects.toThrow("尚未确认");
    expect(f.memory.get(teamCanvasIntentKey(f.session))).toMatchObject({ kind: "batch", request: { operationId: "operation-1" } });
    expect(f.nodesRef.current.filter((node: CanvasNodeData) => node.metadata?.taskId)).toHaveLength(0);
    expect(f.operations.size).toBe(1);
    setActiveUserScope(f.session.scope, { persist: false });
    f.onSync(async () => {});
    expect(await executeTeamActionBoards(f.input, f.executionPorts)).toEqual({ recovered: true, submitted: false });
    expect(f.events.filter((event: string) => event.startsWith("submit:"))).toEqual(["submit:operation-1", "submit:operation-1"]);
    expect(f.cost()).toBe(16);
}));

test("动作板引用按已保存画布报价，确认后画布变化不得提交", async () => fixture(async (f) => {
    f.cancel();
    await executeTeamActionBoards(f.input, f.executionPorts);
    const board = f.nodesRef.current.find((node: CanvasNodeData) => node.metadata?.shotIndex === 1);
    const image = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { storageKey: "resource:reference", content: "fixture", status: "success" });
    image.id = "reference";
    f.nodesRef.current = [...f.nodesRef.current, image];
    f.connectionsRef.current = [...f.connectionsRef.current, { id: "reference-edge", fromNodeId: image.id, toNodeId: board.id }];
    f.accept();
    f.onConfirm(async () => { f.nodesRef.current = [...f.nodesRef.current]; f.nodesRef.current[0] = { ...f.nodesRef.current[0], title: "changed" }; });
    await expect(executeTeamActionBoards(f.input, f.executionPorts)).rejects.toThrow("画布已变化");
    expect(f.operations.size).toBe(0);
    f.onConfirm(async () => {});
    expect((await executeTeamActionBoards(f.input, f.executionPorts)).submitted).toBe(true);
    expect(f.cost()).toBe(20);
    expect(f.server().connections.some((edge: CanvasConnection) => edge.fromNodeId === "reference" && edge.toNodeId === board.id)).toBe(true);
}));

test("已有结果跳过，未决或分镜归属不明的动作板阻断", async () => fixture(async (f) => {
    f.cancel();
    await executeTeamActionBoards(f.input, f.executionPorts);
    const boards = f.nodesRef.current.filter((node: CanvasNodeData) => node.metadata?.workflowKind === "action_board");
    boards[0].metadata.content = "ready";
    boards[1].metadata.taskId = "unknown-task";
    await expect(executeTeamActionBoards(f.input, f.executionPorts)).rejects.toThrow("未决任务");
    expect(f.operations.size).toBe(0);
    delete boards[1].metadata.taskId;
    boards[1].metadata.taskClientOperationInput = "unconfirmed";
    await expect(executeTeamActionBoards(f.input, f.executionPorts)).rejects.toThrow("未决任务");
    delete boards[1].metadata.taskClientOperationInput;
    expect((await executeTeamActionBoards(f.input, f.executionPorts)).submitted).toBe(false);
    expect(f.server().nodes.find((node: CanvasNodeData) => node.id === boards[0].id).metadata.content).toBe("ready");
    f.connectionsRef.current = f.connectionsRef.current.filter((edge: CanvasConnection) => edge.toNodeId !== boards[1].id);
    await expect(executeTeamActionBoards(f.input, f.executionPorts)).rejects.toThrow("归属不明确");
    f.connectionsRef.current.push({ id: "stale-edge", fromNodeId: "script", fromHandleId: "row:deleted", toNodeId: boards[1].id });
    await expect(executeTeamActionBoards(f.input, f.executionPorts)).rejects.toThrow("归属不明确");
    expect(f.operations.size).toBe(0);
}));

test("不同分镜脚本的相同镜号不混用动作板", async () => fixture(async (f) => {
    const other = createCanvasNode(CanvasNodeType.Script, { x: 0, y: 0 }, { storyboard: { rows: [createStoryboardRow(1, { id: "other-row" })], visibleColumns: ["shotNumber"], referenceNodeIds: [] } });
    other.id = "other-script";
    const board = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { workflowKind: "action_board", shotIndex: 1, content: "other" });
    board.id = "other-board";
    f.nodesRef.current.push(other, board);
    f.connectionsRef.current.push({ id: "other-edge", fromNodeId: other.id, fromHandleId: "row:other-row", toNodeId: board.id });
    f.cancel();
    await executeTeamActionBoards(f.input, f.executionPorts);
    expect(f.nodesRef.current.filter((node: CanvasNodeData) => node.metadata?.workflowKind === "action_board")).toHaveLength(3);
    expect(f.nodesRef.current.find((node: CanvasNodeData) => node.id === "other-board")?.metadata?.content).toBe("other");
}));

test("查看成员和会话切换不能提交或改变新作用域", async () => {
    await fixture(async (f) => {
        await expect(executeTeamActionBoards(f.input, f.executionPorts)).rejects.toThrow("没有生成权限");
        expect(f.events).toEqual([]);
        expect(f.nodesRef.current).toHaveLength(1);
    }, "viewer");
    await fixture(async (f) => {
        f.onCapabilities(async () => { endTeamCanvasSession(f.session); });
        await expect(executeTeamActionBoards(f.input, f.executionPorts)).rejects.toThrow("团队已切换");
        expect(f.events).toEqual([]);
        expect(f.nodesRef.current).toHaveLength(1);
    });
    await fixture(async (f) => {
        f.onPersist(async () => { endTeamCanvasSession(f.session); });
        await expect(executeTeamActionBoards(f.input, f.executionPorts)).rejects.toThrow("团队已切换");
        expect(f.events).toEqual(["persist"]);
        expect(f.operations.size).toBe(0);
    });
    await fixture(async (f) => {
        f.onCapabilities(async () => { f.nodesRef.current = f.nodesRef.current.map((node: CanvasNodeData) => ({ ...node, title: "另一个编辑" })); });
        await expect(executeTeamActionBoards(f.input, f.executionPorts)).rejects.toThrow("画布已变化");
        expect(f.events).toEqual([]);
        expect(f.nodesRef.current).toHaveLength(1);
    });
    await fixture(async (f) => {
        f.onCapabilities(async () => { setActiveUserScope("other-team", { persist: false }); });
        await expect(executeTeamActionBoards(f.input, f.executionPorts)).rejects.toThrow();
        expect(f.events).toEqual([]);
        expect(f.nodesRef.current).toHaveLength(1);
    });
    await fixture(async (f) => {
        f.onConfirm(async () => { setActiveUserScope("other-team", { persist: false }); });
        await expect(executeTeamActionBoards(f.input, f.executionPorts)).rejects.toThrow();
        expect(f.operations.size).toBe(0);
    });
    await fixture(async (f) => {
        f.onPersist(async () => { setActiveUserScope("other-team", { persist: false }); });
        await expect(executeTeamActionBoards(f.input, f.executionPorts)).rejects.toThrow();
        expect(f.events).toEqual(["persist"]);
        expect(f.operations.size).toBe(0);
    });
});
