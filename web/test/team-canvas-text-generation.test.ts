import { describe, expect, test } from "bun:test";

import { createCanvasNode } from "../src/lib/canvas/canvas-project-domain";
import { buildTextRewritePrompt } from "../src/lib/prompts";
import { executeTeamCanvasGeneration, prepareTeamTextGenerationNode } from "../src/pages/canvas/team-canvas-generation-executor";
import { applyTeamCanvasTextResult, projectTeamTextNodeStatus } from "../src/pages/canvas/use-canvas-generation";
import { ApiError, apiClient } from "../src/services/api/request";
import { cancelGenerationTask, listGenerationTasks, queryGenerationTask, recoverTask } from "../src/services/api/task-center";
import type { TeamCanvas, TeamGenerationCharge, TeamGenerationQuote } from "../src/services/api/team-member";
import { createTeamCanvasGenerationCoordinator, teamCanvasIntentKey, teamTextCanvasIntentKey, type TeamCanvasGenerationIntent, type TeamCanvasGenerationPorts, type TeamTextCanvasGenerationIntent, type TeamTextGenerationQuote } from "../src/services/team-canvas-generation";
import { loadTeamCanvasCatalog, loadTeamCanvasTextCatalog, teamCanvasCatalog } from "../src/services/team-canvas-models";
import { endTeamCanvasSession, startTeamCanvasSession, type TeamCanvasSession } from "../src/services/team-canvas-session";
import { useCanvasStore, type CanvasProject } from "../src/stores/canvas/use-canvas-store";
import { teamCanvasModelConfig } from "../src/stores/use-config-store";
import { CanvasNodeType, type CanvasNodeData } from "../src/types/canvas";

const auth = { session: "fixture-session", member: { id: "member", teamId: "team", login: "fixture", displayName: "测试成员", active: true, role: "editor" as const } };
const session = { auth, canvasId: "canvas", scope: "fixture" } as TeamCanvasSession;
const textModel = { modelKey: "fixture::text", displayName: "测试文本", capability: "text" as const, protocol: "chat-completion", pointsPerCall: 7, maxOutputTokens: 100, configRevision: 4, rateRevision: 5 };
const mediaQuote: TeamGenerationQuote = { canvasId: "canvas", nodeId: "media", canvasRevision: 3, configRevision: 4, pricing: { rateRevision: 5, modelKey: "fixture::image", kind: "image", resolution: "1024x1024", durationMs: 0, points: 8, pointsPerSecond: 0 } };
const textQuote: TeamTextGenerationQuote = { canvasId: "canvas", nodeId: "text", canvasRevision: 3, configRevision: 4, pricing: { rateRevision: 5, modelKey: "fixture::text", kind: "text", points: 7, maxOutputTokens: 100 } };
const oldMedia: TeamCanvasGenerationIntent = { request: { operationId: "old-media", canvasId: "canvas", nodeId: "media", canvasRevision: 3, configRevision: 4, rateRevision: 5 }, points: 8 };
const oldText: TeamTextCanvasGenerationIntent = { kind: "text", request: { operationId: "old-text", canvasId: "canvas", nodeId: "text", canvasRevision: 3, configRevision: 4, rateRevision: 5, maxOutputTokens: 100 }, points: 7, modelKey: "fixture::text" };

