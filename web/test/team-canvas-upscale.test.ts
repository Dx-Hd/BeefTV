import { describe, expect, test } from "bun:test";
import { ApiError } from "../src/services/api/request";
import type { TeamCanvas } from "../src/services/api/team-member";
import type { TeamUpscaleCharge, TeamUpscaleQuote, TeamUpscaleRequest } from "../src/services/api/team-upscale";
import type { TeamCanvasSession } from "../src/services/team-canvas-session";
import { createTeamUpscaleCoordinator, teamUpscaleIntentKey, type UpscalePorts, type UpscaleSharedCoordinator } from "../src/services/team-canvas-upscale";

const session = { canvasId: "canvas", scope: "fixture", auth: { session: "token", member: { id: "member", teamId: "team", active: true, role: "editor" } } } as TeamCanvasSession;
const target = { canvasId: "canvas", processorNodeId: "processor", sourceNodeId: "source", outputNodeId: "output", revision: 3 };
const quote: TeamUpscaleQuote = { canvasId: "canvas", processorNodeId: "processor", sourceNodeId: "source", outputNodeId: "output", canvasRevision: 3, modelKey: "beeftv::fixture", quoteHash: "a".repeat(64), pricing: { rateRevision: 2, mediaType: "image", mode: "precision", model: "fixture", scale: 2, outputFormat: "png", sourceWidth: 2, sourceHeight: 2, maxSourcePixels: 4, pointsPerUnit: 8, points: 8 } };

function fixture() {
    const memory = new Map<string, unknown>();
    const calls: string[] = [];
    let receipt: TeamUpscaleCharge | undefined;
    let current = session;
    let lose = false;
    let invalidCanvas = false;
    let otherPending = false;
    let syncError: unknown;
    let id = 0;
    let busy = false;
    const shared: UpscaleSharedCoordinator = {
        exclusive: async (_session, action) => {
            if (busy) throw new Error("shared busy");
            busy = true;
            try { return await action(); } finally { busy = false; }
        },
        assertNoOtherPending: async () => { if (otherPending) throw new Error("其他生成待确认"); },
    };
    const ports: UpscalePorts = {
        read: async key => memory.get(key),
        write: async (key, value) => { calls.push("write"); memory.set(key, structuredClone(value)); },
        remove: async key => { calls.push("remove"); memory.delete(key); },
        check: value => { if (value !== current) throw new Error("团队已切换"); },
        createId: () => { calls.push("id"); return `op-${++id}`; },
        quote: async () => { calls.push("quote"); return quote; },
        submit: async (_token, request: TeamUpscaleRequest) => {
            calls.push(`submit:${request.operationId}`);
            receipt = { id: "charge", teamId: "team", memberId: "member", canvasId: "canvas", nodeId: "output", taskId: "task", kind: "upscale", modelKey: "beeftv::fixture", points: 8, status: "reserved", canvasRevision: 3, rateRevision: 2 };
            if (lose) { lose = false; throw new Error("response lost"); }
            return { charge: receipt, replayed: false };
        },
        find: async (_token, operationId) => { calls.push(`find:${operationId}`); if (!receipt) throw new ApiError("not found", { status: 404 }); return { charge: receipt }; },
        canvas: async () => {
            if (syncError) throw syncError;
            return { id: "canvas", nodes: invalidCanvas ? [] : [{ id: "output", type: "image", metadata: { taskId: "task" } }] } as TeamCanvas;
        },
    };
    const coordinator = createTeamUpscaleCoordinator(shared, ports);
    const input = { prepare: async () => { calls.push("prepare"); return target; }, confirm: async () => { calls.push("confirm"); return true; }, unchanged: () => true, sync: async () => { calls.push("sync"); } };
    return { memory, calls, ports, coordinator, input, lose: () => { lose = true; }, switchTo: (value: TeamCanvasSession) => { current = value; }, invalidateCanvas: () => { invalidCanvas = true; }, blockOther: () => { otherPending = true; }, syncFail: (value: unknown) => { syncError = value; } };
}

