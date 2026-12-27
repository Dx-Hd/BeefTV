import { expect, test } from "bun:test";
import { createCanvasNode } from "../src/lib/canvas/canvas-project-domain";
import { executeTeamStoryboardBatch } from "../src/pages/canvas/team-canvas-generation-executor";
import { assertTeamStoryboardTargetsReady } from "../src/pages/canvas/use-canvas-storyboard";
import { prepareTeamBatchTableTargets } from "../src/pages/canvas/use-canvas-batch-table";
import { apiClient } from "../src/services/api/request";
import type { TeamCanvas, TeamGenerationBatchRequest, TeamGenerationCharge, TeamGenerationQuote } from "../src/services/api/team-member";
import { createTeamCanvasGenerationCoordinator, teamCanvasIntentKey, type TeamCanvasGenerationPorts } from "../src/services/team-canvas-generation";
import { loadTeamCanvasCatalog, teamCanvasCatalog } from "../src/services/team-canvas-models";
import { endTeamCanvasSession, startTeamCanvasSession } from "../src/services/team-canvas-session";
import { teamCanvasModelConfig } from "../src/stores/use-config-store";
import { CanvasNodeType, type CanvasConnection, type CanvasNodeData, type StoryboardRow } from "../src/types/canvas";

const auth = { session: "fixture", member: { id: "member", teamId: "team", active: true, role: "editor" } } as any;