function fixture() {
    const memory = new Map<string, unknown>();
    const events: string[] = [];
    const textCharges = new Map<string, TeamGenerationCharge & { teamId: string; kind: "text"; modelKey: string; canvasRevision: number; configRevision: number; rateRevision: number }>();
    let nodes: CanvasNodeData[] = [];
    let nextId = 0;
    let loseReceipt = false;
    let invalidBinding = false;
    let textResponse: TeamTextGenerationQuote = structuredClone(textQuote);
    let check = () => {};
    const ports: TeamCanvasGenerationPorts = {
        read: async (key) => memory.get(key),
        write: async (key, value) => { events.push("write"); memory.set(key, structuredClone(value)); },
        remove: async (key) => { events.push("remove"); memory.delete(key); },
        check: () => check(),
        createId: () => { events.push("id"); return `operation-${++nextId}`; },
        quote: async () => { events.push("media-quote"); return mediaQuote; },
        quoteBatch: async () => { events.push("batch-quote"); throw new Error("unexpected batch quote"); },
        submit: async (_token, request) => {
            events.push(`media-submit:${request.operationId}`);
            const node = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { taskId: "media-task" });
            node.id = request.nodeId;
            nodes = [node];
            return { charge: { id: "media-charge", memberId: "member", canvasId: "canvas", nodeId: request.nodeId, taskId: "media-task", status: "reserved", points: 8 }, replayed: true };
        },
        submitBatch: async (_token, request) => {
            events.push(`batch-submit:${request.operationId}`);
            const charges = Array.from({ length: request.items[0].count }, (_, index) => ({ id: `media-charge-${index}`, memberId: "member", canvasId: "canvas", nodeId: index ? `media-child-${index}` : request.items[0].nodeId, taskId: `media-task-${index}`, status: "reserved" as const, points: 8 }));
            nodes = charges.map((charge) => { const node = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { taskId: charge.taskId }); node.id = charge.nodeId; return node; });
            return { charges, points: charges.length * 8, replayed: true };
        },
        quoteText: async (_token, canvasId, nodeId, maxOutputTokens) => { events.push(`text-quote:${canvasId}:${nodeId}:${maxOutputTokens}`); return textResponse; },
        submitText: async (_token, request) => {
            events.push(`text-submit:${request.operationId}`);
            const replayed = textCharges.has(request.operationId);
            const charge = textCharges.get(request.operationId) || { id: "text-charge", teamId: "team", memberId: "member", canvasId: "canvas", nodeId: request.nodeId, taskId: "text-task", kind: "text" as const, modelKey: "fixture::text", canvasRevision: request.canvasRevision, configRevision: request.configRevision, rateRevision: request.rateRevision, status: "reserved" as const, points: 7 };
            textCharges.set(request.operationId, charge);
            const node = createCanvasNode(CanvasNodeType.Text, { x: 0, y: 0 }, { taskId: "text-task" });
            node.id = request.nodeId;
            nodes = [node];
            if (loseReceipt) { loseReceipt = false; throw new Error("lost response after commit"); }
            return { charge, replayed };
        },
        canvas: async () => ({ id: "canvas", revision: 4, nodes: invalidBinding ? [] : nodes }) as TeamCanvas,
    };
    const coordinator = createTeamCanvasGenerationCoordinator(ports);
    const textInput = () => ({
        prepare: async () => { events.push("text-prepare"); return { nodeId: "text", revision: 3, modelKey: "fixture::text", maxOutputTokens: 100 }; },
        confirm: async (_quote: TeamTextGenerationQuote, _count: number, points: number) => { events.push(`confirm:${points}`); return true; },
        unchanged: () => true,
        sync: async () => { events.push("sync"); },
    });
    const mediaInput = (count = 1) => ({
        prepare: async () => { events.push("media-prepare"); return { nodeId: "media", revision: 3, count }; },
        confirm: async () => { events.push("media-confirm"); return true; },
        unchanged: () => true,
        sync: async () => { events.push("sync"); },
    });
    return { memory, events, textCharges, ports, coordinator, textInput, mediaInput, lose: () => { loseReceipt = true; }, invalid: () => { invalidBinding = true; }, quote: (value: TeamTextGenerationQuote) => { textResponse = value; }, check: (value: () => void) => { check = value; } };
}

