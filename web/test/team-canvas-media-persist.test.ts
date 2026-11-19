import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import type { InternalAxiosRequestConfig } from "axios";

import {
    CanvasMediaReadbackConflictError,
    CanvasMediaReadbackUnconfirmedError,
    persistOwnedCanvasMediaNodes,
    readSavedCanvasMediaProject,
    readTeamCanvasMediaProject,
    type PersistOwnedCanvasMediaNodesDeps,
} from "@/lib/canvas/canvas-media-persist";
import { apiClient, ApiError } from "@/services/api/request";
import { endTeamCanvasSession, getTeamCanvasSession, startTeamCanvasSession } from "@/services/team-canvas-session";
import { CanvasNodeType, type CanvasNodeData } from "@/types/canvas";

const previousAdapter = apiClient.defaults.adapter;
const member = { id: "member-a", teamId: "team-a", login: "fixture", displayName: "Fixture", role: "editor" as const, active: true };
const media: CanvasNodeData = {
    id: "result", type: CanvasNodeType.Image, title: "Result", position: { x: 0, y: 0 }, width: 16, height: 16,
    metadata: { content: "/api/team/resources/image-a/file", storageKey: "resource:image-a" },
};
const assetIds = new Map([["result", "asset-a"]]);
let session: ReturnType<typeof startTeamCanvasSession>;
let remote: { id: string; title: string; revision: number; nodes: CanvasNodeData[]; connections: [] };
let requests: string[];

function envelope(config: InternalAxiosRequestConfig, data: unknown) {
    return { config, status: 200, statusText: "OK", headers: {}, data: { code: 0, data, msg: "ok" } };
}

function deps(overrides: Partial<PersistOwnedCanvasMediaNodesDeps> = {}): PersistOwnedCanvasMediaNodesDeps {
    return {
        ensureCanvasNodeAsset: async () => ({ assetId: "asset-a", created: true, linkedToProject: false, confirmed: true }),
        getStoredProject: () => ({ nodes: [], connections: [] }),
        hasProject: () => true,
        updateProject: () => undefined,
        flushPersistence: async () => undefined,
        setNodes: () => undefined,
        getLiveProjectId: () => "canvas-a",
        getLiveNodes: () => [],
        getLiveConnections: () => [],
        isLocalWorkspace: () => true,
        ...overrides,
    };
}

beforeEach(() => {
    session = startTeamCanvasSession({ session: "fixture-session", member }, "canvas-a");
    remote = { id: "canvas-a", title: "Fixture", revision: 4, nodes: [{ ...media, metadata: { ...media.metadata, assetId: "asset-a" } }], connections: [] };
    requests = [];
    apiClient.defaults.adapter = async (config) => {
        requests.push(`${config.method} ${config.url}`);
        expect(config.headers.get("Authorization")).toBe("Bearer fixture-session");
        if (config.method !== "get" || config.url !== "/team/canvases/canvas-a") throw new Error("unexpected fixture request");
        return envelope(config, structuredClone(remote));
    };
});

afterEach(() => {
    const current = getTeamCanvasSession();
    if (current) endTeamCanvasSession(current);
    apiClient.defaults.adapter = previousAdapter;
});

