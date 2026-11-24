import { describe, expect, test } from "bun:test";
import { ApiError } from "../src/services/api/request";
import { createTeamCanvasGenerationCoordinator, TeamGenerationQuoteError, teamCanvasIntentKey, teamTextCanvasIntentKey, type TeamCanvasGenerationIntent, type TeamCanvasGenerationPorts } from "../src/services/team-canvas-generation";
import { teamUpscaleIntentKey } from "../src/services/team-canvas-upscale";
import type { TeamCanvas, TeamGenerationCharge, TeamGenerationQuote, TeamGenerationRequest, TeamGenerationBatchRequest } from "../src/services/api/team-member";
import { isTeamOriginalMediaRecovery } from "../src/services/api/team-member";
import type { TeamCanvasSession } from "../src/services/team-canvas-session";
import { cancelGenerationTask, projectTeamGenerationStatus, queryGenerationTask, recoverTask, retryGenerationTask } from "../src/services/api/task-center";
import { apiClient } from "../src/services/api/request";
import { startTeamCanvasSession, endTeamCanvasSession } from "../src/services/team-canvas-session";
import { teamCanvasCatalog, loadTeamCanvasCatalog } from "../src/services/team-canvas-models";
import { teamCanvasModelConfig } from "../src/stores/use-config-store";
import { audioSpeechProfile } from "../src/lib/audio-generation";
import { createCanvasNode } from "../src/lib/canvas/canvas-project-domain";
import { useCanvasStore, type CanvasProject } from "../src/stores/canvas/use-canvas-store";
import { CanvasNodeType } from "../src/types/canvas";
import { prepareTeamGenerationNode, verifyTeamGenerationQuote } from "../src/pages/canvas/team-canvas-generation-executor";
import { createImageNodeFromTextSource } from "../src/pages/canvas/canvas-generation-orchestration";
import { estimateGenerationCost } from "../src/services/api/cost-estimate";
import { defaultVideoCapabilityConfig } from "../src/lib/model-capabilities-video";

const session = { canvasId: "canvas", scope: "fixture", auth: { session: "fixture", member: { id: "member", teamId: "team", active: true, role: "editor" } } } as TeamCanvasSession;
const quote = (nodeId = "node"): TeamGenerationQuote => ({ canvasId: "canvas", nodeId, canvasRevision: 3, configRevision: 4, pricing: { rateRevision: 5, modelKey: "fixture::image", kind: "image", resolution: "1024x1024", durationMs: 0, points: 8, pointsPerSecond: 0 } });
const oldSingle: TeamCanvasGenerationIntent = { request: { operationId: "legacy-single", canvasId: "canvas", nodeId: "node", canvasRevision: 3, configRevision: 4, rateRevision: 5 }, points: 8 };
const oldBatch: TeamCanvasGenerationIntent = { kind: "batch", request: { operationId: "legacy-batch", canvasId: "canvas", canvasRevision: 3, items: [{ nodeId: "node", count: 2, configRevision: 4, rateRevision: 5 }] }, points: 16 };

test("团队技能报价必须确认展开后的提示词", () => {
    const target = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { prompt: "@[skill:fixture] 红伞" });
    target.id = "node";
    const expected = { mode: "image" as const, modelKey: "fixture::image", references: { image: [], video: [], audio: [] }, nodes: [target] };
    expect(() => verifyTeamGenerationQuote(quote(), expected)).toThrow("提示词");
    expect(() => verifyTeamGenerationQuote({ ...quote(), promptFingerprint: "invalid", effectivePrompt: "技能正文" }, expected)).toThrow("提示词");
    expect(() => verifyTeamGenerationQuote({ ...quote(), promptFingerprint: "a".repeat(64), effectivePrompt: "技能正文与红伞" }, expected)).not.toThrow();
});

test("团队图片报价必须与蒙版和透明背景一致", () => {
    const target = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { imageMaskNodeId: "mask", transparentBackground: "true" });
    target.id = "node";
    const expected = { mode: "image" as const, modelKey: "fixture::image", references: { image: [], video: [], audio: [] }, nodes: [target] };
    const priced = { ...quote(), maskNodeId: "mask", pricing: { ...quote().pricing, hasMask: true, transparentBackground: true } };
    expect(() => verifyTeamGenerationQuote(priced, expected)).not.toThrow();
    expect(() => verifyTeamGenerationQuote({ ...priced, maskNodeId: "other" }, expected)).toThrow("蒙版");
    expect(() => verifyTeamGenerationQuote({ ...priced, pricing: { ...priced.pricing, hasMask: false } }, expected)).toThrow("蒙版");
    expect(() => verifyTeamGenerationQuote({ ...priced, pricing: { ...priced.pricing, transparentBackground: false } }, expected)).toThrow("透明背景");
});

test("团队配音保留已连接角色和朗读原文，并核对实际音色及样本计费", async () => {
    const modelKey = "beeftv::fixture-speech";
    const previousAdapter = apiClient.defaults.adapter;
    apiClient.defaults.adapter = async (request) => {
        const path = request.url;
        const data = path === "/team/models" ? { models: [{ modelKey, displayName: "托管配音", capability: "audio", protocol: "openai-audio" }] }
            : path === "/team/audio-point-rates" ? [{ modelKey, voice: "auto", format: "mp3", pointsPerThousand: 1000 }]
            : path === "/team/image-point-rates" || path === "/team/point-rates" ? [] : undefined;
        if (!data) throw new Error(`Unexpected route ${path}`);
        return { config: request, data: { code: 0, data }, headers: {}, status: 200, statusText: "OK" };
    };
    const team = startTeamCanvasSession(session.auth, session.canvasId);
    try {
        await loadTeamCanvasCatalog(team);
        const config = teamCanvasModelConfig(teamCanvasCatalog(team));
        const role = createCanvasNode(CanvasNodeType.Text, { x: 0, y: 0 }, { workflowKind: "character", characterAssetId: "role-asset", characterVersionPolicy: "current" });
        const source = createCanvasNode(CanvasNodeType.Audio, { x: 100, y: 0 }, { model: modelKey, audioVoice: "local-choice", audioFormat: "mp3" });
        const inputs = { session: team, source, mode: "audio" as const, prompt: "风从远处来。", config, nodes: [role, source], connections: [{ id: "role-edge", fromNodeId: role.id, toNodeId: source.id }], previousMayRetry: false };
        const prepared = prepareTeamGenerationNode(inputs);
        const target = prepared.nodes.find((node) => node.id === prepared.nodeId)!;
        expect(target.metadata?.audioVoice).toBeUndefined();
        expect(target.metadata?.composerContent).toBe(inputs.prompt);
        expect(prepared.references).toEqual({ image: [], video: [], audio: [], audioCharacterNodeId: role.id });
        expect(prepared.connections.filter((edge) => edge.toNodeId === target.id).map((edge) => edge.fromNodeId)).toEqual([role.id]);
        expect(prepareTeamGenerationNode({ ...inputs, nodes: prepared.nodes, connections: prepared.connections }).nodeId).toBe(target.id);
        const expected = { mode: "audio" as const, ...prepared };
        const voiceQuote: TeamGenerationQuote = { ...quote(target.id), audioCharacter: { nodeId: role.id, usesSample: false }, referenceNodeIds: [role.id], promptFingerprint: "a".repeat(64), effectivePrompt: inputs.prompt, pricing: { ...quote().pricing, kind: "audio", modelKey, audioVoice: "role-voice", audioFormat: "mp3", textCharacters: 6 } };
        const sampleQuote = { ...voiceQuote, audioCharacter: { nodeId: role.id, usesSample: true }, pricing: { ...voiceQuote.pricing, audioVoice: "auto", referenceAudios: 1 } };
        expect(() => verifyTeamGenerationQuote(voiceQuote, expected)).not.toThrow();
        expect(() => verifyTeamGenerationQuote(sampleQuote, expected)).not.toThrow();
        expect(() => verifyTeamGenerationQuote({ ...sampleQuote, referenceNodeIds: ["other-role"] }, expected)).toThrow("角色配音");
        expect(() => verifyTeamGenerationQuote({ ...sampleQuote, effectivePrompt: "云从远处来。" }, expected)).toThrow("角色配音");
        expect(() => verifyTeamGenerationQuote({ ...sampleQuote, pricing: { ...sampleQuote.pricing, audioVoice: "sample:local" } }, expected)).toThrow("角色配音");
        expect(() => verifyTeamGenerationQuote({ ...voiceQuote, pricing: { ...voiceQuote.pricing, referenceImages: 1 } }, expected)).toThrow("角色配音");
        expect(() => verifyTeamGenerationQuote({ ...sampleQuote, pricing: { ...sampleQuote.pricing, referenceAudios: 0 } }, expected)).toThrow("角色配音");
        expect(() => prepareTeamGenerationNode({ ...inputs, prompt: "@角色1 风从远处来。" })).toThrow("移除素材提及");
        const audio = createCanvasNode(CanvasNodeType.Audio, { x: 0, y: 0 }, { storageKey: "resource:extra" });
        expect(() => prepareTeamGenerationNode({ ...inputs, nodes: [...inputs.nodes, audio], connections: [...inputs.connections, { id: "extra-audio", fromNodeId: audio.id, toNodeId: source.id }] })).toThrow("只接受一个已连接角色卡");
    } finally {
        endTeamCanvasSession(team);
        apiClient.defaults.adapter = previousAdapter;
    }
});