describe("团队文本生成意图", () => {
    test("保存原操作号后按确认的报价提交，回执绑定画布后清除意图", async () => {
        const f = fixture();
        expect(await f.coordinator.generateText(session, f.textInput())).toEqual({ recovered: false, submitted: true, textPending: true });
        expect(f.events).toEqual(["text-prepare", "text-quote:canvas:text:100", "confirm:7", "id", "write", "text-submit:operation-1", "sync", "remove"]);
        expect(f.textCharges.size).toBe(1);
        expect(f.memory.size).toBe(0);
    });

    test("丢失回执后媒体和批量入口只核对原文本操作", async () => {
        for (const count of [1, 2]) {
            const f = fixture();
            f.lose();
            await expect(f.coordinator.generateText(session, f.textInput())).rejects.toThrow("尚未确认");
            expect(f.memory.get(teamTextCanvasIntentKey(session))).toMatchObject({ kind: "text", request: { operationId: "operation-1" } });
            expect(await f.coordinator.generate(session, f.mediaInput(count))).toEqual({ recovered: true, submitted: false, textPending: true });
            expect(f.events.filter((event) => event.startsWith("text-submit:"))).toEqual(["text-submit:operation-1", "text-submit:operation-1"]);
            expect(f.events).not.toContain("media-prepare");
            expect(f.events).not.toContain("batch-quote");
            expect(f.textCharges.size).toBe(1);
            expect(f.memory.size).toBe(0);
        }
    });

    test("引用报价的实际提示词和指纹经过确认并随原操作恢复", async () => {
        const f = fixture();
        const fingerprint = "a".repeat(64);
        const effectivePrompt = "改写【文本1】\n\n【文本1】\n团队素材正文";
        f.quote({ ...textQuote, referenceFingerprint: fingerprint, effectivePrompt });
        f.lose();
        const input = { ...f.textInput(), prepare: async () => ({ nodeId: "text", revision: 3, modelKey: "fixture::text", maxOutputTokens: 100, hasReferences: true }), confirm: async (quote: TeamTextGenerationQuote) => { expect(quote.effectivePrompt).toBe(effectivePrompt); return true; } };
        await expect(f.coordinator.generateText(session, input)).rejects.toThrow("尚未确认");
        expect(f.memory.get(teamTextCanvasIntentKey(session))).toMatchObject({ request: { operationId: "operation-1", referenceFingerprint: fingerprint } });
        await f.coordinator.restore(session, input.sync);
        expect(f.textCharges.size).toBe(1);
        expect(f.events.filter((event) => event.startsWith("text-submit:"))).toEqual(["text-submit:operation-1", "text-submit:operation-1"]);
        expect(f.memory.size).toBe(0);
        for (const badQuote of [textQuote, { ...textQuote, referenceFingerprint: "broken", effectivePrompt }, { ...textQuote, referenceFingerprint: fingerprint }]) {
            const invalid = fixture();
            invalid.quote(badQuote);
            await expect(invalid.coordinator.generateText(session, input)).rejects.toThrow("报价");
            expect(invalid.textCharges.size).toBe(0);
        }
    });

    test("旧媒体操作优先于文本并保留双方的独立持久记录", async () => {
        const f = fixture();
        f.memory.set(teamCanvasIntentKey(session), oldMedia);
        f.memory.set(teamTextCanvasIntentKey(session), oldText);
        expect(await f.coordinator.generateText(session, f.textInput())).toEqual({ recovered: true, submitted: false });
        expect(f.memory.get(teamTextCanvasIntentKey(session))).toEqual(oldText);
        expect(f.events).not.toContain("text-prepare");
        expect(f.events).not.toContain("text-submit:old-text");
        expect(await f.coordinator.generateText(session, f.textInput())).toEqual({ recovered: true, submitted: false, textPending: true });
        expect(f.events).toContain("text-submit:old-text");
        expect(f.memory.size).toBe(0);
    });

    test("分镜批量入口优先核对未决文本，且不准备新目标", async () => {
        const f = fixture();
        f.lose();
        await expect(f.coordinator.generateText(session, f.textInput())).rejects.toThrow("尚未确认");
        const result = await f.coordinator.generateBatch(session, {
            prepare: async () => { throw new Error("cannot prepare while pending"); },
            confirm: async () => { throw new Error("cannot quote while pending"); },
            unchanged: () => true,
            sync: async () => {},
        });
        expect(result).toEqual({ recovered: true, submitted: false, textPending: true });
        expect(f.events.filter((event) => event.startsWith("text-submit:"))).toEqual(["text-submit:operation-1", "text-submit:operation-1"]);
        expect(f.textCharges.size).toBe(1);
    });

    test("旧媒体批量操作未决时文本入口只恢复原批次", async () => {
        const f = fixture();
        const batch: TeamCanvasGenerationIntent = { kind: "batch", request: { operationId: "old-batch", canvasId: "canvas", canvasRevision: 3, items: [{ nodeId: "media", count: 2, configRevision: 4, rateRevision: 5 }] }, points: 16 };
        f.memory.set(teamCanvasIntentKey(session), batch);
        expect(await f.coordinator.generateText(session, f.textInput())).toEqual({ recovered: true, submitted: false });
        expect(f.events).toEqual(["batch-submit:old-batch", "sync", "remove"]);
        expect(f.textCharges.size).toBe(0);
    });

    test("重开协调器沿原文本操作号恢复，异常回执和画布绑定均保留记录", async () => {
        const f = fixture();
        f.lose();
        await expect(f.coordinator.generateText(session, f.textInput())).rejects.toThrow("尚未确认");
        const reopened = createTeamCanvasGenerationCoordinator(f.ports);
        f.invalid();
        await expect(reopened.restore(session, f.textInput().sync)).rejects.toThrow("尚未确认");
        expect(f.memory.get(teamTextCanvasIntentKey(session))).toMatchObject({ request: { operationId: "operation-1" } });
        expect(f.events.filter((event) => event.startsWith("text-submit:"))).toEqual(["text-submit:operation-1", "text-submit:operation-1"]);
        expect(f.textCharges.size).toBe(1);
    });

    test("取消、报价不匹配、画布变化和会话切换均不提交", async () => {
        const f = fixture();
        const cancelled = f.textInput();
        cancelled.confirm = async () => false;
        expect(await f.coordinator.generateText(session, cancelled)).toEqual({ recovered: false, submitted: false });
        f.quote({ ...textQuote, pricing: { ...textQuote.pricing, maxOutputTokens: 99 } });
        await expect(f.coordinator.generateText(session, f.textInput())).rejects.toThrow("报价");
        f.quote(textQuote);
        const changed = f.textInput();
        changed.unchanged = () => false;
        await expect(f.coordinator.generateText(session, changed)).rejects.toThrow("画布已变化");
        const switched = f.textInput();
        switched.confirm = async () => { f.check(() => { throw new Error("团队已切换"); }); return true; };
        await expect(f.coordinator.generateText(session, switched)).rejects.toThrow("团队已切换");
        expect(f.textCharges.size).toBe(0);
        expect(f.memory.size).toBe(0);
    });

    test("并发点击只产生一个操作，未决记录被抢占时不覆盖", async () => {
        const f = fixture();
        let release!: () => void;
        let entered!: () => void;
        const wait = new Promise<void>((resolve) => { release = resolve; });
        const confirming = new Promise<void>((resolve) => { entered = resolve; });
        const first = f.textInput();
        first.confirm = async () => { entered(); await wait; return true; };
        const running = f.coordinator.generateText(session, first);
        await confirming;
        await expect(f.coordinator.generateText(session, f.textInput())).rejects.toThrow("正在核对");
        f.memory.set(teamCanvasIntentKey(session), oldMedia);
        release();
        await expect(running).rejects.toThrow("未决");
        expect(f.memory.get(teamCanvasIntentKey(session))).toEqual(oldMedia);
        expect(f.textCharges.size).toBe(0);
    });

    test("非明确拒绝与不完整回执均保留原文本意图", async () => {
        const f = fixture();
        f.ports.submitText = async () => { throw new ApiError("断线", { status: 503 }); };
        await expect(f.coordinator.generateText(session, f.textInput())).rejects.toThrow("尚未确认");
        expect(f.memory.get(teamTextCanvasIntentKey(session))).toMatchObject({ request: { operationId: "operation-1" } });
        const g = fixture();
        const submit = g.ports.submitText!;
        g.ports.submitText = async (token, request) => { const result = await submit(token, request); return { ...result, charge: { ...result.charge, teamId: "other-team" } }; };
        await expect(g.coordinator.generateText(session, g.textInput())).rejects.toThrow("尚未确认");
        expect(g.memory.has(teamTextCanvasIntentKey(session))).toBe(true);
    });
});