async function fixture(work: (f: any) => Promise<void>) {
    const previous = apiClient.defaults.adapter;
    const requests: string[] = [];
    const statusCalls: string[][] = [];
    const statuses = new Map<string, any>();
    const asset = { id: "picture", kind: "image", title: "团队参考图", teamRevision: "a".repeat(64), data: { storageKey: "resource:picture", mimeType: "image/png" } };
    const textAsset = { id: "words", kind: "text", title: "文字", teamRevision: "b".repeat(64), data: { content: "红色小船" } };
    apiClient.defaults.adapter = async (request) => {
        const path = request.url || "";
        requests.push(path);
        if (!path.startsWith("/team/") || request.headers?.get("Authorization") !== "Bearer fixture") throw new Error("unexpected personal request");
        let data: unknown;
        if (path === "/team/models") data = { models: [{ modelKey: "fixture::image", displayName: "Image", capability: "image", protocol: "openai" }, { modelKey: "fixture::video", displayName: "Video", capability: "video", protocol: "openai" }] };
        else if (path === "/team/image-point-rates") data = [{ modelKey: "fixture::image", size: "1024x1024", quality: "standard", pointsPerImage: 8, allowReferenceImage: true }];
        else if (path === "/team/point-rates") data = [{ modelKey: "fixture::video", resolution: "720p", pointsPerSecond: 2, allowPortrait: true, allowGenerateAudio: false }];
        else if (path === "/team/audio-point-rates") data = [];
        else if (path === "/team/assets/picture") data = asset;
        else if (path === "/team/assets/words") data = textAsset;
        else if (path === "/team/generation/batch/status") {
            const { canvasId, taskIds } = JSON.parse(request.data) as { canvasId: string; taskIds: string[] };
            expect(request.method).toBe("post");
            expect(canvasId).toBe("canvas");
            statusCalls.push(taskIds);
            const items = taskIds.flatMap(id => {
                const status = statuses.get(id);
                if (!status) return [];
                const active = ["running", "fetching", "retrievable"].includes(status.outcome?.phase);
                return [{ ...status, active, pollAfterMs: active ? 2500 : 0 }];
            });
            data = { canvasId, canvasRevision: 8, items };
        }
        else if (path === "/team/resources/picture") data = { id: "picture", kind: "image", status: "ready", mimeType: "image/png", size: 100, width: 100, height: 100 };
        else throw new Error(`unexpected route: ${path}`);
        return { config: request, data: { code: 0, data }, headers: {}, status: 200, statusText: "OK" };
    };
    const team = startTeamCanvasSession(auth, "canvas");
    try {
        await loadTeamCanvasCatalog(team);
        const config = teamCanvasModelConfig(teamCanvasCatalog(team));
        const script = createCanvasNode(CanvasNodeType.Script, { x: 0, y: 0 });
        script.id = "script";
        const first = createCanvasNode(CanvasNodeType.Image, { x: 400, y: 0 }, { model: "fixture::image", prompt: "画面 @[asset:picture] @[asset:words]", composerContent: "画面 @[asset:picture] @[asset:words]" });
        first.id = "image-a";
        const second = createCanvasNode(CanvasNodeType.Image, { x: 400, y: 300 }, { model: "fixture::image", prompt: "第二个镜头", composerContent: "第二个镜头" });
        second.id = "image-b";
        const nodesRef = { current: [script, first, second] };
        const connectionsRef: { current: CanvasConnection[] } = { current: [{ id: "row-a", fromNodeId: "script", toNodeId: "image-a", fromHandleId: "row:a", relation: "storyboard-output", storyboardRowId: "a" }, { id: "row-b", fromNodeId: "script", toNodeId: "image-b", fromHandleId: "row:b", relation: "storyboard-output", storyboardRowId: "b" }] };
        let server = { id: "canvas", revision: 2, nodes: nodesRef.current, connections: connectionsRef.current };
        const memory = new Map<string, unknown>();
        const events: string[] = [];
        const operations = new Map<string, { charges: TeamGenerationCharge[]; points: number }>();
        let lose = false;
        let wrongQuote = false;
        let wrongReceipt = false;
        let created = 0;
        const ports: TeamCanvasGenerationPorts = {
            read: async (key) => memory.get(key), write: async (key, value) => { events.push("write"); memory.set(key, structuredClone(value)); }, remove: async (key) => { events.push("remove"); memory.delete(key); }, check: () => {}, createId: () => `batch-operation-${++created}`,
            quote: async () => { throw new Error("unexpected single quote"); }, submit: async () => { throw new Error("unexpected single submit"); },
            quoteBatch: async (_token, canvasId, items) => {
                events.push("quote");
                const quotes = items.map((item, index) => {
                    const node = server.nodes.find((value) => value.id === item.nodeId)!;
                    const refs = server.connections.filter((edge) => edge.toNodeId === item.nodeId).map((edge) => server.nodes.find((value) => value.id === edge.fromNodeId)).filter((value) => value && ["image", "video", "audio"].includes(value.type)).map((value) => value!.id);
                    const kind = node.type as "image" | "video";
                    const quote = { canvasId, nodeId: item.nodeId, canvasRevision: server.revision, configRevision: 4, referenceNodeIds: wrongQuote ? ["wrong"] : refs, pricing: { rateRevision: 5, modelKey: node.metadata!.model!, kind, resolution: "720p", durationMs: 0, points: index === 0 ? 8 : 12, pointsPerSecond: 0, ...(kind === "video" ? { generateAudio: false } : {}) } } as TeamGenerationQuote;
                    return { count: 1, quote };
                });
                return { canvasId, canvasRevision: server.revision, totalTasks: items.length, totalPoints: quotes.reduce((sum, item) => sum + item.quote.pricing.points, 0), items: quotes };
            },
            submitBatch: async (_token, request: TeamGenerationBatchRequest) => {
                events.push(`submit:${request.operationId}`);
                let receipt = operations.get(request.operationId);
                const replayed = Boolean(receipt);
                if (!receipt) {
                    const charges = request.items.map((item, index) => { const source = server.nodes.find((node) => node.id === item.nodeId)!; return { id: `charge-${index}`, teamId: "team", memberId: "member", canvasId: "canvas", nodeId: item.nodeId, taskId: `task-${index}`, status: "reserved" as const, kind: source.type, modelKey: source.metadata!.model!, points: index === 0 ? 8 : 12 }; });
                    receipt = { charges, points: 20 };
                    operations.set(request.operationId, receipt);
                    server = { ...server, revision: server.revision + 1, nodes: server.nodes.map((node) => { const charge = charges.find((item) => item.nodeId === node.id); return charge ? { ...node, metadata: { ...node.metadata, taskId: charge.taskId, status: "loading" as const } } : node; }) };
                }
                if (lose) { lose = false; throw new Error("lost receipt after admission"); }
                return { ...receipt, charges: wrongReceipt ? receipt.charges.map((charge, index) => ({ ...charge, points: index === 0 ? 9 : 11 })) : receipt.charges, replayed };
            },
            canvas: async () => server as TeamCanvas,
        };
        const coordinator = createTeamCanvasGenerationCoordinator(ports);
        let confirms = 0;
        const input = { session: team, mode: "image" as const, config, nodesRef, connectionsRef, setNodes: () => {}, setConnections: () => {}, prepareTargets: () => ["image-a", "image-b"], signal: new AbortController().signal,
            confirm: async (quote: any) => { confirms++; expect(quote.totalPoints).toBe(20); return true; } };
        const executionPorts = { generate: coordinator.generateBatch, capabilities: async () => ({ batch: true }), persist: async (_id: string, patch: any) => { events.push("persist"); server = { ...server, ...structuredClone(patch), revision: server.revision + 1 }; }, project: () => server, sync: async () => { events.push("sync"); } };
        await work({ team, config, nodesRef, connectionsRef, asset, textAsset, requests, statusCalls, statuses, memory, events, operations, ports, coordinator, input, executionPorts, server: () => server, confirms: () => confirms, lose: () => { lose = true; }, breakQuote: () => { wrongQuote = true; }, breakReceipt: () => { wrongReceipt = true; } });
    } finally {
        endTeamCanvasSession(team);
        apiClient.defaults.adapter = previous;
    }
}

