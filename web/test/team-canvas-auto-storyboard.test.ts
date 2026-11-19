import { describe, expect, test } from "bun:test";
import { ApiError } from "../src/services/api/request";
import { createTeamStoryboardCoordinator, TeamStoryboardPendingError, TeamStoryboardResultError, type TeamStoryboardControls, type TeamStoryboardPorts, type TeamStoryboardQuote, type TeamStoryboardReceipt, type TeamStoryboardStatus } from "../src/services/team-canvas-storyboard";
import type { TeamCanvasSession } from "../src/services/team-canvas-session";

const session = { canvasId: "canvas", scope: "fixture", auth: { session: "fixture-session", member: { id: "member", teamId: "team", active: true, role: "editor" } } } as TeamCanvasSession;
const hash = "a".repeat(64);
const quote: TeamStoryboardQuote = { canvasId: "canvas", nodeId: "script", canvasRevision: 3, contextHash: hash, rowsHash: hash, configRevision: 4, pricing: { modelKey: "fixture::model", kind: "text", rateRevision: 5, points: 7, maxOutputTokens: 100 }, confirmation: hash };

function fixture() {
    const memory = new Map<string, unknown>();
    const calls: string[] = [];
    let current = true;
    let loseResponse = false;
    let state: "received" | "unknown" = "received";
    let applyConflict = false;
    let receipt: TeamStoryboardReceipt | undefined;
    const status = (): TeamStoryboardStatus => ({ receipt: receipt!, taskStatus: state === "unknown" ? "failed" : "succeeded", progress: 100, recoveryState: state, resultAvailable: state === "received", ...(state === "received" ? { resultText: '{"rows":[{"durationSeconds":5}]}' } : {}) });
    const ports: TeamStoryboardPorts = {
        read: async (key) => memory.get(key),
        write: async (key, value) => { calls.push("write"); memory.set(key, structuredClone(value)); },
        remove: async (key) => { calls.push("remove"); memory.delete(key); },
        check: () => { if (!current) throw new Error("会话已切换"); },
        lock: async (_key, action) => action(),
        wait: async () => {},
        createId: () => "operation-1",
        quote: async () => { calls.push("quote"); return quote; },
        submit: async (_session, request) => {
            calls.push("submit");
            receipt = { operationId: request.operationId, canvasId: request.canvasId, nodeId: request.nodeId, taskId: "task-1", points: request.confirmedPoints, status: "settled", appliedRevision: 0 };
            if (loseResponse) throw new Error("response lost");
            return { receipt, replayed: false };
        },
        status: async () => { calls.push("status"); if (!receipt) throw new ApiError("missing", { status: 404 }); return status(); },
        apply: async () => {
            calls.push("apply");
            if (applyConflict) throw new ApiError("changed", { status: 409 });
            receipt = { ...receipt!, appliedRevision: 4 };
            return { receipt, replayed: false };
        },
    };
    const controls: TeamStoryboardControls = {
        signal: new AbortController().signal,
        prepare: async () => { calls.push("prepare"); return { nodeId: "script", revision: 3, modelKey: "fixture::model", maxOutputTokens: 100 }; },
        unchanged: () => true,
        confirm: async (value) => { calls.push("confirm"); expect(value.pricing.points).toBe(7); return true; },
        prepareApply: async () => { calls.push("prepareApply"); return { revision: 3, unchanged: () => true }; },
        sync: async (_receipt, unchanged) => { calls.push("sync"); return unchanged(); },
    };
    return { ports, controls, calls, memory, coordinator: createTeamStoryboardCoordinator(ports), lose() { loseResponse = true; }, switchSession() { current = false; }, restoreSession() { current = true; }, unknown() { state = "unknown"; }, conflict() { applyConflict = true; } };
}

describe("team automatic storyboard coordinator", () => {
    test("confirms authoritative points before persisting and applying the result", async () => {
        const f = fixture();
        expect(await f.coordinator.generate(session, f.controls)).toMatchObject({ state: "applied", recovered: false, receipt: { points: 7, appliedRevision: 4 } });
        expect(f.calls).toEqual(["prepare", "quote", "confirm", "write", "submit", "status", "prepareApply", "apply", "sync", "remove"]);
        expect(f.memory.size).toBe(0);
    });

    test("cancellation, viewer and changed content never submit", async () => {
        const f = fixture();
        f.controls.confirm = async () => false;
        expect(await f.coordinator.generate(session, f.controls)).toMatchObject({ state: "cancelled" });
        expect(f.calls).not.toContain("write");
        f.controls.confirm = async () => true;
        f.controls.unchanged = () => false;
        await expect(f.coordinator.generate(session, f.controls)).rejects.toThrow("已变化");
        const viewer = { ...session, auth: { ...session.auth, member: { ...session.auth.member, role: "viewer" } } } as TeamCanvasSession;
        await expect(f.coordinator.generate(viewer, f.controls)).rejects.toThrow("没有分镜生成权限");
        expect(f.calls).not.toContain("submit");
    });

    test("lost submission response is recovered by lookup without resubmission", async () => {
        const f = fixture();
        f.lose();
        await expect(f.coordinator.generate(session, f.controls)).rejects.toBeInstanceOf(TeamStoryboardPendingError);
        expect(f.memory.size).toBe(1);
        expect(JSON.stringify([...f.memory.values()])).not.toContain("fixture-session");
        expect(await f.coordinator.restore(session, f.controls)).toMatchObject({ state: "applied" });
        expect(f.calls.filter((call) => call === "submit")).toHaveLength(1);
        expect(f.memory.size).toBe(0);
    });

    test("unknown send and changed canvas preserve the original operation and result", async () => {
        const pending = fixture();
        pending.unknown();
        await expect(pending.coordinator.generate(session, pending.controls)).rejects.toBeInstanceOf(TeamStoryboardPendingError);
        expect(pending.calls).not.toContain("apply");
        expect(pending.calls).not.toContain("remove");
        const conflict = fixture();
        conflict.conflict();
        await expect(conflict.coordinator.generate(session, conflict.controls)).rejects.toBeInstanceOf(TeamStoryboardResultError);
        expect(conflict.calls).not.toContain("remove");
        expect(conflict.memory.size).toBe(1);
    });

    test("a session change keeps the journal and never syncs the old result", async () => {
        const f = fixture();
        const submit = f.ports.submit;
        f.ports.submit = async (...args) => { const result = await submit(...args); f.switchSession(); return result; };
        await expect(f.coordinator.generate(session, f.controls)).rejects.toThrow("会话已切换");
        expect(f.memory.size).toBe(1);
        expect(f.calls).not.toContain("sync");
        f.restoreSession();
        expect(await f.coordinator.restore(session, f.controls)).toMatchObject({ state: "applied" });
        expect(f.calls.filter((call) => call === "submit")).toHaveLength(1);
    });
});