test("文本模型目录独立于媒体目录，严格过滤未定价或不支持的模型", async () => {
    const previous = apiClient.defaults.adapter;
    let textUnavailable = true;
    const team = startTeamCanvasSession(auth, "canvas");
    apiClient.defaults.adapter = async (request) => {
        const path = request.url || "";
        if (path === "/team/text-models" && textUnavailable) throw new Error("route unavailable");
        const data = path === "/team/text-models" ? { models: [textModel, { ...textModel, modelKey: "fixture::wrong", protocol: "claude-api" }, { ...textModel, modelKey: "fixture::unpriced", pointsPerCall: null }] }
            : path === "/team/models" ? { models: [{ modelKey: "fixture::image", displayName: "测试图片", capability: "image", protocol: "openai-image" }] }
            : [];
        return { config: request, data: { code: 0, data }, headers: {}, status: 200, statusText: "OK" };
    };
    try {
        await Promise.all([loadTeamCanvasCatalog(team), loadTeamCanvasTextCatalog(team)]);
        expect(teamCanvasCatalog(team).status).toBe("ready");
        expect(teamCanvasCatalog(team).textStatus).toBe("error");
        expect(teamCanvasModelConfig(teamCanvasCatalog(team)).imageModel).toBe("fixture::image");
        textUnavailable = false;
        await loadTeamCanvasTextCatalog(team);
        const config = teamCanvasModelConfig(teamCanvasCatalog(team));
        expect(config.textModels).toEqual(["fixture::text"]);
        expect(config.textModel).toBe("fixture::text");
        expect(config.imageModel).toBe("fixture::image");
        expect(config.channels.every((channel) => !channel.apiKey && !channel.baseUrl)).toBe(true);
    } finally {
        endTeamCanvasSession(team);
        apiClient.defaults.adapter = previous;
    }
});