test("分镜批量在同一画布版本展开团队素材，核对报价并只确认一次", async () => fixture(async (f) => {
    expect(await executeTeamStoryboardBatch(f.input, f.executionPorts)).toEqual({ recovered: false, submitted: true });
    expect(f.events).toEqual(["persist", "quote", "write", "submit:batch-operation-1", "sync", "remove"]);
    expect(f.confirms()).toBe(1);
    expect(f.operations.size).toBe(1);
    const canvas = f.server();
    expect(canvas.nodes.filter((node: CanvasNodeData) => node.id === "image-a")).toHaveLength(1);
    expect(canvas.nodes.find((node: CanvasNodeData) => node.id === "image-a").metadata.composerContent).toContain("红色小船");
    expect(canvas.nodes.find((node: CanvasNodeData) => node.id === "image-a").metadata.teamGenerationPromptInput).toBe("画面 @[asset:picture] @[asset:words]");
    expect(canvas.connections.some((edge: CanvasConnection) => edge.fromNodeId === "script" && edge.toNodeId === "image-a")).toBe(true);
    const imageAsset = canvas.nodes.find((node: CanvasNodeData) => (node.metadata as any)?.teamGenerationAssetId === "picture");
    expect(canvas.connections.some((edge: CanvasConnection) => edge.fromNodeId === imageAsset.id && edge.toNodeId === "image-a")).toBe(true);
    expect(f.requests.every((path: string) => path.startsWith("/team/"))).toBe(true);
}));

test("取消后重试复用目标和素材引用，不创建意图或多余连线", async () => fixture(async (f) => {
    f.input.confirm = async () => false;
    expect(await executeTeamStoryboardBatch(f.input, f.executionPorts)).toEqual({ recovered: false, submitted: false });
    const first = f.nodesRef.current.find((node: CanvasNodeData) => node.id === "image-a").metadata.composerContent;
    const edges = f.connectionsRef.current.filter((edge: CanvasConnection) => edge.toNodeId === "image-a").length;
    f.input.confirm = async () => true;
    expect(await executeTeamStoryboardBatch(f.input, f.executionPorts)).toEqual({ recovered: false, submitted: true });
    expect(f.nodesRef.current.find((node: CanvasNodeData) => node.id === "image-a").metadata.composerContent).toBe(first);
    expect(f.connectionsRef.current.filter((edge: CanvasConnection) => edge.toNodeId === "image-a")).toHaveLength(edges);
    expect(f.operations.size).toBe(1);
}));