test("团队配音只按后端返回的角色恢复结论取回原操作", () => {
    const charge = { id: "charge", memberId: "member", canvasId: "canvas", nodeId: "node", taskId: "task", kind: "audio", status: "reserved" as const, points: 8 };
    const outcome = { phase: "retrievable" as const, regenerate: "blocked" as const, reason: "team_character_audio_recovery_pending" };
    expect(isTeamOriginalMediaRecovery({ charge, taskStatus: "failed", progress: 0, outcome })).toBe(true);
    expect(isTeamOriginalMediaRecovery({ charge, taskStatus: "running", progress: 0, outcome })).toBe(false);
    expect(isTeamOriginalMediaRecovery({ charge, taskStatus: "failed", progress: 0, outcome: { ...outcome, reason: "provider_result_pending" } })).toBe(false);
});

type Fixture = ReturnType<typeof fixture>;
function fixture() {
    const memory = new Map<string, unknown>();
    const calls: string[] = [];
    const receipts = new Map<string, TeamGenerationCharge[]>();
    let currentCharges: TeamGenerationCharge[] = [];
    let ids = 0;
    let loseFirstReceipt = false;
    let invalidCanvas = false;
    let submitFailure: unknown;
    const save = (request: TeamGenerationRequest | TeamGenerationBatchRequest, count: number, nodeId: string) => {
        let charges = receipts.get(request.operationId);
        const replayed = Boolean(charges);
        if (!charges) {
            charges = Array.from({ length: count }, (_, index) => ({ id: `charge-${index}`, memberId: "member", canvasId: "canvas", nodeId: index ? `child-${index}` : nodeId, taskId: `task-${index}`, status: "reserved" as const, points: 8 }));
            receipts.set(request.operationId, charges);
        }
        currentCharges = charges;
        if (loseFirstReceipt) { loseFirstReceipt = false; throw new Error("network lost after commit"); }
        return { charges, replayed };
    };
    const ports: TeamCanvasGenerationPorts = {
        read: async (key) => memory.get(key),
        write: async (key, value) => { calls.push("write"); memory.set(key, structuredClone(value)); },
        remove: async (key) => { calls.push("remove"); memory.delete(key); },
        check: () => {},
        createId: () => { calls.push("id"); return `new-${++ids}`; },
        quote: async (_token, _canvas, nodeId) => { calls.push("quote"); return quote(nodeId); },
        quoteBatch: async (_token, _canvas, items) => { calls.push("batch-quote"); return { canvasId: "canvas", canvasRevision: 3, totalPoints: items[0].count * 8, totalTasks: items[0].count, items: [{ count: items[0].count, quote: quote(items[0].nodeId) }] }; },
        submit: async (_token, request) => { calls.push(`submit:${request.operationId}`); if (submitFailure) throw submitFailure; const result = save(request, 1, request.nodeId); return { charge: result.charges[0], replayed: result.replayed }; },
        submitBatch: async (_token, request) => { calls.push(`batch-submit:${request.operationId}`); if (submitFailure) throw submitFailure; const result = save(request, request.items[0].count, request.items[0].nodeId); return { ...result, points: result.charges.length * 8 }; },
        canvas: async () => ({ id: "canvas", revision: 4, nodes: invalidCanvas ? [] : currentCharges.map((item) => ({ id: item.nodeId, type: "image", title: "", width: 1, height: 1, position: { x: 0, y: 0 }, metadata: { taskId: item.taskId } })) }) as TeamCanvas,
    };
    return {
        memory, calls, receipts, ports, coordinator: createTeamCanvasGenerationCoordinator(ports),
        loseReceipt() { loseFirstReceipt = true; },
        invalidateCanvas() { invalidCanvas = true; },
        rejectWith(error: unknown) { submitFailure = error; },
    };
}

function input(f: Fixture, count = 1) {
    return {
        prepare: async () => { f.calls.push("prepare"); return { nodeId: "node", revision: 3, count }; },
        confirm: async () => { f.calls.push("confirm"); return true; },
        unchanged: () => true,
        sync: async () => { f.calls.push("sync"); },
    };
}