test("文本执行器保留文本引用并拒绝无效任务和高级输入", async () => {
    const previous = apiClient.defaults.adapter;
    const team = startTeamCanvasSession(auth, "canvas");
    apiClient.defaults.adapter = async (request) => ({ config: request, data: { code: 0, data: { models: [textModel] } }, headers: {}, status: 200, statusText: "OK" });
    try {
        await loadTeamCanvasTextCatalog(team);
        const config = teamCanvasModelConfig(teamCanvasCatalog(team));
        const source = createCanvasNode(CanvasNodeType.Text, { x: 0, y: 0 }, { model: "fixture::text" });
        source.id = "text";
        const make = (node = source, prompt = "写一个小故事", connections: any[] = []) => prepareTeamTextGenerationNode({ session: team, source: node, prompt, config, nodes: [node], connections });
        expect(make().nodes[0].metadata).toMatchObject({ model: "fixture::text", prompt: "写一个小故事", composerContent: "写一个小故事", textCount: 1 });
        expect(make(source, "写 @[asset:words]").hasReferences).toBe(true);
        expect(make(source, "写 @文本1").nodes[0].metadata?.composerContent).toBe("写 @文本1");
        expect(() => make(source, "写 @[skill:skill]")).toThrow("引用");
        expect(() => make(source, "写", [{ id: "edge", fromNodeId: "other", toNodeId: "text" }])).toThrow("引用");
        expect(() => make({ ...source, metadata: { ...source.metadata, textCount: 2 } })).toThrow("一份");
        const original = { ...source, metadata: { ...source.metadata, content: "已有文字" } };
        const rewrite = make(original, "写得简洁");
        expect(rewrite.nodes[0]).toEqual(original);
        expect(rewrite.nodeId).not.toBe(original.id);
        expect(rewrite.nodes[1].metadata).toMatchObject({ composerContent: buildTextRewritePrompt("已有文字", "写得简洁"), generatedFromNodeId: original.id });
        const reference = createCanvasNode(CanvasNodeType.Text, { x: 0, y: 0 }, { content: "参考正文" });
        reference.id = "reference";
        const edge = { id: "edge", fromNodeId: reference.id, toNodeId: original.id };
        const referenced = prepareTeamTextGenerationNode({ session: team, source: original, prompt: "根据 @文本1 改写", config, nodes: [reference, original], connections: [edge] });
        expect(referenced.hasReferences).toBe(true);
        expect(referenced.connections).toHaveLength(2);
        expect(referenced.connections[1]).toMatchObject({ fromNodeId: reference.id, toNodeId: referenced.nodeId });
        const reused = prepareTeamTextGenerationNode({ session: team, source: original, prompt: "根据 @文本1 改写", config, nodes: referenced.nodes, connections: referenced.connections });
        expect(reused.nodeId).toBe(referenced.nodeId);
        expect(reused.connections).toEqual(referenced.connections);
        expect(() => make({ ...original, metadata: { ...original.metadata, content: "引用 @[asset:words]" } })).toThrow("引用");
        expect(() => make({ ...source, metadata: { ...source.metadata, taskId: "old-task" } })).toThrow("状态");
        expect(() => make({ ...source, metadata: { ...source.metadata, skillIds: ["skill"] } })).toThrow("高级参数");
        const f = fixture();
        const refs = { current: [source] };
        const connectionsRef = { current: [] };
        let saved = false;
        const result = await executeTeamCanvasGeneration({ session: team, nodeId: "text", mode: "text", prompt: "写一个小故事", config, nodesRef: refs, connectionsRef, setNodes: () => {}, setConnections: () => {}, signal: new AbortController().signal, confirm: async (_quote, count, points) => { expect([count, points]).toEqual([1, 7]); expect(saved).toBe(true); return true; } }, { generate: f.coordinator.generate, generateText: f.coordinator.generateText, persist: async (_id, patch) => { saved = true; expect(patch.nodes?.[0].metadata?.composerContent).toBe("写一个小故事"); }, project: () => ({ revision: 3 }), sync: async () => {} });
        expect(result.submitted).toBe(true);
        expect(f.events).toContain("text-submit:operation-1");
    } finally {
        endTeamCanvasSession(team);
        apiClient.defaults.adapter = previous;
    }
});

