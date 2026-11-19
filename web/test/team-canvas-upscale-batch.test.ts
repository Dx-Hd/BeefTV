import { describe, expect, test } from "bun:test";
import { ApiError, apiClient } from "../src/services/api/request";
import { UPSCALE_ESTIMATE_TIMEOUT_MS, UPSCALE_RECOVER_TIMEOUT_MS } from "../src/services/api/media-upscale";
import { findTeamUpscaleBatchByOperation, quoteTeamUpscaleBatch, submitTeamUpscaleBatch } from "../src/services/api/team-upscale";
import type { TeamCanvas } from "../src/services/api/team-member";
import type { TeamUpscaleBatchQuote, TeamUpscaleBatchRequest, TeamUpscaleBatchResult } from "../src/services/api/team-upscale";
import type { TeamCanvasSession } from "../src/services/team-canvas-session";
import { createTeamUpscaleBatchCoordinator, type UpscaleBatchPorts } from "../src/services/team-canvas-upscale-batch";
import { createTeamUpscaleCoordinator, readTeamUpscaleIntentUsing, teamUpscaleIntentKey, type TeamUpscaleIntent, type UpscaleSharedCoordinator } from "../src/services/team-canvas-upscale";

const session = { canvasId: "canvas", scope: "fixture", auth: { session: "token", member: { id: "member", teamId: "team", active: true, role: "editor" } } } as TeamCanvasSession;
const items = [{ processorNodeId: "processor", sourceNodeId: "source-1", outputNodeId: "output-1" }, { processorNodeId: "processor", sourceNodeId: "source-2", outputNodeId: "output-2" }];
const target = { canvasId: "canvas", revision: 3, items };
const quote: TeamUpscaleBatchQuote = { canvasId: "canvas", canvasRevision: 3, totalPoints: 20, items: items.map((item, index) => ({ ...item, canvasId: "canvas", canvasRevision: 3, modelKey: "beeftv::fixture", quoteHash: String(index + 1).repeat(64), pricing: { rateRevision: 2, mediaType: "image", mode: "precision", model: "fixture", scale: 2, outputFormat: "png", sourceWidth: 3, sourceHeight: 2, maxSourcePixels: 6, pointsPerUnit: index ? 12 : 8, points: index ? 12 : 8 } })) };
const single: TeamUpscaleIntent = { teamId: "team", memberId: "member", modelKey: "beeftv::fixture", points: 8, request: { canvasId: "canvas", processorNodeId: "processor", sourceNodeId: "source-1", outputNodeId: "output-1", operationId: "single-op", canvasRevision: 3, rateRevision: 2, quoteHash: "a".repeat(64) } };

function fixture() {
    const memory = new Map<string, unknown>(), calls: string[] = [];
    let receipt: TeamUpscaleBatchResult | undefined;
    let current = session, lose = false, pending = false, busy = false, id = 0;
    const shared: UpscaleSharedCoordinator = {
        exclusive: async (_session, action) => { if (busy) throw new Error("shared busy"); busy = true; try { return await action(); } finally { busy = false; } },
        assertNoOtherPending: async () => { if (pending) throw new Error("其他生成待确认"); },
    };
    const ports: UpscaleBatchPorts = {
        read: async key => memory.get(key),
        write: async (key, value) => { calls.push("write"); memory.set(key, structuredClone(value)); },
        remove: async (key, _intent, check, signal) => { signal?.throwIfAborted(); check(); calls.push("remove"); memory.delete(key); },
        check: value => { if (value !== current) throw new Error("团队已切换"); },
        createId: () => { calls.push("id"); return `batch-${++id}`; },
        quoteBatch: async () => { calls.push("quote"); return structuredClone(quote); },
        submitBatch: async (_token, request: TeamUpscaleBatchRequest) => {
            calls.push(`submit:${request.operationId}`);
            receipt = { points: 20, replayed: false, charges: request.items.map((item, index) => ({ id: `charge-${index}`, teamId: "team", memberId: "member", canvasId: "canvas", nodeId: item.outputNodeId, taskId: `task-${index}`, kind: "upscale", modelKey: "beeftv::fixture", points: index ? 12 : 8, status: "reserved", canvasRevision: 3 + index, rateRevision: 2 })) };
            if (lose) { lose = false; throw new Error("response lost"); }
            return receipt;
        },
        findBatch: async (_token, operationId) => { calls.push(`find:${operationId}`); if (!receipt) throw new ApiError("missing", { status: 404 }); return { ...receipt, replayed: true }; },
        canvas: async () => ({ id: "canvas", nodes: receipt?.charges.map(charge => ({ id: charge.nodeId, type: "image", metadata: { taskId: charge.taskId } })) || [] }) as TeamCanvas,
    };
    const coordinator = createTeamUpscaleBatchCoordinator(shared, ports);
    const input = { prepare: async () => { calls.push("prepare"); return target; }, confirm: async () => { calls.push("confirm"); return true; }, unchanged: () => true, sync: async () => { calls.push("sync"); } };
    return { memory, calls, ports, shared, coordinator, input, lose: () => { lose = true; }, switchTo: (value: TeamCanvasSession) => { current = value; }, blockOther: () => { pending = true; } };
}