describe("team generation intent", () => {
    test("compiled prompt fingerprint survives uncertain submission and recovery", async () => {
        const f = fixture();
        const digest = "c".repeat(64);
        f.ports.quote = async (_token, _canvas, nodeId) => ({ ...quote(nodeId), promptFingerprint: digest, effectivePrompt: "合成首帧提示词" });
        const sent: TeamGenerationRequest[] = [];
        const submit = f.ports.submit;
        f.ports.submit = async (token, request) => { sent.push(structuredClone(request)); return submit(token, request); };
        f.loseReceipt();
        await expect(f.coordinator.generate(session, input(f))).rejects.toThrow("生成结果尚未确认");
        expect((f.memory.get(teamCanvasIntentKey(session)) as TeamCanvasGenerationIntent & { request: TeamGenerationRequest }).request.promptFingerprint).toBe(digest);
        await f.coordinator.restore(session, input(f).sync);
        expect(sent).toHaveLength(2);
        expect(sent[1]).toEqual(sent[0]);
        expect(sent[0].promptFingerprint).toBe(digest);
    });

    test("expression source digest survives uncertain submission and original-operation recovery", async () => {
        const f = fixture();
        const digest = "a".repeat(64);
        f.ports.quote = async (_token, _canvas, nodeId) => ({ ...quote(nodeId), emotionSourceSha256: digest });
        const sent: TeamGenerationRequest[] = [];
        const submit = f.ports.submit;
        f.ports.submit = async (token, request) => { sent.push(structuredClone(request)); return submit(token, request); };
        f.loseReceipt();
        await expect(f.coordinator.generate(session, input(f))).rejects.toThrow("生成结果尚未确认");
        expect((f.memory.get(teamCanvasIntentKey(session)) as TeamCanvasGenerationIntent & { request: TeamGenerationRequest }).request.emotionSourceSha256).toBe(digest);
        await f.coordinator.restore(session, input(f).sync);
        expect(sent).toHaveLength(2);
        expect(sent[1]).toEqual(sent[0]);
        expect(sent[0].emotionSourceSha256).toBe(digest);
    });

    test("expression quote cannot change during confirmation", async () => {
        const f = fixture();
        f.ports.quote = async (_token, _canvas, nodeId) => ({ ...quote(nodeId), emotionSourceSha256: "a".repeat(64) });
        const request = { ...input(f), confirm: async (priced: TeamGenerationQuote) => { priced.emotionSourceSha256 = "b".repeat(64); return true; } };
        await expect(f.coordinator.generate(session, request)).rejects.toThrow("报价已变化");
        expect(f.calls).not.toContain("write");
        expect(f.receipts.size).toBe(0);
    });

    test("pending upscale blocks ordinary generation and recovery without removing the original intent", async () => {
        const f = fixture();
        const pending = { fixture: "unconfirmed" };
        f.memory.set(teamUpscaleIntentKey(session), pending);
        await expect(f.coordinator.generate(session, input(f))).rejects.toThrow("原超分操作尚未确认");
        await expect(f.coordinator.restore(session, input(f).sync)).rejects.toThrow("原超分操作尚未确认");
        expect(f.memory.get(teamUpscaleIntentKey(session))).toEqual(pending);
        expect(f.calls).toEqual([]);
    });

    test("an upscale intent discovered after confirmation blocks submission", async () => {
        const f = fixture();
        const request = input(f);
        request.confirm = async () => { f.memory.set(teamUpscaleIntentKey(session), { fixture: "unconfirmed" }); return true; };
        await expect(f.coordinator.generate(session, request)).rejects.toThrow("原超分操作尚未确认");
        expect(f.calls).not.toContain("write");
        expect(f.receipts.size).toBe(0);
    });

    test("upscale checks existing media and text intents and shares the generation lock", async () => {
        const f = fixture();
        f.memory.set(teamCanvasIntentKey(session), oldSingle);
        await expect(f.coordinator.upscaleShared.assertNoOtherPending(session)).rejects.toThrow("未决生成操作");
        f.memory.delete(teamCanvasIntentKey(session));
        f.memory.set(teamTextCanvasIntentKey(session), { invalid: true });
        await expect(f.coordinator.upscaleShared.assertNoOtherPending(session)).rejects.toThrow("原文本生成记录异常");
        f.memory.delete(teamTextCanvasIntentKey(session));
        let release!: () => void;
        const gate = new Promise<void>((resolve) => { release = resolve; });
        const running = f.coordinator.upscaleShared.exclusive(session, () => gate);
        try {
            await expect(f.coordinator.generate(session, input(f))).rejects.toThrow("正在核对团队生成");
            expect(f.calls).toEqual([]);
        } finally {
            release();
            await running;
        }
    });

    test("a namespace change during confirmation stops the captured operation", async () => {
        const f = fixture();
        let active = true;
        f.ports.captureOwner = () => () => { if (!active) throw new DOMException("Aborted", "AbortError"); };
        const request = input(f);
        request.confirm = async () => { active = false; return true; };
        await expect(f.coordinator.generate(session, request)).rejects.toMatchObject({ name: "AbortError" });
        expect(f.calls).not.toContain("write");
        expect(f.receipts.size).toBe(0);
    });

    test("a namespace change while reading an old intent prevents replay", async () => {
        const f = fixture();
        let active = true;
        let entered!: () => void;
        let release!: () => void;
        const started = new Promise<void>((resolve) => { entered = resolve; });
        const gate = new Promise<void>((resolve) => { release = resolve; });
        const key = teamCanvasIntentKey(session);
        f.memory.set(key, oldSingle);
        f.ports.captureOwner = () => () => { if (!active) throw new DOMException("Aborted", "AbortError"); };
        const read = f.ports.read;
        f.ports.read = async (id) => { if (id === key) { entered(); await gate; } return read(id); };
        const running = f.coordinator.restore(session, input(f).sync).catch((error: unknown) => error);
        try {
            await started;
            active = false;
            release();
            expect(await running).toMatchObject({ name: "AbortError" });
            expect(f.memory.get(key)).toEqual(oldSingle);
            expect(f.calls).toEqual([]);
        } finally {
            release();
        }
    });

    test("uses the original unscoped legacy key and replays a single intent before preparing anything new", async () => {
        const f = fixture();
        const key = teamCanvasIntentKey(session);
        expect(key).toBe("team-generation-intent:team:member:canvas");
        f.memory.set(key, oldSingle);
        expect(await f.coordinator.generate(session, input(f))).toEqual({ recovered: true, submitted: false });
        expect(f.calls).toEqual(["submit:legacy-single", "sync", "remove"]);
        expect(f.memory.has(key)).toBe(false);
    });

    test("replays a legacy batch with its original operation and revisions", async () => {
        const f = fixture();
        f.memory.set(teamCanvasIntentKey(session), oldBatch);
        await f.coordinator.restore(session, input(f).sync);
        expect(f.calls).toEqual(["batch-submit:legacy-batch", "sync", "remove"]);
        expect(f.receipts.get("legacy-batch")).toHaveLength(2);
    });

    test("a lost response is replayed without a second charge or operation id", async () => {
        const f = fixture();
        f.loseReceipt();
        await expect(f.coordinator.generate(session, input(f))).rejects.toThrow("尚未确认");
        expect(f.memory.has(teamCanvasIntentKey(session))).toBe(true);
        expect(f.receipts.size).toBe(1);
        await f.coordinator.restore(session, input(f).sync);
        expect(f.receipts.size).toBe(1);
        expect(f.calls.filter((call) => call.startsWith("submit:"))).toEqual(["submit:new-1", "submit:new-1"]);
        expect(f.calls.filter((call) => call === "id")).toHaveLength(1);
    });

    test("batch quote is confirmed before persisting and submitting the exact operation", async () => {
        const f = fixture();
        let presented = 0;
        const request = input(f, 2);
        request.confirm = async (_quote, count, points) => { presented = points; expect(count).toBe(2); f.calls.push("confirm"); return true; };
        expect(await f.coordinator.generate(session, request)).toEqual({ recovered: false, submitted: true });
        expect(presented).toBe(16);
        expect(f.calls).toEqual(["prepare", "batch-quote", "confirm", "id", "write", "batch-submit:new-1", "sync", "remove"]);
    });

    test("cancellation and changed inputs never persist or submit", async () => {
        const f = fixture();
        const cancelled = input(f);
        cancelled.confirm = async () => false;
        expect(await f.coordinator.generate(session, cancelled)).toEqual({ recovered: false, submitted: false });
        const changed = input(f);
        changed.unchanged = () => false;
        await expect(f.coordinator.generate(session, changed)).rejects.toThrow("画布已变化");
        expect(f.calls).not.toContain("write");
        expect(f.receipts.size).toBe(0);
    });

    test("quote failure is reported before any generation intent or submission", async () => {
        const f = fixture();
        f.ports.quote = async () => { throw new Error("fixture unavailable"); };
        await expect(f.coordinator.generate(session, input(f))).rejects.toThrow("团队积分报价失败，本次尚未提交生成");
        expect(f.memory.size).toBe(0);
        expect(f.calls).not.toContain("write");
        expect(f.calls.some((call) => call.startsWith("submit:"))).toBe(false);
    });

    test("a server quote rejection explains the unsupported references without a receipt", async () => {
        const f = fixture();
        const rejection = new ApiError("所选视频接口无法发送当前参考素材组合，请选择支持这些素材的模型或接口格式", { status: 400, reason: "team_video_references_unsupported" });
        f.ports.quote = async () => { throw rejection; };
        const error = await f.coordinator.generate(session, input(f)).catch(error => error);
        expect(error).toBeInstanceOf(TeamGenerationQuoteError);
        expect(error.message).toBe("所选视频接口无法发送当前参考素材组合，请选择支持这些素材的模型或接口格式。本次尚未提交生成。");
        expect(error.cause).toBe(rejection);
        expect(f.memory.size).toBe(0);
        expect(f.calls.some(call => call.startsWith("submit:"))).toBe(false);
    });

    test("a change while writing a fresh intent stops before submission", async () => {
        const f = fixture();
        let changed = false;
        const write = f.ports.write;
        f.ports.write = async (key, value) => { await write(key, value); changed = true; };
        const request = input(f);
        request.unchanged = () => !changed;
        await expect(f.coordinator.generate(session, request)).rejects.toThrow("尚未提交");
        expect(f.memory.has(teamCanvasIntentKey(session))).toBe(false);
        expect(f.receipts.size).toBe(0);
    });

    test("a newly discovered legacy intent is never overwritten after confirmation", async () => {
        const f = fixture();
        const request = input(f);
        request.confirm = async () => { f.memory.set(teamCanvasIntentKey(session), oldSingle); return true; };
        await expect(f.coordinator.generate(session, request)).rejects.toThrow("未决");
        expect(f.memory.get(teamCanvasIntentKey(session))).toEqual(oldSingle);
        expect(f.calls).not.toContain("id");
    });

    test("missing canvas binding or failed local sync retains the intent", async () => {
        const f = fixture();
        f.invalidateCanvas();
        await expect(f.coordinator.generate(session, input(f))).rejects.toThrow("尚未确认");
        expect(f.memory.has(teamCanvasIntentKey(session))).toBe(true);
        const g = fixture();
        const request = input(g);
        request.sync = async () => { throw new Error("merge blocked"); };
        await expect(g.coordinator.generate(session, request)).rejects.toThrow("尚未确认");
        expect(g.memory.has(teamCanvasIntentKey(session))).toBe(true);
    });

    test("a batch receipt without the original target retains its operation", async () => {
        const f = fixture();
        f.memory.set(teamCanvasIntentKey(session), oldBatch);
        const submit = f.ports.submitBatch;
        f.ports.submitBatch = async (token, request) => {
            const result = await submit(token, request);
            return { ...result, charges: result.charges.map((charge, index) => index === 0 ? { ...charge, nodeId: "different-node" } : charge) };
        };
        await expect(f.coordinator.restore(session, input(f).sync)).rejects.toThrow("尚未确认");
        expect(f.memory.get(teamCanvasIntentKey(session))).toEqual(oldBatch);
    });

    test("a definite rejection clears only a newly created intent; legacy records are retained", async () => {
        const f = fixture();
        f.rejectWith(new ApiError("报价已变更", { status: 409, reason: "team_generation_changed" }));
        await expect(f.coordinator.generate(session, input(f))).rejects.toThrow("报价已变更");
        expect(f.memory.has(teamCanvasIntentKey(session))).toBe(false);
        const g = fixture();
        g.memory.set(teamCanvasIntentKey(session), oldSingle);
        g.rejectWith(new ApiError("未开始生成", { status: 400 }));
        const error = await g.coordinator.restore(session, input(g).sync).catch((value) => value);
        expect(error.message).toContain("尚未确认");
        expect(error.message).not.toContain("未开始生成");
        expect(g.memory.get(teamCanvasIntentKey(session))).toEqual(oldSingle);
        expect(g.calls.filter((call) => call.startsWith("submit:"))).toEqual(["submit:legacy-single"]);
        expect(g.calls).not.toContain("id");
    });

    test("malformed legacy intent, viewers and invalid sessions cannot generate", async () => {
        const f = fixture();
        f.memory.set(teamCanvasIntentKey(session), { request: { operationId: "legacy-single" } });
        await expect(f.coordinator.generate(session, input(f))).rejects.toThrow("记录异常");
        expect(f.calls).toEqual([]);
        const viewer = { ...session, auth: { ...session.auth, member: { ...session.auth.member, role: "viewer" as const } } };
        await expect(f.coordinator.generate(viewer, input(f))).rejects.toThrow("没有生成权限");
        f.ports.check = () => { throw new Error("团队已切换"); };
        await expect(f.coordinator.generate(session, input(f))).rejects.toThrow("团队已切换");
    });

    test("concurrent requests cannot create two operation ids", async () => {
        const f = fixture();
        let release!: () => void;
        const wait = new Promise<void>((resolve) => { release = resolve; });
        const first = input(f);
        first.confirm = async () => { await wait; return true; };
        const running = f.coordinator.generate(session, first);
        await expect(f.coordinator.generate(session, input(f))).rejects.toThrow("正在核对");
        release();
        await running;
        expect(f.calls.filter((call) => call === "id")).toHaveLength(1);
        expect(f.receipts.size).toBe(1);
    });
});