test("已有文本只在原任务结算确认后生成独立目标，取消可复用且实际提示词可核对", async () => {
    const previous = apiClient.defaults.adapter;
    const team = startTeamCanvasSession(auth, "canvas");
    apiClient.defaults.adapter = async (request) => ({ config: request, data: { code: 0, data: { models: [textModel] } }, headers: {}, status: 200, statusText: "OK" });
    try {
        await loadTeamCanvasTextCatalog(team);
        const config = teamCanvasModelConfig(teamCanvasCatalog(team));
        const original = createCanvasNode(CanvasNodeType.Text, { x: 0, y: 0 }, { model: "fixture::text", content: "旧结果", taskId: "old-task", status: "success", taskStatus: "succeeded" });
        original.id = "text";
        const refs = { current: [original] };
        const connectionsRef = { current: [] };
        const f = fixture();
        f.ports.quoteText = async (_token, _canvas, nodeId) => ({ ...textQuote, nodeId });
        const task = { id: "old-task", projectId: "canvas", type: "canvas_team_text", status: "succeeded" as const, teamChargeStatus: "settled" as const, outcome: { phase: "ready" as const, regenerate: "allowed" as const, reason: "result_ready" }, prompt: "", attempts: 1, createdAt: "", updatedAt: "", clientContext: { nodeId: "text" } };
        let currentTask = task as import("../src/services/api/task-center").GenerationTask;
        let saves = 0;
        let actualPrompt = "";
        const run = (confirmed: boolean) => executeTeamCanvasGeneration({ session: team, nodeId: "text", mode: "text", prompt: "简洁改写", config, nodesRef: refs, connectionsRef, setNodes: () => {}, setConnections: () => {}, signal: new AbortController().signal, confirm: async (_quote, _count, _points, prompt) => { actualPrompt = prompt || ""; return confirmed; } }, { generate: f.coordinator.generate, generateText: f.coordinator.generateText, queryTextTask: async () => currentTask, persist: async () => { saves++; }, project: () => ({ revision: 3 }), sync: async () => {} });
        const uncertain: import("../src/services/api/task-center").GenerationTask[] = [
            { ...task, teamChargeStatus: "reserved", outcome: { phase: "retrievable", regenerate: "blocked", reason: "submission_unknown" } },
            { ...task, teamChargeStatus: "settled", outcome: { phase: "retrievable", regenerate: "blocked", reason: "delivery_pending" } },
            { ...task, status: "failed", teamChargeStatus: "settled", outcome: { phase: "failed", regenerate: "allowed", reason: "task_failed" } },
            { ...task, status: "failed", teamChargeStatus: "refunded", outcome: { phase: "retrievable", regenerate: "blocked", reason: "submission_unknown" } },
        ];
        for (const state of uncertain) {
            currentTask = state;
            await expect(run(true)).rejects.toThrow("仍在核对");
        }
        expect(saves).toBe(0);
        expect(f.textCharges.size).toBe(0);
        const changed = fixture();
        await expect(executeTeamCanvasGeneration({ session: team, nodeId: "text", mode: "text", prompt: "简洁改写", config, nodesRef: refs, connectionsRef, setNodes: () => {}, setConnections: () => {}, signal: new AbortController().signal, confirm: async () => true }, { generate: changed.coordinator.generate, generateText: changed.coordinator.generateText, queryTextTask: async () => { refs.current = [{ ...original, metadata: { ...original.metadata, content: "并发编辑" } }]; return task; }, persist: async () => { throw new Error("must not save"); }, project: () => ({ revision: 3 }), sync: async () => {} })).rejects.toThrow("画布已变化");
        expect(changed.textCharges.size).toBe(0);
        refs.current = [original];
        currentTask = task;
        expect((await run(false)).submitted).toBe(false);
        const target = refs.current[1];
        expect(target.id).not.toBe(original.id);
        expect(refs.current[0]).toEqual(original);
        expect(connectionsRef.current).toEqual([]);
        expect(target.metadata?.composerContent).toBe(buildTextRewritePrompt("旧结果", "简洁改写"));
        expect(actualPrompt).toBe(target.metadata?.composerContent);
        expect(f.textCharges.size).toBe(0);
        expect((await run(true)).submitted).toBe(true);
        expect(refs.current).toHaveLength(2);
        expect(refs.current[1].id).toBe(target.id);
        expect(f.textCharges.size).toBe(1);

        const failed = { ...original, metadata: { ...original.metadata, content: undefined, status: "error" as const, taskStatus: "failed" as const } };
        const retry = prepareTeamTextGenerationNode({ session: team, source: failed, prompt: "重试", config, nodes: [failed], connections: [], previousState: "refunded" });
        expect(retry.nodeId).not.toBe(failed.id);
        expect(retry.nodes[0]).toEqual(failed);
        expect(retry.nodes[1].metadata?.composerContent).toBe("重试");
    } finally {
        endTeamCanvasSession(team);
        apiClient.defaults.adapter = previous;
    }
});