test("确认期间素材变化、错误报价和未知回执均不会重复购买", async () => fixture(async (f) => {
    f.input.confirm = async () => { f.textAsset.teamRevision = "c".repeat(64); f.textAsset.data.content = "蓝色小船"; return true; };
    await expect(executeTeamStoryboardBatch(f.input, f.executionPorts)).rejects.toThrow("素材已变化");
    expect(f.memory.size).toBe(0);
    expect(f.operations.size).toBe(0);
    f.input.confirm = async () => true;
    f.lose();
    await expect(executeTeamStoryboardBatch(f.input, f.executionPorts)).rejects.toThrow("尚未确认");
    expect(f.memory.get(teamCanvasIntentKey(f.team))).toMatchObject({ kind: "batch", request: { operationId: "batch-operation-1" } });
    expect(await executeTeamStoryboardBatch(f.input, f.executionPorts)).toEqual({ recovered: true, submitted: false });
    expect(f.events.filter((event: string) => event.startsWith("submit:"))).toEqual(["submit:batch-operation-1", "submit:batch-operation-1"]);
    expect(f.operations.size).toBe(1);
}));

test("报价引用不一致或回执各项积分不一致时保留安全边界", async () => {
    await fixture(async (f) => {
        f.breakQuote();
        await expect(executeTeamStoryboardBatch(f.input, f.executionPorts)).rejects.toThrow("参考素材");
        expect(f.operations.size).toBe(0);
    });
    await fixture(async (f) => {
        f.breakReceipt();
        await expect(executeTeamStoryboardBatch(f.input, f.executionPorts)).rejects.toThrow("尚未确认");
        expect(f.memory.has(teamCanvasIntentKey(f.team))).toBe(true);
        expect(f.operations.size).toBe(1);
    });
});

test("直接分镜视频以团队参数统一报价，首帧模式明确阻断", async () => {
    await fixture(async (f) => {
        f.input.mode = "video";
        f.nodesRef.current = f.nodesRef.current.map((node: CanvasNodeData) => node.id.startsWith("image-") ? { ...node, type: CanvasNodeType.Video, metadata: { model: "fixture::video", prompt: node.id, composerContent: node.id, videoEditOperation: "text_to_video", seconds: "6" } } : node);
        expect(await executeTeamStoryboardBatch(f.input, f.executionPorts)).toEqual({ recovered: false, submitted: true });
        expect(f.server().nodes.filter((node: CanvasNodeData) => node.type === CanvasNodeType.Video).every((node: CanvasNodeData) => !node.metadata?.videoEditOperation && node.metadata?.generateAudio === "false")).toBe(true);
    });
    await fixture(async (f) => {
        f.input.mode = "video";
        f.nodesRef.current = f.nodesRef.current.map((node: CanvasNodeData) => node.id.startsWith("image-") ? { ...node, type: CanvasNodeType.Video, metadata: { model: "fixture::video", prompt: node.id, videoEditOperation: "image_to_video", videoStartFrameNodeId: "frame" } } : node);
        await expect(executeTeamStoryboardBatch(f.input, f.executionPorts)).rejects.toThrow("首帧");
        expect(f.events).not.toContain("persist");
    });
});