test("team task details retain sanitized failure evidence without projecting it into canvas polling", () => {
    const charge = { id: "charge", memberId: "member", canvasId: "canvas", nodeId: "node", taskId: "task", status: "reserved" as const, points: 8 };
    const failureDiagnostics = { source: "upstream_http" as const, httpStatus: 400, param: "aspect_ratio", requestId: "fixture-request-123" };
    const result = { charge, taskStatus: "failed", progress: 100, errorCode: "invalid_params", failureDiagnostics };
    const details = projectTeamGenerationStatus(session, "task", result, true);
    expect(details).toMatchObject({ teamChargeStatus: "reserved", errorCode: "invalid_params", failureDiagnostics });
    expect(projectTeamGenerationStatus(session, "task", result).failureDiagnostics).toBeUndefined();
});

test("team status projection never treats a missing outcome as a ready result", () => {
    const charge = { id: "charge", memberId: "member", canvasId: "canvas", nodeId: "node", taskId: "task", status: "settled" as const, points: 8 };
    const task = projectTeamGenerationStatus(session, "task", { charge, taskStatus: "succeeded", progress: 100 });
    expect(task.outcome).toEqual({ phase: "retrievable", regenerate: "blocked", reason: "team_status_unknown" });
    expect(() => projectTeamGenerationStatus(session, "task", { charge: { ...charge, canvasId: "another" }, taskStatus: "running", progress: 1 })).toThrow("不属于当前画布");
});

test("团队超分任务按服务端类型使用专属状态、取消和原结果取回", async () => {
    const previousAdapter = apiClient.defaults.adapter;
    const previousProjects = useCanvasStore.getState().projects;
    const team = startTeamCanvasSession(session.auth, "canvas");
    const node = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { taskId: "upscale-task" });
    node.id = "upscale-output";
    useCanvasStore.setState({ projects: [{ id: "canvas", nodes: [node], connections: [] } as unknown as CanvasProject] });
    const paths: string[] = [];
    let foreignMember = false;
    let foreignTeam = false;
    let failedRead = false;
    apiClient.defaults.adapter = async (request) => {
        const path = request.url || "";
        paths.push(path);
        if (failedRead) throw new Error("fixture unavailable");
        const charge = { id: "upscale-charge", teamId: foreignTeam ? "other-team" : "team", memberId: foreignMember ? "other-member" : "member", canvasId: "canvas", nodeId: node.id, taskId: "upscale-task", kind: "upscale", status: "reserved", points: 8 };
        if (!["/team/generation/task/upscale-task", "/team/upscale/task/upscale-task", "/team/upscale/task/upscale-task/cancel", "/team/upscale/task/upscale-task/recover"].includes(path)) throw new Error(`unexpected route ${path}`);
        return { config: request, data: { code: 0, data: { charge, taskStatus: path.endsWith("/cancel") ? "cancelled" : "failed", progress: 50, outcome: { phase: "retrievable", regenerate: "blocked", reason: "submission_unknown" } } }, headers: {}, status: 200, statusText: "OK" };
    };
    try {
        expect((await queryGenerationTask("upscale-task")).status).toBe("failed");
        expect((await recoverTask("upscale-task")).status).toBe("failed");
        expect((await cancelGenerationTask("upscale-task")).status).toBe("cancelled");
        expect(paths.filter(path => path.endsWith("/recover"))).toEqual(["/team/upscale/task/upscale-task/recover"]);
        expect(paths.filter(path => path.endsWith("/cancel"))).toEqual(["/team/upscale/task/upscale-task/cancel"]);
        foreignMember = true;
        await expect(recoverTask("upscale-task")).rejects.toThrow("没有处理此超分任务的权限");
        await expect(cancelGenerationTask("upscale-task")).rejects.toThrow("没有处理此超分任务的权限");
        foreignMember = false;
        foreignTeam = true;
        await expect(queryGenerationTask("upscale-task")).rejects.toThrow("回执与画布不一致");
        foreignTeam = false;
        failedRead = true;
        await expect(recoverTask("upscale-task")).rejects.toThrow();
        expect(paths.every(path => path.startsWith("/team/"))).toBe(true);
        expect(paths.filter(path => path.endsWith("/recover"))).toHaveLength(1);
    } finally {
        useCanvasStore.setState({ projects: previousProjects });
        endTeamCanvasSession(team);
        apiClient.defaults.adapter = previousAdapter;
    }
});

