import { localForageStorageForScope, localForageInstance, APP_STATE_STORE_NAME } from "@/lib/localforage-storage";
import { setActiveUserScope } from "@/lib/user-scope";
import type { TeamArtCritiqueDelivery } from "@/services/api/team-art-critique";
import { teamArtCritiqueDeliveryStorage } from "@/services/team-art-critique-run";
import { endTeamCanvasSession, startTeamCanvasSession } from "@/services/team-canvas-session";

const auth = (token: string) => ({ session: token, member: { id: "member", teamId: "team", login: "fixture", displayName: "测试", role: "editor" as const, active: true } });
let session = startTeamCanvasSession(auth("fixture-one"), "canvas");
setActiveUserScope(session.scope);

function deferred() {
    let resolve!: () => void;
    const promise = new Promise<void>(done => { resolve = done; });
    return { promise, resolve };
}

type Gate = { started: ReturnType<typeof deferred>; release: ReturnType<typeof deferred> };
let writeGate: Gate | undefined;
let readGate: Gate | undefined;
let activeWrite: Gate | undefined;
let activeRead: Gate | undefined;
let operation: Promise<string> | undefined;
let competing: Promise<string> | undefined;
const result = (promise: Promise<void>) => promise.then(() => "ok", (error: unknown) => error instanceof Error ? `${error.name}:${error.message}` : String(error));
const journal = teamArtCritiqueDeliveryStorage(scope => {
    const storage = localForageStorageForScope(scope);
    return {
        async getItem(key) {
            const gate = readGate;
            readGate = undefined;
            if (gate) { activeRead = gate; gate.started.resolve(); await gate.release.promise; }
            return storage.getItem(key);
        },
        async setItem(key, value) {
            const gate = writeGate;
            writeGate = undefined;
            if (gate) { activeWrite = gate; gate.started.resolve(); await gate.release.promise; }
            await storage.setItem(key, value);
        },
        removeItem: key => storage.removeItem(key),
    };
});
function delivery(runId: string): TeamArtCritiqueDelivery {
    return { runId, canvasId: "canvas", canvasRevision: 1, nodeId: "critique", sourceNodeId: "source", resourceId: "image", contentSha256: "a".repeat(64), state: { schemaVersion: 1, status: "completed", sourceNodeId: "source", sourceFingerprint: "fixture", lastRunId: runId, report: { schemaVersion: 1, sourceFingerprint: "fixture", summary: "浏览器合成报告", strengths: [], issues: [], createdAt: "2026-01-01T00:00:00Z" } } };
}
const harness = {
    async beginWrite() {
        const gate = { started: deferred(), release: deferred() };
        writeGate = gate;
        operation = result(journal.save(session, delivery("run")));
        await gate.started.promise;
        return true;
    },
    switchAwayBack() {
        setActiveUserScope("other-scope");
        setActiveUserScope(session.scope);
    },
    beginCompetingWrite() { competing = result(journal.save(session, delivery("other-run"))); },
    releaseWrite() { activeWrite?.release.resolve(); },
    async writeResults() { return [await operation, await competing]; },
    async beginAck() {
        const gate = { started: deferred(), release: deferred() };
        readGate = gate;
        operation = result(journal.acknowledge(session, "critique", "run"));
        await gate.started.promise;
        return true;
    },
    relogin() { endTeamCanvasSession(session); session = startTeamCanvasSession(auth("fixture-two"), "canvas"); setActiveUserScope(session.scope); },
    releaseRead() { activeRead?.release.resolve(); },
    async ackResult() { return operation; },
    load() { return journal.load(session, "critique"); },
    acknowledge() { return journal.acknowledge(session, "critique", "run"); },
    async stored() {
        const keys = await localForageInstance(APP_STATE_STORE_NAME).keys();
        return { keys, localStorage: Object.values(window.localStorage).join("|") };
    },
};
Object.assign(window, { __artCritiqueScopeHarness: harness });
document.getElementById("root")!.textContent = "作用域测试已就绪";