test("文本任务列表读取批量状态，单查、取消和取回使用文本路由，结果不覆盖编辑", async () => {
    const previousAdapter = apiClient.defaults.adapter;
    const previousProjects = useCanvasStore.getState().projects;
    const team = startTeamCanvasSession(auth, "canvas");
    const node = createCanvasNode(CanvasNodeType.Text, { x: 0, y: 0 }, { taskId: "text-task", status: "loading" });
    node.id = "text";
    useCanvasStore.setState({ projects: [{ id: "canvas", nodes: [node], connections: [] } as unknown as CanvasProject] });
    const paths: string[] = [];
    const charge = { id: "charge", teamId: "team", memberId: "member", canvasId: "canvas", nodeId: "text", taskId: "text-task", kind: "text", modelKey: "fixture::text", status: "settled", points: 7 };
    let foreign = false;
    let otherMember = false;
    apiClient.defaults.adapter = async (request) => {
        const path = request.url || "";
        paths.push(path);
        const receipt = foreign ? { ...charge, teamId: "other" } : otherMember ? { ...charge, memberId: "another-editor" } : charge;
        const data = path === "/team/generation/batch/status"
            ? { canvasId: "canvas", canvasRevision: 1, items: [{ charge: receipt, taskStatus: "succeeded", progress: 100,
                outcome: { phase: "retrievable", regenerate: "blocked", reason: "delivery_pending" }, active: true, pollAfterMs: 30_000 }] }
            : path.endsWith("/recover") ? { charge: receipt, text: "合成结果" } : { charge: receipt, taskStatus: "succeeded", progress: 100, outcome: { phase: "ready", regenerate: "allowed", reason: "result_ready" } };
        return { config: request, data: { code: 0, data }, headers: {}, status: 200, statusText: "OK" };
    };
    try {
        const status = await queryGenerationTask("text-task");
        expect(status.type).toBe("canvas_team_text");
        expect(status.outcome).toMatchObject({ phase: "retrievable", regenerate: "blocked" });
        const uncertainCancellation = { ...status, status: "cancelled" as const, outcome: { phase: "retrievable" as const, regenerate: "blocked" as const, reason: "submission_unknown" } };
        const cancelledNodes = projectTeamTextNodeStatus([node], uncertainCancellation);
        expect(cancelledNodes[0].metadata).toMatchObject({ status: "error", taskStatus: "cancelled", taskOutcome: { phase: "retrievable", regenerate: "blocked" } });
        expect(projectTeamTextNodeStatus([{ ...node, metadata: { ...node.metadata, content: "用户编辑" } }], uncertainCancellation)[0].metadata?.content).toBe("用户编辑");
        expect((await listGenerationTasks(10, { projectId: "canvas", activeOnly: true })).map((task) => task.id)).toEqual(["text-task"]);
        await cancelGenerationTask("text-task");
        const recovered = await recoverTask("text-task");
        expect(recovered.textDraft).toBe("合成结果");
        const refs = { current: [node] };
        let saved: CanvasNodeData[] = [];
        await applyTeamCanvasTextResult({ session: team, task: recovered, nodesRef: refs, setNodes: () => {}, persist: async (_id, patch) => { saved = patch.nodes || []; } });
        expect(saved[0].metadata).toMatchObject({ content: "合成结果", status: "success", teamTextResultTaskId: "text-task" });
        let active = true;
        let applied = false;
        refs.current = [node];
        await expect(applyTeamCanvasTextResult({ session: team, task: recovered, nodesRef: refs, setNodes: () => { applied = true; }, assertCurrent: () => { if (!active) throw new DOMException("Aborted", "AbortError"); }, persist: async () => { active = false; } })).rejects.toMatchObject({ name: "AbortError" });
        expect(applied).toBe(false);
        expect(refs.current[0].metadata?.content).toBe(node.metadata?.content);
        refs.current = [{ ...node, metadata: { ...node.metadata, content: "用户正在编辑" } }];
        await expect(applyTeamCanvasTextResult({ session: team, task: recovered, nodesRef: refs, setNodes: () => {}, persist: async () => { throw new Error("must not save"); } })).rejects.toThrow("未覆盖");
        foreign = true;
        await expect(queryGenerationTask("text-task")).rejects.toThrow("不一致");
        foreign = false;
        otherMember = true;
        useCanvasStore.setState({ projects: [{ id: "canvas", nodes: [{ ...node, metadata: { ...node.metadata, content: "团队共享结果", teamTextResultTaskId: "text-task" } }], connections: [] } as unknown as CanvasProject] });
        expect((await queryGenerationTask("text-task")).outcome).toMatchObject({ phase: "ready", regenerate: "allowed" });
        const actionsBefore = paths.filter((path) => /\/(cancel|recover)$/.test(path)).length;
        await expect(cancelGenerationTask("text-task")).rejects.toThrow("没有处理此文本任务的权限");
        await expect(recoverTask("text-task")).rejects.toThrow("没有处理此文本任务的权限");
        expect(paths.filter((path) => /\/(cancel|recover)$/.test(path))).toHaveLength(actionsBefore);
        expect(paths.some((path) => path.endsWith("/cancel"))).toBe(true);
        expect(paths.some((path) => path.endsWith("/recover"))).toBe(true);
        expect(paths.filter(path => !path.startsWith("/team/text-generation/"))).toEqual(["/team/generation/batch/status"]);
    } finally {
        useCanvasStore.setState({ projects: previousProjects });
        endTeamCanvasSession(team);
        apiClient.defaults.adapter = previousAdapter;
    }
});