for (const media of [
    { kind: "video", type: CanvasNodeType.Video, reason: "provider_result_pending" },
    { kind: "image", type: CanvasNodeType.Image, reason: "image_recovery_pending" },
    { kind: "audio", type: CanvasNodeType.Audio, reason: "team_character_audio_recovery_pending" },
] as const) test(`团队${media.kind}取回沿用原任务，并拒绝不一致的扣费或成员`, async () => {
    const previousAdapter = apiClient.defaults.adapter;
    const previousProjects = useCanvasStore.getState().projects;
    const team = startTeamCanvasSession(session.auth, "canvas");
    const node = createCanvasNode(media.type, { x: 0, y: 0 }, { taskId: "media-task" });
    node.id = "media-node";
    useCanvasStore.setState({ projects: [{ id: "canvas", nodes: [node], connections: [] } as unknown as CanvasProject] });
    const paths: string[] = [];
    let charge = { id: "media-charge", teamId: "team", memberId: "member", canvasId: "canvas", nodeId: node.id, taskId: "media-task", kind: media.kind as string, status: "reserved" as "reserved" | "settled" | "refunded", points: 8 };
    let wrongReply = false;
    let reason: string = media.reason;
    apiClient.defaults.adapter = async (request) => {
        const path = request.url || "";
        paths.push(path);
        if (!["/team/generation/task/media-task", "/team/generation/task/media-task/recover-original"].includes(path)) throw new Error(`unexpected route ${path}`);
        const returnedCharge = wrongReply && path.endsWith("recover-original") ? { ...charge, id: "other-charge" } : charge;
        return { config: request, data: { code: 0, data: { charge: returnedCharge, taskStatus: "failed", progress: 0, outcome: { phase: "retrievable", regenerate: "blocked", reason } } }, headers: {}, status: 200, statusText: "OK" };
    };
    try {
        expect((await recoverTask("media-task")).id).toBe("media-task");
        expect(paths.filter((path) => path.endsWith("recover-original"))).toHaveLength(1);
        for (const bad of [{ teamId: "other" }, { memberId: "other" }, { nodeId: "other" }, { status: "refunded" as const }]) {
            const original = charge;
            charge = { ...charge, ...bad };
            await expect(recoverTask("media-task")).rejects.toThrow();
            charge = original;
        }
        expect(paths.filter((path) => path.endsWith("recover-original"))).toHaveLength(1);
        let expectedCalls = 1;
        if (media.kind === "image") {
            reason = "provider_result_pending";
            expect((await recoverTask("media-task")).id).toBe("media-task");
            expectedCalls++;
        }
        reason = "submission_unknown";
        await expect(recoverTask("media-task")).rejects.toThrow("暂不能取回");
        expect(paths.filter((path) => path.endsWith("recover-original"))).toHaveLength(expectedCalls);
        reason = media.reason;
        wrongReply = true;
        await expect(recoverTask("media-task")).rejects.toThrow("回执已变化");
    } finally {
        useCanvasStore.setState({ projects: previousProjects });
        endTeamCanvasSession(team);
        apiClient.defaults.adapter = previousAdapter;
    }
});