function setupBatchTable(f: any) {
    const image = (id: string) => { const node = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { content: `data:image/png;base64,${id}`, storageKey: `resource:${id}`, status: "success" }); node.id = id; return node; };
    const table = createCanvasNode(CanvasNodeType.BatchTable, { x: 0, y: 0 }, { batchTable: { operation: "try_on", concurrency: 5, rows: [
        { id: "row-a", enabled: true, inputNodeIds: ["person-a", "garment"], prompt: "为@参考图1换上@参考图2" },
        { id: "row-b", enabled: true, inputNodeIds: ["person-b", "garment"], prompt: "保留人物并替换服装" },
    ] } });
    table.id = "table";
    f.nodesRef.current = [table, image("person-a"), image("person-b"), image("garment")];
    f.connectionsRef.current = [];
    f.input.prepareTargets = async () => {
        const prepared = await prepareTeamBatchTableTargets({ session: f.team, nodeId: "table", imageModel: "fixture::image", nodesRef: f.nodesRef, connectionsRef: f.connectionsRef, signal: f.input.signal });
        f.nodesRef.current = prepared.nodes; f.connectionsRef.current = prepared.connections;
        return prepared.targetIds;
    };
}

test("团队批量创作表保持行关联和参考顺序，取消复用并重放原操作", async () => fixture(async (f) => {
    setupBatchTable(f);
    f.input.confirm = async () => false;
    expect((await executeTeamStoryboardBatch(f.input, f.executionPorts)).submitted).toBe(false);
    const rows = f.nodesRef.current.find((node: CanvasNodeData) => node.id === "table").metadata.batchTable.rows;
    const ids = rows.map((row: any) => row.outputNodeId);
    expect(ids).toHaveLength(2);
    for (const [index, row] of rows.entries()) {
        const edges = f.connectionsRef.current.filter((edge: CanvasConnection) => edge.toNodeId === ids[index]);
        expect(edges.filter((edge: CanvasConnection) => edge.relation !== "batch-output").map((edge: CanvasConnection) => edge.fromNodeId)).toEqual(row.inputNodeIds);
        expect(edges.some((edge: CanvasConnection) => edge.fromNodeId === "table" && edge.storyboardRowId === row.id)).toBe(true);
    }
    expect(f.operations.size).toBe(0);
    f.input.confirm = async () => true;
    f.lose();
    await expect(executeTeamStoryboardBatch(f.input, f.executionPorts)).rejects.toThrow("尚未确认");
    expect(f.nodesRef.current.find((node: CanvasNodeData) => node.id === "table").metadata.batchTable.rows.map((row: any) => row.outputNodeId)).toEqual(ids);
    expect(await executeTeamStoryboardBatch(f.input, f.executionPorts)).toEqual({ recovered: true, submitted: false });
    expect(f.events.filter((event: string) => event.startsWith("submit:"))).toEqual(["submit:batch-operation-1", "submit:batch-operation-1"]);
    expect(f.operations.size).toBe(1);
}));

test("批量创作表同时引用团队素材时核对每行参考图顺序", async () => {
    await fixture(async (f) => {
        setupBatchTable(f);
        f.nodesRef.current[0].metadata.batchTable.rows[0].prompt = "@[asset:picture]";
        await expect(executeTeamStoryboardBatch(f.input, f.executionPorts)).rejects.toThrow("参考图顺序");
        expect(f.operations.size).toBe(0);
        expect(f.events).not.toContain("persist");
    });
    await fixture(async (f) => {
        setupBatchTable(f);
        f.nodesRef.current[0].metadata.batchTable.rows[0].prompt = "@[node:person-a] @[node:garment] @[asset:picture]";
        expect((await executeTeamStoryboardBatch(f.input, f.executionPorts)).submitted).toBe(true);
        const saved = f.server();
        const row = saved.nodes.find((node: CanvasNodeData) => node.id === "table").metadata.batchTable.rows[0];
        const edges = saved.connections.filter((edge: CanvasConnection) => edge.toNodeId === row.outputNodeId);
        expect(edges.some((edge: CanvasConnection) => edge.fromNodeId === "table" && edge.relation === "batch-output" && edge.storyboardRowId === row.id)).toBe(true);
        expect(edges.filter((edge: CanvasConnection) => edge.fromNodeId !== "table").map((edge: CanvasConnection) => edge.fromNodeId).slice(0, 2)).toEqual(row.inputNodeIds);
        expect(saved.nodes.some((node: CanvasNodeData) => (node.metadata as any)?.teamGenerationAssetId === "picture")).toBe(true);
    });
});