describe("team upscale coordinator", () => {
    test("confirms points before saving and submitting once", async () => {
        const f = fixture();
        expect(await f.coordinator.generate(session, f.input)).toEqual({ recovered: false, submitted: true });
        expect(f.calls).toEqual(["prepare", "quote", "confirm", "id", "write", "submit:op-1", "sync", "remove"]);
        expect(f.memory.size).toBe(0);
    });
    test("video pricing is confirmed with its inspected duration and matching media type", async () => {
        const f = fixture();
        const videoQuote: TeamUpscaleQuote = { ...quote, pricing: { ...quote.pricing, mediaType: "video", durationMs: 1400, outputFormat: "mp4" } };
        f.ports.quote = async () => videoQuote;
        const input = { ...f.input, prepare: async () => ({ ...target, mediaType: "video" as const }), confirm: async (value: TeamUpscaleQuote) => { expect(value.pricing.durationMs).toBe(1400); return true; } };
        expect(await f.coordinator.generate(session, input)).toEqual({ recovered: false, submitted: true });
        expect(f.calls.filter(value => value.startsWith("submit:"))).toEqual(["submit:op-1"]);
        const invalid = fixture();
        invalid.ports.quote = async () => ({ ...videoQuote, pricing: { ...videoQuote.pricing, durationMs: undefined } });
        await expect(invalid.coordinator.generate(session, input)).rejects.toThrow("报价不完整");
        expect(invalid.calls.some(value => value.startsWith("submit:"))).toBe(false);
        const wrongKind = fixture();
        wrongKind.ports.quote = async () => quote;
        await expect(wrongKind.coordinator.generate(session, input)).rejects.toThrow("报价不完整");
        expect(wrongKind.calls.some(value => value.startsWith("submit:"))).toBe(false);
    });
    test("a quote modified during confirmation cannot be sent", async () => {
        const f = fixture();
        const original = structuredClone(quote);
        f.ports.quote = async () => original;
        await expect(f.coordinator.generate(session, { ...f.input, confirm: async value => { value.pricing.points++; return true; } })).rejects.toThrow("报价已变化");
        expect(f.calls.some(value => value.startsWith("submit:"))).toBe(false);
        expect(f.memory.size).toBe(0);
    });
    test("lost response uses only the original operation lookup", async () => {
        const f = fixture();
        f.lose();
        await expect(f.coordinator.generate(session, f.input)).rejects.toThrow("尚未确认");
        expect(f.memory.has(teamUpscaleIntentKey(session))).toBe(true);
        expect(await f.coordinator.restore(session, f.input.sync)).toBe(true);
        expect(f.calls.filter(value => value.startsWith("submit:"))).toEqual(["submit:op-1"]);
        expect(f.calls.filter(value => value.startsWith("find:"))).toEqual(["find:op-1"]);
        expect(f.memory.size).toBe(0);
    });
    test("a missing original receipt remains pending without POST", async () => {
        const f = fixture();
        f.lose();
        await expect(f.coordinator.generate(session, f.input)).rejects.toThrow();
        f.ports.find = async () => { throw new ApiError("missing", { status: 404 }); };
        await expect(f.coordinator.restore(session, f.input.sync)).rejects.toThrow("暂勿重复提交");
        expect(f.calls.filter(value => value.startsWith("submit:"))).toEqual(["submit:op-1"]);
        expect(f.memory.size).toBe(1);
    });
    test("canvas read failure after acceptance never discards the original intent", async () => {
        const f = fixture();
        f.syncFail(new ApiError("bad response", { status: 400 }));
        await expect(f.coordinator.generate(session, f.input)).rejects.toThrow("尚未确认");
        expect(f.memory.size).toBe(1);
        expect(f.calls.filter(value => value.startsWith("submit:"))).toEqual(["submit:op-1"]);
    });
    test("cancellation and other pending operations never send", async () => {
        const f = fixture();
        expect(await f.coordinator.generate(session, { ...f.input, confirm: async () => false })).toEqual({ recovered: false, submitted: false });
        f.blockOther();
        await expect(f.coordinator.generate(session, f.input)).rejects.toThrow("其他生成待确认");
        expect(f.calls.some(value => value.startsWith("submit:"))).toBe(false);
        expect(f.memory.size).toBe(0);
    });
    test("member change during submission leaves the original intent intact", async () => {
        const f = fixture();
        const original = f.ports.submit;
        f.ports.submit = async (...args) => { const result = await original(...args); f.switchTo({ ...session }); return result; };
        await expect(f.coordinator.generate(session, f.input)).rejects.toThrow("尚未确认");
        expect(f.memory.has(teamUpscaleIntentKey(session))).toBe(true);
        expect(f.calls.filter(value => value.startsWith("submit:"))).toEqual(["submit:op-1"]);
    });
    test("unbound canvas cannot consume a valid receipt", async () => {
        const f = fixture();
        f.invalidateCanvas();
        await expect(f.coordinator.generate(session, f.input)).rejects.toThrow("尚未确认");
        expect(f.memory.size).toBe(1);
    });
    for (const stage of ["find", "canvas", "sync", "remove"] as const) {
        test(`switching away and back during ${stage} preserves the original operation`, async () => {
            const f = fixture();
            f.lose();
            await expect(f.coordinator.generate(session, f.input)).rejects.toThrow();
            const controller = new AbortController();
            let epoch = 0;
            const captured = epoch;
            const assertCurrent = () => { if (epoch !== captured) throw new DOMException("Aborted", "AbortError"); };
            let enter!: () => void;
            let release!: () => void;
            const entered = new Promise<void>(resolve => { enter = resolve; });
            const gate = new Promise<void>(resolve => { release = resolve; });
            const pause = async () => { enter(); await gate; };
            const find = f.ports.find;
            const canvas = f.ports.canvas;
            if (stage === "find") f.ports.find = async (...args) => { const result = await find(...args); await pause(); return result; };
            if (stage === "canvas") f.ports.canvas = async (...args) => { const result = await canvas(...args); await pause(); return result; };
            if (stage === "remove") f.ports.remove = async (key, _intent, check, signal) => { await pause(); signal?.throwIfAborted(); check(); f.memory.delete(key); };
            const sync = async () => { if (stage === "sync") await pause(); };
            const recovery = f.coordinator.restore(session, sync, { signal: controller.signal, assertCurrent });
            await entered;
            epoch += 1;
            controller.abort();
            epoch += 1;
            release();
            await expect(recovery).rejects.toThrow();
            expect(f.memory.has(teamUpscaleIntentKey(session))).toBe(true);
            expect(f.calls.filter(value => value.startsWith("submit:"))).toEqual(["submit:op-1"]);
        });
    }
});