test("synthetic team catalog, media targets and task actions use only team routes", async () => {
    const previousAdapter = apiClient.defaults.adapter;
    const paths: string[] = [];
    let state = { charge: { id: "charge", memberId: "member", canvasId: "canvas", nodeId: "node", taskId: "task", status: "reserved" as "reserved" | "settled" | "refunded", points: 8 }, taskStatus: "running", progress: 10, outcome: { phase: "running" as "running" | "retrievable" | "ready", regenerate: "blocked" as "blocked" | "allowed", reason: "task_running" } };
    const responseFor = (path: string) => {
        if (path === "/team/text-models") return { models: [] };
        if (path === "/team/models") return { models: [
            { modelKey: "fixture::image", displayName: "Image", capability: "image", protocol: "openai" },
            { modelKey: "fixture::video", displayName: "Video", capability: "video", protocol: "openai" },
            { modelKey: "fixture::audio", displayName: "Audio", capability: "audio", protocol: "openai", audioOptions: { defaultVoice: "voice", defaultFormat: "mp3", speed: { min: 0.5, max: 2, default: 1 }, voices: [{ id: "voice", name: "测试音色" }] } },
        ] };
        if (path === "/team/image-point-rates") return [{ modelKey: "fixture::image", size: "1024x1024", quality: "standard", pointsPerImage: 8, allowReferenceImage: true }];
        if (path === "/team/point-rates") return [{ modelKey: "fixture::video", resolution: "720p", pointsPerSecond: 2, allowPortrait: true, allowGenerateAudio: true, allowImageReferences: true, allowVideoReferences: true, allowAudioReferences: true }];
        if (path === "/team/audio-point-rates") return [{ modelKey: "fixture::audio", voice: "voice", format: "mp3", pointsPerThousand: 3, advancedRates: [{ audioSpeed: "1", audioPitch: "2", audioVolume: "1", referenceAudios: 0, pointsPerThousand: 3 }] }];
        if (path === "/team/points/estimate") return { items: [], summary: { amount: 0, priced: 0, unknown: 0, text: "0 积分" } };
        if (path === "/team/generation/task/task") return state;
        if (path === "/team/generation/task/task/cancel") return { ...state, taskStatus: "cancelled" };
        if (path === "/team/generation/task/task/recover-delivery") return { ...state, outcome: { phase: "fetching", regenerate: "blocked", reason: "result_fetching" } };
        throw new Error(`Unexpected route ${path}`);
    };
    apiClient.defaults.adapter = async (request) => {
        const path = request.url || "";
        paths.push(path);
        return { config: request, data: { code: 0, data: responseFor(path) }, headers: {}, status: 200, statusText: "OK" };
    };
    const team = startTeamCanvasSession(session.auth, "canvas");
    const previousProjects = useCanvasStore.getState().projects;
    const taskNode = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { taskId: "task" });
    taskNode.id = "node";
    useCanvasStore.setState({ projects: [{ id: "canvas", nodes: [taskNode], connections: [] } as unknown as CanvasProject] });
    try {
        await loadTeamCanvasCatalog(team);
        const config = teamCanvasModelConfig(teamCanvasCatalog(team));
        expect([config.imageModel, config.videoModel, config.audioModel]).toEqual(["fixture::image", "fixture::video", "fixture::audio"]);
        const profile = audioSpeechProfile("fixture::audio");
        expect(profile.voices).toEqual([{ value: "voice", label: "测试音色" }]);
        expect([profile.speedMin, profile.speedMax, profile.showPitch, profile.showInstructions]).toEqual([0.5, 2, true, false]);

        const text = createCanvasNode(CanvasNodeType.Text, { x: 0, y: 0 }, { content: "红色小船" });
        const created = createImageNodeFromTextSource({ sourceId: text.id, prompt: "红色小船", nodes: [text], connections: [], config, connectionId: "text-edge" });
        if (!created.ok) throw new Error("failed to create image source");
        expect(created.imageNode.metadata?.composerContent).toBe("@文本1");
        const build = (source: typeof created.imageNode, nodes = created.nextNodes, connections = created.nextConnections, raw = source.metadata?.composerContent || "") => prepareTeamGenerationNode({ session: team, source, mode: "image", prompt: raw, config, nodes, connections, previousMayRetry: false });
        const first = build(created.imageNode);
        const quotedNode = first.nodes.find((node) => node.id === first.nodeId)!;
        expect(quotedNode.metadata?.composerContent).toBe("【文本1】\n\n【文本1】\n红色小船");
        expect(first.nodes.find((node) => node.id === created.imageNode.id)?.metadata?.composerContent).toBe("@文本1");
        const afterCancel = build(created.imageNode, first.nodes, first.connections);
        expect(afterCancel.nodeId).toBe(first.nodeId);
        expect(afterCancel.nodes).toHaveLength(first.nodes.length);
        const editedTarget = first.nodes.map((node) => node.id === first.nodeId ? { ...node, metadata: { ...node.metadata, quality: "edited" } } : node);
        const afterEdit = build(created.imageNode, editedTarget, first.connections);
        expect(afterEdit.nodeId).not.toBe(first.nodeId);
        expect(afterEdit.nodes.find((node) => node.id === first.nodeId)?.metadata?.quality).toBe("edited");
        const boundTarget = first.nodes.map((node) => node.id === first.nodeId ? { ...node, metadata: { ...node.metadata, taskId: "existing-task", status: "loading" as const } } : node);
        expect(build(created.imageNode, boundTarget, first.connections).nodeId).not.toBe(first.nodeId);
        verifyTeamGenerationQuote(quote(first.nodeId), { mode: "image", modelKey: first.modelKey, references: first.references, nodes: first.nodes });
        const retry = build(quotedNode, first.nodes, first.connections);
        expect(retry.nodes.find((node) => node.id === retry.nodeId)?.metadata?.composerContent).toBe(quotedNode.metadata?.composerContent);
        const clonedMetadata = quotedNode.metadata as typeof quotedNode.metadata & { teamGenerationPromptInput: string; teamGenerationCompiledPrompt: string };
        const batchChild = { ...quotedNode, id: "batch-child", metadata: { status: "error" as const, taskId: "failed-task", model: clonedMetadata.model, prompt: clonedMetadata.prompt, composerContent: clonedMetadata.composerContent, count: 1, size: clonedMetadata.size, quality: clonedMetadata.quality, transparentBackground: clonedMetadata.transparentBackground, teamGenerationPromptInput: clonedMetadata.teamGenerationPromptInput, teamGenerationCompiledPrompt: clonedMetadata.teamGenerationCompiledPrompt } };
        const batchConnections = first.connections.filter((edge) => edge.toNodeId === quotedNode.id).map((edge) => ({ ...edge, id: `clone-${edge.id}`, toNodeId: batchChild.id }));
        const batchNodes = [...first.nodes, batchChild];
        const childRetry = prepareTeamGenerationNode({ session: team, source: batchChild, mode: "image", prompt: batchChild.metadata.composerContent || "", config, nodes: batchNodes, connections: [...first.connections, ...batchConnections], previousMayRetry: true });
        expect(childRetry.nodes.find((node) => node.id === childRetry.nodeId)?.metadata?.composerContent).toBe("【文本1】\n\n【文本1】\n红色小船");
        const editedNodes = first.nodes.map((node) => node.id === text.id ? { ...node, metadata: { ...node.metadata, content: "蓝色小船" } } : node);
        const requoted = build(quotedNode, editedNodes, first.connections);
        const changedPrompt = requoted.nodes.find((node) => node.id === requoted.nodeId)?.metadata?.composerContent || "";
        expect(changedPrompt).toBe("【文本1】\n\n【文本1】\n蓝色小船");
        expect(changedPrompt).not.toContain("红色小船");

        const isolated = fixture();
        let liveNodes = created.nextNodes;
        let savedPrompt = "";
        let fingerprint = "";
        const quotedPrompts: string[] = [];
        isolated.ports.quote = async (_token, _canvas, nodeId) => { quotedPrompts.push(savedPrompt); return quote(nodeId); };
        const priced = {
            prepare: async () => {
                const prepared = build(created.imageNode, liveNodes, created.nextConnections);
                savedPrompt = prepared.nodes.find((node) => node.id === prepared.nodeId)?.metadata?.composerContent || "";
                fingerprint = JSON.stringify(liveNodes);
                return { nodeId: prepared.nodeId, revision: 3, count: 1 };
            },
            confirm: async () => { liveNodes = liveNodes.map((node) => node.id === text.id ? { ...node, metadata: { ...node.metadata, content: "蓝色小船" } } : node); return true; },
            unchanged: () => fingerprint === JSON.stringify(liveNodes),
            sync: async () => {},
        };
        await expect(isolated.coordinator.generate(team, priced)).rejects.toThrow("画布已变化");
        expect(isolated.receipts.size).toBe(0);
        priced.confirm = async () => true;
        await isolated.coordinator.generate(team, priced);
        expect(quotedPrompts).toEqual(["【文本1】\n\n【文本1】\n红色小船", "【文本1】\n\n【文本1】\n蓝色小船"]);
        expect(isolated.receipts.size).toBe(1);
        expect(() => verifyTeamGenerationQuote({ ...quote(first.nodeId), referenceNodeIds: ["unexpected"] }, { mode: "image", modelKey: first.modelKey, references: first.references, nodes: first.nodes })).toThrow("参考素材");

        const videoSource = createCanvasNode(CanvasNodeType.Video, { x: 200, y: 200 }, { model: config.videoModel, composerContent: "运动" });
        const videoEdge = { id: "video-text", fromNodeId: text.id, toNodeId: videoSource.id };
        const implicitVideo = prepareTeamGenerationNode({ session: team, source: videoSource, mode: "video", prompt: "运动", config, nodes: [text, videoSource], connections: [videoEdge], previousMayRetry: false });
        expect(implicitVideo.nodes.find((node) => node.id === implicitVideo.nodeId)?.metadata?.composerContent).toBe("运动");
        const explicitVideo = prepareTeamGenerationNode({ session: team, source: videoSource, mode: "video", prompt: "运动 @文本1", config, nodes: [text, videoSource], connections: [videoEdge], previousMayRetry: false });
        expect(explicitVideo.nodes.find((node) => node.id === explicitVideo.nodeId)?.metadata?.composerContent).toBe("运动 【文本1】\n\n【文本1】\n红色小船");

        const image = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { model: config.imageModel, count: 2 });
        const imageTarget = prepareTeamGenerationNode({ session: team, source: image, mode: "image", prompt: "test", config, nodes: [image], connections: [], previousMayRetry: false });
        const skillTarget = prepareTeamGenerationNode({ session: team, source: image, mode: "image", prompt: "@[skill:fixture] 红伞", config, nodes: [image], connections: [], previousMayRetry: false });
        expect(skillTarget.nodes.find((node) => node.id === skillTarget.nodeId)?.metadata?.composerContent).toBe("@[skill:fixture] 红伞");
        expect(imageTarget.count).toBe(2);
        expect(imageTarget.nodes.find((node) => node.id === imageTarget.nodeId)?.metadata).toMatchObject({ model: "fixture::image", size: "1024x1024", quality: "standard", count: 1 });

        const roleA = createCanvasNode(CanvasNodeType.Text, { x: 0, y: 0 }, { workflowKind: "character", characterAssetId: "role-a" });
        const roleB = createCanvasNode(CanvasNodeType.Text, { x: 0, y: 0 }, { workflowKind: "character", characterAssetId: "role-b" });
        const plain = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { content: "fixture", storageKey: "resource:plain" });
        roleA.id = "role-a"; roleB.id = "role-b"; plain.id = "plain";
        const rolePrompt = "@[node:role-b] 遇到 @角色1 和 @图片1";
        const roleSource = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { model: config.imageModel, composerContent: rolePrompt, count: 2 });
        roleSource.id = "role-source";
        const roleNodes = [roleA, roleB, plain, roleSource];
        const roleEdges = [roleA, roleB, plain].map((node) => ({ id: `edge-${node.id}`, fromNodeId: node.id, toNodeId: roleSource.id }));
        const roleTarget = prepareTeamGenerationNode({ session: team, source: roleSource, mode: "image", prompt: rolePrompt, config, nodes: roleNodes, connections: roleEdges, previousMayRetry: false });
        expect(roleTarget.nodes.find((node) => node.id === roleTarget.nodeId)?.metadata?.composerContent).toBe(rolePrompt);
        expect(roleTarget.connections.filter((edge) => edge.toNodeId === roleTarget.nodeId).map((edge) => edge.fromNodeId)).toEqual(["role-a", "role-b", "plain"]);
        expect(roleTarget.references.image).toEqual(["plain", "role-a", "role-b"]);
        const roleQuote = { ...quote(roleTarget.nodeId), referenceNodeIds: roleTarget.references.image, promptFingerprint: "a".repeat(64), effectivePrompt: "实际发送的角色提示词", pricing: { ...quote().pricing, referenceImages: 4 } };
        const roleExpected = { mode: "image" as const, modelKey: roleTarget.modelKey, references: roleTarget.references, nodes: roleTarget.nodes, connections: roleTarget.connections };
        expect(() => verifyTeamGenerationQuote(roleQuote, roleExpected)).not.toThrow();
        expect(() => verifyTeamGenerationQuote({ ...roleQuote, effectivePrompt: undefined, promptFingerprint: undefined }, roleExpected)).toThrow("角色报价");
        expect(() => verifyTeamGenerationQuote({ ...roleQuote, pricing: { ...roleQuote.pricing, referenceImages: 2 } }, roleExpected)).toThrow("角色报价");
        const spacedRole = prepareTeamGenerationNode({ session: team, source: roleSource, mode: "image", prompt: "绘制 @角色 2", config, nodes: roleNodes, connections: roleEdges, previousMayRetry: false });
        expect(spacedRole.references.image).toEqual(["role-b"]);
        expect(spacedRole.nodes.find((node) => node.id === spacedRole.nodeId)?.metadata?.composerContent).toBe("绘制 @角色 2");
        expect(spacedRole.connections.filter((edge) => edge.toNodeId === spacedRole.nodeId).map((edge) => edge.fromNodeId)).toEqual(["role-a", "role-b", "plain"]);

        const roleVideoSource = createCanvasNode(CanvasNodeType.Video, { x: 0, y: 0 }, { model: config.videoModel, composerContent: rolePrompt, seconds: "5", generateAudio: "false" });
        roleVideoSource.id = "role-video";
        const videoNodes = [roleA, roleB, plain, roleVideoSource];
        const videoEdges = [roleA, roleB, plain].map((node) => ({ id: `video-edge-${node.id}`, fromNodeId: node.id, toNodeId: roleVideoSource.id }));
        const roleVideo = prepareTeamGenerationNode({ session: team, source: roleVideoSource, mode: "video", prompt: rolePrompt, config, nodes: videoNodes, connections: videoEdges, previousMayRetry: false });
        expect(roleVideo.references.image).toEqual(["plain", "role-a", "role-b"]);
        expect(roleVideo.nodes.find((node) => node.id === roleVideo.nodeId)?.metadata?.composerContent).toBe(rolePrompt);
        const roleVideoExpected = { mode: "video" as const, modelKey: roleVideo.modelKey, references: roleVideo.references, nodes: roleVideo.nodes, connections: roleVideo.connections };
        const roleVideoQuote = { ...roleQuote, nodeId: roleVideo.nodeId, referenceNodeIds: roleVideo.references.image, pricing: { ...roleQuote.pricing, modelKey: config.videoModel, kind: "video" as const, generateAudio: false, referenceImages: 4, referenceVideos: 0, referenceAudios: 1 } };
        expect(() => verifyTeamGenerationQuote(roleVideoQuote, roleVideoExpected)).not.toThrow();
        expect(() => verifyTeamGenerationQuote({ ...roleVideoQuote, pricing: { ...roleVideoQuote.pricing, referenceVideos: 1 } }, roleVideoExpected)).toThrow("参考视频");
        expect(() => prepareTeamGenerationNode({ session: team, source: { ...roleVideoSource, metadata: { ...roleVideoSource.metadata, videoReferenceOrder: ["role-a"] } }, mode: "video", prompt: rolePrompt, config, nodes: videoNodes, connections: videoEdges, previousMayRetry: false })).toThrow("需要参考生视频模式");

        const video = createCanvasNode(CanvasNodeType.Video, { x: 0, y: 0 }, { model: config.videoModel, seconds: "5", generateAudio: "true" });
        const videoTarget = prepareTeamGenerationNode({ session: team, source: video, mode: "video", prompt: "test", config, nodes: [video], connections: [], previousMayRetry: false });
        expect(videoTarget.nodes[0].metadata).toMatchObject({ model: "fixture::video", seconds: "5", generateAudio: "true" });
        const storyboardVideo = { ...video, metadata: { ...video.metadata, videoEditOperation: "text_to_video" as const } };
        const storyboardTarget = prepareTeamGenerationNode({ session: team, source: storyboardVideo, mode: "video", prompt: "test", config, nodes: [storyboardVideo], connections: [], previousMayRetry: false });
        expect(storyboardTarget.nodeId).toBe(storyboardVideo.id);
        expect(storyboardTarget.nodes[0].metadata?.videoEditOperation).toBeUndefined();
        expect(storyboardVideo.metadata.videoEditOperation).toBe("text_to_video");
        verifyTeamGenerationQuote({ ...quote(storyboardTarget.nodeId), pricing: { ...quote().pricing, modelKey: config.videoModel, kind: "video", generateAudio: true } }, { mode: "video", modelKey: config.videoModel, references: storyboardTarget.references, nodes: storyboardTarget.nodes });
        expect(() => prepareTeamGenerationNode({ session: team, source: { ...storyboardVideo, metadata: { ...storyboardVideo.metadata, videoEditOperation: "image_to_video", videoStartFrameNodeId: "frame" } }, mode: "video", prompt: "test", config, nodes: [storyboardVideo], connections: [], previousMayRetry: false })).toThrow("视频关键帧尚未保存");
        const audio = createCanvasNode(CanvasNodeType.Audio, { x: 0, y: 0 }, { model: config.audioModel, audioVoice: "voice" });
        const audioTarget = prepareTeamGenerationNode({ session: team, source: audio, mode: "audio", prompt: "test", config, nodes: [audio], connections: [], previousMayRetry: false });
        expect(audioTarget.nodes[0].metadata).toMatchObject({ model: "fixture::audio", audioVoice: "voice", audioFormat: "mp3" });
        expect(() => prepareTeamGenerationNode({ session: team, source: { ...audio, metadata: { ...audio.metadata, audioInstructions: "unsupported" } }, mode: "audio", prompt: "test", config, nodes: [audio], connections: [], previousMayRetry: false })).toThrow("不支持");
        expect(() => prepareTeamGenerationNode({ session: team, source: image, mode: "image", prompt: "@[asset:private]", config, nodes: [image], connections: [], previousMayRetry: false })).toThrow("尚未核对");
        await estimateGenerationCost([]);
        expect((await queryGenerationTask("task")).status).toBe("running");
        expect((await cancelGenerationTask("task")).status).toBe("cancelled");
        await expect(recoverTask("task")).rejects.toThrow("暂不能取回");
        state = { ...state, charge: { ...state.charge, status: "settled" }, taskStatus: "succeeded", outcome: { phase: "retrievable", regenerate: "blocked", reason: "delivery_pending" } };
        expect((await recoverTask("task")).outcome?.phase).toBe("fetching");
        await expect(retryGenerationTask("task")).rejects.toThrow("重新报价");
        expect(paths.every((path) => path.startsWith("/team/"))).toBe(true);
        expect(paths.filter((path) => path.endsWith("recover-delivery"))).toHaveLength(1);
    } finally {
        useCanvasStore.setState({ projects: previousProjects });
        endTeamCanvasSession(team);
        apiClient.defaults.adapter = previousAdapter;
    }
});