test("团队批量创作表不超过并发上限，也不与其他未决行并行", async () => fixture(async (f) => {
    setupBatchTable(f);
    const table = f.nodesRef.current.find((node: CanvasNodeData) => node.id === "table");
    const base = { session: f.team, nodeId: "table", imageModel: "fixture::image", nodesRef: f.nodesRef, connectionsRef: f.connectionsRef, signal: f.input.signal };
    table.metadata.batchTable.concurrency = 1;
    await expect(prepareTeamBatchTableTargets(base)).rejects.toThrow("并发上限");
    table.metadata.batchTable.concurrency = 5;
    const running = createCanvasNode(CanvasNodeType.Image, { x: 900, y: 0 }, { taskId: "running", status: "loading", taskStatus: "running" });
    running.id = "running-output";
    f.nodesRef.current.push(running);
    table.metadata.batchTable.rows[1].outputNodeId = running.id;
    const runningStatus = { charge: { id: "charge", teamId: "team", memberId: "member", canvasId: "canvas", nodeId: running.id, taskId: "running", kind: "image", status: "reserved", points: 8 }, taskStatus: "running", progress: 10, outcome: { phase: "running", regenerate: "blocked", reason: "task_running" } } as any;
    f.statuses.set("running", runningStatus);
    await expect(prepareTeamBatchTableTargets({ ...base, requestedRowIds: ["row-a"] })).rejects.toThrow("仍在核对");
    table.metadata.batchTable.rows[0].outputNodeId = running.id;
    await expect(prepareTeamBatchTableTargets({ ...base, requestedRowIds: ["row-a"] })).rejects.toThrow("共用了结果");
}));

test("团队批量表提交一行也核查全部 100 个历史结果，每次确认仅请求一批，不沿用旧的已结算状态", async () => fixture(async (f) => {
    setupBatchTable(f);
    const table = f.nodesRef.current.find((node: CanvasNodeData) => node.id === "table").metadata.batchTable;
    const old = Array.from({ length: 100 }, (_, i) => {
        const id = "output-" + i;
        const taskId = "previous-" + i;
        const output = createCanvasNode(CanvasNodeType.Image, { x: 900, y: i }, { taskId, status: "success", taskStatus: "succeeded", storageKey: "resource:old-" + i });
        output.id = id;
        f.nodesRef.current.push(output);
        table.rows.push({ id: "old-row-" + i, enabled: true, outputNodeId: id, inputNodeIds: ["person-b", "garment"], prompt: "换装" });
        f.statuses.set(taskId, {
            charge: { id: "charge-" + i, teamId: "team", memberId: "member", canvasId: "canvas", nodeId: id, taskId, kind: "image", status: "settled", points: 8 },
            taskStatus: "succeeded", progress: 100, outcome: { phase: "ready", regenerate: "allowed", reason: "result_ready" },
        });
        return output;
    });
    const input = { session: f.team, nodeId: "table", requestedRowIds: ["row-a"], imageModel: "fixture::image", nodesRef: f.nodesRef, connectionsRef: f.connectionsRef, signal: f.input.signal };
    const plan = await prepareTeamBatchTableTargets(input);
    expect(plan.targetIds).toHaveLength(1);
    expect(f.statusCalls).toEqual([old.map(node => node.metadata!.taskId)]);
    expect(f.requests.filter((path: string) => path.includes("/generation/task/"))).toEqual([]);
    const previous = f.statuses.get("previous-99");
    for (const change of [{ status: "reserved" }, { memberId: "other" }, { teamId: "other" }, { nodeId: "other" }, { canvasId: "other" }]) {
        f.statuses.set("previous-99", { ...previous, charge: { ...previous.charge, ...change } });
        await expect(prepareTeamBatchTableTargets(input)).rejects.toThrow("仍在核对");
    }
    f.statuses.delete("previous-99");
    await expect(prepareTeamBatchTableTargets(input)).rejects.toThrow("仍在核对");
    expect(f.statusCalls.map((calls: string[]) => calls.length)).toEqual([100, 100, 100, 100, 100, 100, 100]);
    old[99].metadata!.taskId = "previous-98";
    await expect(prepareTeamBatchTableTargets(input)).rejects.toThrow("同一生成任务");
    expect(f.statusCalls).toHaveLength(7);
    f.team.auth.member.role = "viewer";
    try { await expect(prepareTeamBatchTableTargets(input)).rejects.toThrow("没有团队创作权限"); }
    finally { f.team.auth.member.role = "editor"; }
}));