describe("team media readback", () => {
    test("personal readback keeps the existing canvas endpoint and cancellation signal", async () => {
        endTeamCanvasSession(session);
        const controller = new AbortController();
        apiClient.defaults.adapter = async (config) => {
            requests.push(`${config.method} ${config.url}`);
            expect(config.signal).toBe(controller.signal);
            return envelope(config, { project: { nodes: [media] } });
        };
        const saved = await readSavedCanvasMediaProject("personal canvas", undefined, 0, [media], assetIds, controller.signal);
        expect(saved.nodes).toEqual([media]);
        expect(requests).toEqual(["get /canvas-projects/personal%20canvas"]);
    });

    test("switching to a team during personal readback abandons the personal response", async () => {
        endTeamCanvasSession(session);
        let release!: () => void;
        let started!: () => void;
        const entered = new Promise<void>((resolve) => { started = resolve; });
        const gate = new Promise<void>((resolve) => { release = resolve; });
        apiClient.defaults.adapter = async (config) => { started(); await gate; return envelope(config, { project: { nodes: [media] } }); };
        const pending = readSavedCanvasMediaProject("canvas-a", undefined, 0, [media], assetIds);
        await entered;
        session = startTeamCanvasSession({ session: "replacement-session", member }, "canvas-a");
        release();
        await expect(pending).rejects.toMatchObject({ name: "AbortError" });
    });

    test("uses the authenticated team canvas and confirms the committed resource and asset at a later revision", async () => {
        remote.revision = 5;
        const saved = await readTeamCanvasMediaProject(session, "canvas-a", 4, [media], assetIds);
        expect(saved.revision).toBe(5);
        expect(saved.nodes[0].metadata?.assetId).toBe("asset-a");
        expect(requests).toEqual(["get /team/canvases/canvas-a"]);
    });

    test("a stale read or failed response remains unconfirmed", async () => {
        remote.revision = 3;
        await expect(readTeamCanvasMediaProject(session, "canvas-a", 4, [media], assetIds)).rejects.toBeInstanceOf(CanvasMediaReadbackUnconfirmedError);
        apiClient.defaults.adapter = async () => { throw new Error("fixture read failed"); };
        await expect(readTeamCanvasMediaProject(session, "canvas-a", 4, [media], assetIds)).rejects.toBeInstanceOf(CanvasMediaReadbackUnconfirmedError);
    });

    for (const change of ["missing", "resource", "asset", "type"] as const) {
        test(`rejects ${change} in a current or newer canvas revision`, async () => {
            remote.revision = 5;
            if (change === "missing") remote.nodes = [];
            if (change === "resource") remote.nodes[0].metadata = { ...remote.nodes[0].metadata, storageKey: "resource:other" };
            if (change === "asset") remote.nodes[0].metadata = { ...remote.nodes[0].metadata, assetId: "other" };
            if (change === "type") remote.nodes[0].type = CanvasNodeType.Video;
            await expect(readTeamCanvasMediaProject(session, "canvas-a", 4, [media], assetIds)).rejects.toBeInstanceOf(CanvasMediaReadbackConflictError);
        });
    }

    test("relogin to the same team and canvas abandons the old readback", async () => {
        let release!: () => void;
        let started!: () => void;
        const entered = new Promise<void>((resolve) => { started = resolve; });
        const gate = new Promise<void>((resolve) => { release = resolve; });
        apiClient.defaults.adapter = async (config) => { started(); await gate; return envelope(config, structuredClone(remote)); };
        const pending = readTeamCanvasMediaProject(session, "canvas-a", 4, [media], assetIds);
        await entered;
        endTeamCanvasSession(session);
        session = startTeamCanvasSession({ session: "replacement-session", member }, "canvas-a");
        release();
        await expect(pending).rejects.toMatchObject({ name: "AbortError" });
    });

    test("an accepted save with unavailable readback keeps the uploaded asset and reports uncertainty", async () => {
        let saves = 0;
        let reads = 0;
        const warnings: Array<{ message: string; kind?: string }> = [];
        const result = await persistOwnedCanvasMediaNodes({ canvasId: "canvas-a", mediaNodes: [media] }, deps({
            syncSnapshot: async () => { saves++; },
            readSavedProject: async () => { reads++; throw new CanvasMediaReadbackUnconfirmedError(); },
            warn: (message, kind) => warnings.push({ message, kind }),
        }));
        expect([...result]).toEqual([["result", "asset-a"]]);
        expect(saves).toBe(1);
        expect(reads).toBe(1);
        expect(warnings).toHaveLength(1);
        expect(warnings[0].kind).toBe("readback-unconfirmed");
        expect(warnings[0].message).toContain("回读暂未确认");
        expect(warnings[0].message).toContain("素材已保留");
    });

    test("a rejected CAS preserves the error and never claims a completed readback", async () => {
        let saves = 0;
        let reads = 0;
        const failure = new ApiError("版本冲突", { status: 409 });
        await expect(persistOwnedCanvasMediaNodes({ canvasId: "canvas-a", mediaNodes: [media] }, deps({
            syncSnapshot: async () => { saves++; throw failure; },
            readSavedProject: async () => { reads++; return remote; },
        }))).rejects.toBe(failure);
        expect(saves).toBe(1);
        expect(reads).toBe(0);
    });

    test("ownership loss while binding prevents the canvas snapshot from being written", async () => {
        let active = true;
        let updates = 0;
        const pending = persistOwnedCanvasMediaNodes({ canvasId: "canvas-a", mediaNodes: [media] }, deps({
            ensureCanvasNodeAsset: async () => { active = false; return { assetId: "asset-a", created: true, linkedToProject: false, confirmed: true }; },
            assertOwnership: () => { if (!active) throw new DOMException("Aborted", "AbortError"); },
            updateProject: () => { updates++; },
        }));
        await expect(pending).rejects.toMatchObject({ name: "AbortError" });
        expect(updates).toBe(0);
    });
});