test("team video preparation uses and confirms versioned fixed audio defaults", async () => {
    const previousAdapter = apiClient.defaults.adapter;
    const video = (supported: boolean, defaultValue: boolean) => ({ ...defaultVideoCapabilityConfig("video-generations-json", "fixture"), generateAudio: { supported, default: defaultValue } });
    const definitions = [
        { modelKey: "beeftv::fixed-on", supported: false, defaultValue: true, version: "v1", input: "false", expected: "true" },
        { modelKey: "fixture::switchable", supported: true, defaultValue: false, version: undefined, input: undefined, expected: "true" },
        { modelKey: "fixture::unpriced-sound", supported: true, defaultValue: true, version: undefined, input: undefined, expected: "false" },
        { modelKey: "fixture::silent", supported: false, defaultValue: false, version: undefined, input: undefined, expected: "false" },
        { modelKey: "beeftv::fixed-off", supported: false, defaultValue: false, version: "v1", input: "true", expected: "false" },
        { modelKey: "beeftv::selectable", supported: true, defaultValue: true, version: "v1", input: "false", expected: "false" },
        { modelKey: "beeftv::legacy", supported: false, defaultValue: true, version: undefined, input: "false", expected: "false" },
        { modelKey: "fixture::direct", supported: false, defaultValue: true, version: "v1", input: "false", expected: "false" },
    ];
    apiClient.defaults.adapter = async (request) => {
        const path = request.url || "";
        const data = path === "/team/models" ? { models: definitions.map((item) => ({ modelKey: item.modelKey, displayName: item.modelKey, capability: "video", protocol: "video-generations-json", videoCapabilitiesVersion: item.version, capabilityConfig: { version: 1, video: video(item.supported, item.defaultValue) } })) }
            : path === "/team/point-rates" ? definitions.map((item) => ({ modelKey: item.modelKey, resolution: "720p", pointsPerSecond: 3, allowGenerateAudio: item.modelKey !== "fixture::unpriced-sound" }))
            : path === "/team/image-point-rates" || path === "/team/audio-point-rates" ? [] : undefined;
        if (!data) throw new Error(`Unexpected route ${path}`);
        return { config: request, data: { code: 0, data }, headers: {}, status: 200, statusText: "OK" };
    };
    const team = startTeamCanvasSession(session.auth, "canvas");
    try {
        await loadTeamCanvasCatalog(team);
        const config = teamCanvasModelConfig(teamCanvasCatalog(team));
        expect(config.videoGenerateAudio).toBe("true");
        expect(config.channels.find((item) => item.id === "beeftv")?.modelProfiles?.[0].videoCapabilitiesVersion).toBe("v1");
        for (const item of definitions) {
            const source = createCanvasNode(CanvasNodeType.Video, { x: 0, y: 0 }, { model: item.modelKey, generateAudio: item.input });
            const prepared = prepareTeamGenerationNode({ session: team, source, mode: "video", prompt: "fixture prompt", config, nodes: [source], connections: [], previousMayRetry: false });
            const node = prepared.nodes.find((candidate) => candidate.id === prepared.nodeId)!;
            expect(node.metadata?.generateAudio).toBe(item.expected);
            const priced: TeamGenerationQuote = { ...quote(node.id), pricing: { ...quote().pricing, modelKey: item.modelKey, kind: "video", generateAudio: item.expected === "true" } };
            const expectation = { mode: "video" as const, modelKey: item.modelKey, references: prepared.references, nodes: prepared.nodes };
            expect(() => verifyTeamGenerationQuote(priced, expectation)).not.toThrow();
            expect(() => verifyTeamGenerationQuote({ ...priced, pricing: { ...priced.pricing, generateAudio: item.expected !== "true" } }, expectation)).toThrow("声音设置");
        }
    } finally {
        endTeamCanvasSession(team);
        apiClient.defaults.adapter = previousAdapter;
    }
});