test("团队批量创作表保留旧结果并拒绝状态不明或参考顺序异常", async () => fixture(async (f) => {
    setupBatchTable(f);
    const old = createCanvasNode(CanvasNodeType.Image, { x: 900, y: 0 }, { content: "old-result", storageKey: "resource:old", taskId: "old-task", status: "success" });
    old.id = "old";
    f.nodesRef.current.push(old);
    const table = f.nodesRef.current.find((node: CanvasNodeData) => node.id === "table");
    table.metadata.batchTable.rows[0].outputNodeId = "old";
    const base = { session: f.team, nodeId: "table", requestedRowIds: ["row-a"], imageModel: "fixture::image", nodesRef: f.nodesRef, connectionsRef: f.connectionsRef, signal: f.input.signal };
    const status = { charge: { id: "old-charge", teamId: "team", memberId: "member", canvasId: "canvas", nodeId: "old", taskId: "old-task", kind: "image", status: "settled", points: 8 }, taskStatus: "succeeded", progress: 100, outcome: { phase: "ready", regenerate: "allowed", reason: "result_ready" } } as any;
    f.statuses.set("old-task", { ...status, charge: { ...status.charge, status: "reserved" } });
    await expect(prepareTeamBatchTableTargets(base)).rejects.toThrow("仍在核对");
    expect(f.nodesRef.current.find((node: CanvasNodeData) => node.id === "old")).toEqual(old);
    f.statuses.set("old-task", status);
    const planned = await prepareTeamBatchTableTargets(base);
    expect(planned.targetIds[0]).not.toBe("old");
    expect(planned.nodes.find((node: CanvasNodeData) => node.id === "old")).toEqual(old);
    expect(planned.nodes.find((node: CanvasNodeData) => node.id === "table")?.metadata?.batchTable?.rows[0].outputNodeId).toBe(planned.targetIds[0]);
    table.metadata.batchTable.rows[0].inputNodeIds = ["person-a", "", "garment"];
    await expect(prepareTeamBatchTableTargets(base)).rejects.toThrow("顺序");
}));

test("关联任务、镜头变化、批内依赖和首帧高级模式必须阻断", async () => fixture(async (f) => {
    f.connectionsRef.current.push({ id: "unsafe", fromNodeId: "image-a", toNodeId: "image-b" });
    await expect(executeTeamStoryboardBatch(f.input, f.executionPorts)).rejects.toThrow("存在依赖");
    expect(f.memory.size).toBe(0);
    expect(f.events).not.toContain("persist");
    const row = { id: "a", imageNodeId: "image-a", videoNodeId: "image-b" } as StoryboardRow;
    const script = { ...f.nodesRef.current[0], metadata: { storyboard: { rows: [row] } } } as CanvasNodeData;
    const running = { ...f.nodesRef.current[1], metadata: { ...f.nodesRef.current[1].metadata, taskId: "old" } };
    expect(() => assertTeamStoryboardTargetsReady("script", [row], "image", [script, running])).toThrow("未决任务");
    expect(() => assertTeamStoryboardTargetsReady("script", [{ ...row, plotDescription: "changed" }], "image", [script, running])).toThrow("分镜内容已变化");
}));
