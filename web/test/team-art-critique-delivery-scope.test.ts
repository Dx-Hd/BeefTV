import { expect, test } from "bun:test";
import type { StateStorage } from "zustand/middleware";
import { setActiveUserScope } from "../src/lib/user-scope";
import { teamArtCritiqueDeliveryStorage } from "../src/services/team-art-critique-run";
import type { TeamArtCritiqueDelivery } from "../src/services/api/team-art-critique";
import { endTeamCanvasSession, startTeamCanvasSession } from "../src/services/team-canvas-session";

function currentSession(token = "fixture-one") {
    const session = startTeamCanvasSession({ session: token, member: { id: "member", teamId: "team", login: "fixture", displayName: "测试", role: "editor", active: true } }, "canvas");
    setActiveUserScope(session.scope, { persist: false });
    return session;
}

function delivery(runId = "run"): TeamArtCritiqueDelivery {
    return { runId, canvasId: "canvas", canvasRevision: 1, nodeId: "critique", sourceNodeId: "source", resourceId: "image", contentSha256: "a".repeat(64), state: { schemaVersion: 1, status: "completed", sourceNodeId: "source", sourceFingerprint: "fixture", lastRunId: runId, report: { schemaVersion: 1, sourceFingerprint: "fixture", summary: "合成报告", strengths: [], issues: [], createdAt: "2026-01-01T00:00:00Z" } } };
}

function deferred() {
    let resolve!: () => void;
    const promise = new Promise<void>(done => { resolve = done; });
    return { promise, resolve };
}

function storageFixture() {
    const values = new Map<string, string>();
    let waitWrite: { started: ReturnType<typeof deferred>; release: ReturnType<typeof deferred> } | undefined;
    let waitRead: { started: ReturnType<typeof deferred>; release: ReturnType<typeof deferred> } | undefined;
    const storage = (scope: string): StateStorage => ({
        async getItem(key) {
            const gate = waitRead;
            waitRead = undefined;
            if (gate) { gate.started.resolve(); await gate.release.promise; }
            return values.get(JSON.stringify([scope, key])) ?? null;
        },
        async setItem(key, value) {
            const gate = waitWrite;
            waitWrite = undefined;
            if (gate) { gate.started.resolve(); await gate.release.promise; }
            values.set(JSON.stringify([scope, key]), value);
        },
        async removeItem() { throw new Error("不应删除恢复意图"); },
    });
    const pause = (kind: "read" | "write") => {
        const gate = { started: deferred(), release: deferred() };
        if (kind === "read") waitRead = gate; else waitWrite = gate;
        return gate;
    };
    return { values, storage, pause };
}

test("切出再切回期间完成的写入只落原作用域且保留原交付", async () => {
    const session = currentSession();
    try {
        const f = storageFixture();
        const journal = teamArtCritiqueDeliveryStorage(f.storage);
        const gate = f.pause("write");
        const oldWrite = journal.save(session, delivery());
        await gate.started.promise;
        setActiveUserScope("other-scope", { persist: false });
        setActiveUserScope(session.scope, { persist: false });
        const competing = journal.save(session, delivery("other-run"));
        const oldResult = oldWrite.then(() => null, (error: unknown) => error);
        const competingResult = competing.then(() => null, (error: unknown) => error);
        gate.release.resolve();
        const [oldError, competingError] = await Promise.all([oldResult, competingResult]);
        expect(oldError).toMatchObject({ name: "AbortError" });
        expect(competingError).toBeInstanceOf(Error);
        expect((competingError as Error).message).toContain("已有未核对的批改交付");
        expect(await journal.load(session, "critique")).toEqual(delivery());
        expect([...f.values.keys()]).toHaveLength(1);
        expect([...f.values.keys()][0]).toContain(session.scope);
        expect([...f.values.keys()][0]).not.toContain("other-scope");
    } finally { endTeamCanvasSession(session); }
});

test("同成员重登或作用域切换时旧确认不会清除原意图", async () => {
    const session = currentSession();
    const f = storageFixture();
    const journal = teamArtCritiqueDeliveryStorage(f.storage);
    await journal.save(session, delivery());
    const gate = f.pause("read");
    const oldAck = journal.acknowledge(session, "critique", "run");
    await gate.started.promise;
    endTeamCanvasSession(session);
    const replacement = currentSession("fixture-two");
    try {
        gate.release.resolve();
        await expect(oldAck).rejects.toMatchObject({ name: "AbortError" });
        expect(await journal.load(replacement, "critique")).toEqual(delivery());
        await journal.acknowledge(replacement, "critique", "run");
        expect(await journal.load(replacement, "critique")).toBeNull();
        setActiveUserScope("other-scope", { persist: false });
        setActiveUserScope(replacement.scope, { persist: false });
        expect(await journal.load(replacement, "critique")).toEqual(delivery());
        expect(f.values.size).toBe(1);
    } finally { endTeamCanvasSession(replacement); }
});

test("只有当前会话确认回读后才允许替换本地交付意图", async () => {
    const session = currentSession();
    try {
        const f = storageFixture();
        const journal = teamArtCritiqueDeliveryStorage(f.storage);
        await journal.save(session, delivery());
        await expect(journal.save(session, delivery("next"))).rejects.toThrow("已有未核对的批改交付");
        await journal.acknowledge(session, "critique", "run");
        await journal.save(session, delivery("next"));
        expect(await journal.load(session, "critique")).toEqual(delivery("next"));
    } finally { endTeamCanvasSession(session); }
});