test("团队视频生成未显式修改节点参数时，沿用界面显示的默认清晰度和比例而非回退到首条定价", async () => {
    const previousAdapter = apiClient.defaults.adapter;
    const capabilityConfig = defaultVideoCapabilityConfig("newapi-channel-2", "fixture-video");
    capabilityConfig.ratios = ["16:9", "9:16"];
    capabilityConfig.defaultRatio = "9:16";
    capabilityConfig.resolutions = ["480p", "720p"];
    capabilityConfig.defaultResolution = "720p";

    let allowPortrait720 = true;
    apiClient.defaults.adapter = async (request) => {
        const path = request.url || "";
        const data = path === "/team/models"
            ? { models: [{ modelKey: "custom::fixture-video", displayName: "Fixture Video", capability: "video", protocol: "newapi-channel-2", capabilityConfig }] }
            : path === "/team/point-rates"
                ? [
                    { modelKey: "custom::fixture-video", resolution: "480p", pointsPerSecond: 13, allowPortrait: true, allowGenerateAudio: true },
                    { modelKey: "custom::fixture-video", resolution: "720p", pointsPerSecond: 27, allowPortrait: allowPortrait720, allowGenerateAudio: true },
                ]
                : path === "/team/image-point-rates" || path === "/team/audio-point-rates"
                    ? []
                    : undefined;
        if (!data) throw new Error(`Unexpected route ${path}`);
        return { config: request, data: { code: 0, data }, headers: {}, status: 200, statusText: "OK" };
    };

    const runCase = async (portraitAllowed: boolean) => {
        allowPortrait720 = portraitAllowed;
        const team = startTeamCanvasSession(session.auth, "canvas");
        try {
            await loadTeamCanvasCatalog(team);
            const config = { ...teamCanvasModelConfig(teamCanvasCatalog(team)), size: "9:16", vquality: "720p", videoSeconds: "10" };
            const source = createCanvasNode(CanvasNodeType.Video, { x: 0, y: 0 }, { model: "custom::fixture-video", seconds: "10" });
            delete source.metadata?.vquality;
            delete source.metadata?.size;
            const prepared = prepareTeamGenerationNode({ session: team, source, mode: "video", prompt: "fixture prompt", config, nodes: [source], connections: [], previousMayRetry: false });
            return prepared.nodes.find((node) => node.id === prepared.nodeId)!;
        } finally {
            endTeamCanvasSession(team);
        }
    };

    try {
        const portraitNode = await runCase(true);
        expect(portraitNode.metadata?.vquality).toBe("720p");
        expect(portraitNode.metadata?.size).toBe("9:16");

        const landscapeFallbackNode = await runCase(false);
        expect(landscapeFallbackNode.metadata?.vquality).toBe("720p");
        expect(landscapeFallbackNode.metadata?.size).toBe("16:9");
    } finally {
        apiClient.defaults.adapter = previousAdapter;
    }
});