describe("team batch upscale coordinator", () => {
    test("batch requests use long media deadlines and recovery only reads the original operation", async () => {
        const original = apiClient.request;
        const requests: Array<{ method?: string; url?: string; timeout?: number }> = [];
        apiClient.request = (async request => {
            requests.push({ method: request.method, url: request.url, timeout: request.timeout });
            return { status: 200, data: { code: 0, data: {} } };
        }) as typeof apiClient.request;
        try {
            await quoteTeamUpscaleBatch("token", "canvas", items);
            await submitTeamUpscaleBatch("token", { operationId: "op", canvasId: "canvas", canvasRevision: 3, items: items.map(item => ({ ...item, rateRevision: 2, quoteHash: "a".repeat(64) })) });
            await findTeamUpscaleBatchByOperation("token", "op/id");
            expect(requests).toEqual([
                { method: "post", url: "/team/upscale/batch/quote", timeout: UPSCALE_ESTIMATE_TIMEOUT_MS * items.length },
                { method: "post", url: "/team/upscale/batch/submit", timeout: UPSCALE_ESTIMATE_TIMEOUT_MS * items.length },
                { method: "get", url: "/team/upscale/batch/by-operation/op%2Fid", timeout: UPSCALE_RECOVER_TIMEOUT_MS },
            ]);
        } finally { apiClient.request = original; }
    });
    test("confirms the total and adopts each original task exactly once", async () => {
        const f = fixture();
        expect(await f.coordinator.generate(session, f.input)).toEqual({ recovered: false, submitted: true });
        expect(f.calls).toEqual(["prepare", "quote", "confirm", "id", "write", "submit:batch-1", "sync", "remove"]);
        expect(f.memory.size).toBe(0);
    });
    test("mixed media quotes must match each selected source in order", async () => {
        const f = fixture();
        const mixed = structuredClone(quote);
        mixed.items[1].pricing = { ...mixed.items[1].pricing, mediaType: "video", durationMs: 1500, outputFormat: "mp4" };
        f.ports.quoteBatch = async () => structuredClone(mixed);
        const input = { ...f.input, prepare: async () => ({ ...target, mediaTypes: ["image", "video"] as Array<"image" | "video"> }), confirm: async (value: TeamUpscaleBatchQuote) => { expect(value.items[1].pricing.durationMs).toBe(1500); return true; } };
        expect(await f.coordinator.generate(session, input)).toEqual({ recovered: false, submitted: true });
        expect(f.calls.filter(value => value.startsWith("submit:"))).toEqual(["submit:batch-1"]);
        const wrong = fixture();
        wrong.ports.quoteBatch = async () => structuredClone(mixed);
        await expect(wrong.coordinator.generate(session, { ...input, prepare: async () => ({ ...target, mediaTypes: ["video", "image"] as Array<"image" | "video"> }) })).rejects.toThrow("报价不完整");
        expect(wrong.calls.some(value => value.startsWith("submit:"))).toBe(false);
    });
    test("empty, duplicate, mismatched and cancelled selections cannot submit", async () => {
        const f = fixture();
        for (const value of [null, { ...target, items: [] }, { ...target, items: [items[0], items[0]] }]) {
            await expect(f.coordinator.generate(session, { ...f.input, prepare: async () => value as typeof target })).rejects.toThrow("目标无效");
        }
        f.ports.quoteBatch = async () => ({ ...quote, totalPoints: 19 });
        await expect(f.coordinator.generate(session, f.input)).rejects.toThrow("报价不完整");
        f.ports.quoteBatch = async () => structuredClone(quote);
        expect(await f.coordinator.generate(session, { ...f.input, confirm: async () => false })).toEqual({ recovered: false, submitted: false });
        expect(f.calls.some(value => value.startsWith("submit:"))).toBe(false);
        expect(f.memory.size).toBe(0);
    });
    test("a lost response and missing receipt only query the original batch", async () => {
        const f = fixture();
        f.lose();
        await expect(f.coordinator.generate(session, f.input)).rejects.toThrow("尚未确认");
        expect(f.memory.has(teamUpscaleIntentKey(session))).toBe(true);
        const find = f.ports.findBatch;
        f.ports.findBatch = async (_token, operationId) => { f.calls.push(`missing:${operationId}`); throw new ApiError("missing", { status: 404 }); };
        await expect(f.coordinator.restore(session, f.input.sync)).rejects.toThrow("暂勿重复提交");
        expect(f.memory.size).toBe(1);
        f.ports.findBatch = find;
        expect(await f.coordinator.restore(session, f.input.sync)).toBe(true);
        expect(f.calls.filter(value => value.startsWith("submit:"))).toEqual(["submit:batch-1"]);
        expect(f.calls.filter(value => value.startsWith("find:") || value.startsWith("missing:"))).toEqual(["missing:batch-1", "find:batch-1"]);
        expect(f.memory.size).toBe(0);
    });
    test("invalid or foreign task receipts cannot clear the intent", async () => {
        for (const bad of ["member", "node", "task", "revision", "total"] as const) {
            const f = fixture(), submit = f.ports.submitBatch;
            f.ports.submitBatch = async (...args) => {
                const result = structuredClone(await submit(...args));
                if (bad === "member") result.charges[1].memberId = "other";
                if (bad === "node") result.charges[1].nodeId = result.charges[0].nodeId;
                if (bad === "task") result.charges[1].taskId = result.charges[0].taskId;
                if (bad === "revision") result.charges[1].canvasRevision = 3;
                if (bad === "total") result.points++;
                return result;
            };
            await expect(f.coordinator.generate(session, f.input)).rejects.toThrow("尚未确认");
            expect(f.memory.size).toBe(1);
            expect(f.calls).not.toContain("sync");
        }
    });
    test("single, batch, normal and text pending states block new work", async () => {
        const f = fixture();
        f.memory.set(teamUpscaleIntentKey(session), single);
        await expect(f.coordinator.generate(session, f.input)).rejects.toThrow("原单项超分");
        expect(await f.coordinator.restore(session, f.input.sync)).toBe(false);
        f.memory.clear();
        f.blockOther();
        await expect(f.coordinator.generate(session, f.input)).rejects.toThrow("其他生成待确认");
        expect(f.calls.some(value => value.startsWith("submit:"))).toBe(false);
        const another = fixture();
        another.lose();
        await expect(another.coordinator.generate(session, another.input)).rejects.toThrow();
        const stored = await readTeamUpscaleIntentUsing(session, another.ports);
        expect(stored?.kind).toBe("batch");
        const singleCoordinator = createTeamUpscaleCoordinator(another.shared, { ...another.ports, quote: async () => { throw new Error("single quote"); }, submit: async () => { throw new Error("single submit"); }, find: async () => { throw new Error("single find"); } });
        await expect(singleCoordinator.generate(session, { prepare: async () => { throw new Error("single prepare"); }, confirm: async () => true, unchanged: () => true, sync: async () => {} })).rejects.toThrow("原批量超分");
        expect(await singleCoordinator.restore(session, async () => {})).toBe(false);
    });
    test("a changed draft before send is cleared without a submission", async () => {
        const f = fixture();
        let checks = 0;
        await expect(f.coordinator.generate(session, { ...f.input, unchanged: () => ++checks < 3 })).rejects.toThrow("画布已变化");
        expect(f.memory.size).toBe(0);
        expect(f.calls.some(value => value.startsWith("submit:"))).toBe(false);
    });
    test("concurrent submits share the same lock", async () => {
        const f = fixture();
        let entered!: () => void, release!: () => void;
        const waiting = new Promise<void>(resolve => { entered = resolve; });
        const gate = new Promise<void>(resolve => { release = resolve; });
        const first = f.coordinator.generate(session, { ...f.input, confirm: async () => { entered(); await gate; return true; } });
        await waiting;
        await expect(f.coordinator.generate(session, f.input)).rejects.toThrow("shared busy");
        release();
        await first;
        expect(f.calls.filter(value => value.startsWith("submit:"))).toEqual(["submit:batch-1"]);
    });
    for (const stage of ["find", "canvas", "sync", "remove"] as const) {
        test(`switching away and back during ${stage} preserves the batch intent`, async () => {
            const f = fixture();
            f.lose();
            await expect(f.coordinator.generate(session, f.input)).rejects.toThrow();
            const controller = new AbortController();
            let epoch = 0;
            const assertCurrent = () => { if (epoch !== 0) throw new DOMException("Aborted", "AbortError"); };
            let enter!: () => void, release!: () => void;
            const entered = new Promise<void>(resolve => { enter = resolve; });
            const gate = new Promise<void>(resolve => { release = resolve; });
            const pause = async () => { enter(); await gate; };
            const find = f.ports.findBatch, canvas = f.ports.canvas, remove = f.ports.remove;
            if (stage === "find") f.ports.findBatch = async (...args) => { const result = await find(...args); await pause(); return result; };
            if (stage === "canvas") f.ports.canvas = async (...args) => { const result = await canvas(...args); await pause(); return result; };
            if (stage === "remove") f.ports.remove = async (...args) => { await pause(); return remove(...args); };
            const recovery = f.coordinator.restore(session, async () => { if (stage === "sync") await pause(); }, { signal: controller.signal, assertCurrent });
            await entered;
            epoch++;
            controller.abort();
            release();
            await expect(recovery).rejects.toThrow();
            expect(f.memory.has(teamUpscaleIntentKey(session))).toBe(true);
            expect(f.calls.filter(value => value.startsWith("submit:"))).toEqual(["submit:batch-1"]);
        });
    }
});
