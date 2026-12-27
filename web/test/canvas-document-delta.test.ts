import { afterEach, expect, mock, test } from "bun:test";
import type { CanvasProject } from "@/stores/canvas/use-canvas-store";
import type { TeamCanvasSession } from "@/services/team-canvas-session";
import { buildCanvasDelta } from "@/services/canvas-document-delta";
import { resetWorkspaceMode, setWorkspaceCapabilitySnapshot } from "@/services/workspace-mode";
import { startTeamCanvasSession, endTeamCanvasSession } from "@/services/team-canvas-session";
import { apiClient } from "@/services/api/request";
import { commitCanvasDocument } from "@/services/api/operations";

const storage = new Map<string, string>();
mock.module("@/lib/localforage-storage", () => ({
    localForageStorageForScope: (scope: string) => ({
        getItem: (key: string) => Promise.resolve(storage.get(scope + key) ?? null),
        setItem: async (key: string, value: string) => { storage.set(scope + key, value); },
    }),
}));
mock.module("@/stores/canvas/use-canvas-store", () => ({ recordCanvasDocumentBase() {} }));
const journal = await import("@/services/canvas-operation-journal");
const previousAdapter = apiClient.defaults.adapter;
const priorWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
let session: TeamCanvasSession | undefined;

function enable() {
    setWorkspaceCapabilitySnapshot({ contractVersion: 1, profile: "local", capabilities: { localAssets: true, providerCalls: true, canvasDelta: true } });
}

function project(n: number): CanvasProject {
    return {
        id: "board", title: "Series", revision: 8, createdAt: "2026-01-01", updatedAt: "2026-01-01", canvasTitle: "First",
        nodes: Array.from({ length: n }, (_, i) => ({ id: "node" + i, type: "image", title: String(i), position: { x: i, y: 0 },
            width: 300, height: 240, metadata: { prompt: "frame ".repeat(130), status: "idle" } })),
        connections: Array.from({ length: n / 2 }, (_, i) => ({ id: "e" + i, fromNodeId: "node" + 2*i, toNodeId: "node" + (2*i+1) })),
        chatSessions: [], activeChatId: null, backgroundMode: "dots", showImageInfo: true, viewport: { x: 0, y: 0, k: 1 }, directorScenes: [],
    } as unknown as CanvasProject;
}

afterEach(() => {
    if (session) endTeamCanvasSession(session);
    session = undefined;
    apiClient.defaults.adapter = previousAdapter;
    if (priorWindow) Object.defineProperty(globalThis, "window", priorWindow);
    else Reflect.deleteProperty(globalThis, "window");
    resetWorkspaceMode();
    journal.resetCanvasOperationJournalMemory();
    storage.clear();
});

test("old servers, creation, unknown baselines and wholesale restore use full commits", () => {
    const a = project(4);
    const next = { ...a, title: "changed" };
    expect(buildCanvasDelta(a, next, 8, false)).toBeUndefined();
    enable();
    expect(buildCanvasDelta(null, next, 0, false)).toBeUndefined();
    expect(buildCanvasDelta(a, next, 9, false)).toBeUndefined();
    expect(buildCanvasDelta(a, { ...a, id: "elsewhere" }, 8, true)).toBeUndefined();
    expect(buildCanvasDelta(a, { ...a, nodes: a.nodes.map(n => ({ ...n, width: 450 })) }, 8, false)).toBeUndefined();
});

test("collection inserts, removal, explicit order, clears and layout data survive a change of viewport", () => {
    enable();
    const before = project(4);
    const after = structuredClone(before);
    after.nodes = [after.nodes[3]!, after.nodes[2]!, after.nodes[0]!];
    after.connections.shift();
    after.viewport.k = 3;
    delete after.canvasTitle;
    after.title = "second";
    expect(buildCanvasDelta(before, after, 8, false)).toEqual({
        nodes: { remove: ["node1"], order: ["node3", "node2", "node0"] },
        connections: { remove: ["e0"] }, unset: ["canvasTitle"], set: { title: "second" },
    });
    after.nodes.push({ ...after.nodes[0]!, id: "node4" });
    const delta = buildCanvasDelta(before, after, 8, false)!;
    expect(delta.nodes?.upsert?.map(n => n.id)).toEqual(["node4"]);
    expect(delta.nodes?.order?.at(-1)).toBe("node4");
});

for (const [count, team] of [[500, false], [1000, true]] as const) {
    test(`one edit of ${count} nodes uses the original operation and bytes after reconnect`, async () => {
        enable();
        if (team) {
            const frame: Record<string, unknown> = { location: { href: "http://127.0.0.1:4318/team.html", origin: "http://127.0.0.1:4318", search: "" } };
            frame.parent = frame;
            Object.defineProperty(globalThis, "window", { value: frame, writable: true, configurable: true });
            session = startTeamCanvasSession({ session: "fixture-session", member: { id: "creator", teamId: "group", displayName: "Creator", role: "editor", active: true, login: "editor" } }, "board");
        }
        const base = project(count);
        const next = structuredClone(base);
        const edit = next.nodes[2]!;
        edit.metadata!.prompt += "sunset";
        const opId = "op-edit";
        const delta = buildCanvasDelta(base, next, 8, team);
        const scope = session?.scope ?? "local";
        const payload = { canvasId: base.id, expectedRevision: 8, document: next, delta };
        await journal.updateCanvasOperationJournal(base.id, scope, j => ({
            ...j, confirmedRevision: 8, confirmedSnapshot: base, inFlight: { operationId: opId, expectedRevision: 8, payload },
        }));
        const sent: string[] = [];
        apiClient.defaults.adapter = async config => {
            expect(config.method).toBe("patch");
            expect(config.url).toBe(team ? "/team/canvases/board" : "/canvas-projects/board");
            if (team) expect(config.headers.get("Authorization")).toBe("Bearer fixture-session");
            sent.push(config.data);
            if (sent.length === 1) throw new Error("response lost");
            return { status: 200, statusText: "OK", config, headers: {}, data: { code: 0, msg: "ok",
                data: { opId, replayed: true, revision: 9, result: { canvasId: "board", revision: 9, title: "Series" } } } };
        };
        async function submit() {
            const pending = (await journal.loadCanvasOperationJournal(base.id, scope)).inFlight!;
            return commitCanvasDocument({ operationId: pending.operationId, ...pending.payload, document: { ...pending.payload.document } });
        }
        await expect(submit()).rejects.toThrow();
        edit.metadata!.prompt = "changed again";
        journal.resetCanvasOperationJournalMemory();
        resetWorkspaceMode();
        expect((await submit()).revision).toBe(9);
        expect(sent.length).toBe(2);
        expect(sent[1]).toBe(sent[0]!);
        const body = JSON.parse(sent[0]!);
        expect(body.delta.nodes.upsert[0].metadata.prompt.endsWith("sunset")).toBe(true);
        expect(body.delta.nodes.upsert).toHaveLength(1);
        expect(body.document).toBeUndefined();
        const full = Buffer.byteLength(JSON.stringify({ opId, params: { canvasId: base.id, expectedRevision: 8, document: next } }));
        expect(Buffer.byteLength(sent[0]!)).toBeLessThan(full / 100);
    });
}
