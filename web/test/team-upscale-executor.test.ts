import { afterEach, describe, expect, test } from "bun:test";
import { createDefaultUpscaleSettings } from "../src/lib/canvas/canvas-upscale";
import { setActiveUserScope } from "../src/lib/user-scope";
import { executeTeamUpscale, executeTeamUpscaleBatch, type TeamUpscaleBatchExecutionInput, type TeamUpscaleBatchExecutionPorts, type TeamUpscaleExecutionInput, type TeamUpscaleExecutionPorts } from "../src/pages/canvas/team-upscale-executor";
import type { TeamSession } from "../src/services/api/team-member";
import { endTeamCanvasSession, startTeamCanvasSession, type TeamCanvasSession } from "../src/services/team-canvas-session";
import { CanvasNodeType, type CanvasConnection, type CanvasNodeData } from "../src/types/canvas";

let active: TeamCanvasSession | undefined;
afterEach(() => { if (active) endTeamCanvasSession(active); active = undefined; setActiveUserScope("guest", { persist: false }); });

function fixture(behavior: "cancel" | "chat" | "pending" | "switch") {
    const auth = { session: "fixture", member: { id: "member", teamId: "team", role: "editor", active: true, login: "fixture", displayName: "fixture" } } as TeamSession;
    const session = startTeamCanvasSession(auth, "canvas");
    active = session;
    setActiveUserScope(session.scope, { persist: false });
    const source: CanvasNodeData = { id: "source", type: CanvasNodeType.Image, title: "图片", position: { x: 0, y: 0 }, width: 100, height: 100, metadata: { storageKey: "resource:fixture" } };
    const processor: CanvasNodeData = { id: "processor", type: CanvasNodeType.Upscale, title: "超分", position: { x: 150, y: 0 }, width: 100, height: 100, metadata: { upscale: createDefaultUpscaleSettings() } };
    const nodesRef = { current: [source, processor] }, connectionsRef: { current: CanvasConnection[] } = { current: [{ id: "edge", fromNodeId: "source", toNodeId: "processor" }] };
    let chats: unknown[] = [], pending = false;
    const writes: unknown[] = [];
    const readLive = () => ({ nodes: nodesRef.current, connections: connectionsRef.current, chatSessions: chats, activeChatId: null }) as TeamUpscaleExecutionInput["readLiveCanvasContent"] extends () => infer T ? T : never;
    const deps = {
        generate: async (_session: TeamCanvasSession, input: Parameters<TeamUpscaleExecutionPorts["generate"]>[1]) => {
            await input.prepare();
            if (behavior === "chat") chats = [{ id: "new-chat", messages: [{ content: "未保存草稿" }] }];
            if (behavior === "pending") pending = true;
            if (behavior === "switch") { setActiveUserScope("other", { persist: false }); setActiveUserScope(session.scope, { persist: false }); input.assertCurrent?.(); }
            if (behavior === "pending" || behavior === "chat") { if (!input.unchanged() || pending) throw new Error("保留原状态"); }
            return { recovered: false, submitted: false };
        },
        persist: async (_id: string, patch: unknown) => { writes.push(structuredClone(patch)); },
        confirmed: async () => ({ ...readLive(), id: "canvas", revision: 3 }),
        pending: async () => pending ? { request: {} } : undefined,
        exclusive: async (_session: TeamCanvasSession, action: () => Promise<unknown>) => action(),
        sync: async () => {},
    } as unknown as TeamUpscaleExecutionPorts;
    const input: TeamUpscaleExecutionInput = { session, processorNodeId: processor.id, sourceNodeId: source.id, nodesRef, connectionsRef, setNodes: () => {}, setConnections: () => {}, readLiveCanvasContent: readLive, saveCanvasProject: async () => true, signal: new AbortController().signal, confirm: async () => false };
    return { deps, input, writes, readLive };
}

describe("team upscale editor ownership", () => {
    test("cancellation removes only the temporary output and preserves the full document", async () => {
        const f = fixture("cancel");
        expect(await executeTeamUpscale(f.input, f.deps)).toEqual({ recovered: false, submitted: false });
        expect(f.writes).toHaveLength(2);
        expect(f.readLive().nodes.map(node => node.id)).toEqual(["source", "processor"]);
        expect(f.readLive().connections.map(edge => edge.id)).toEqual(["edge"]);
        expect((f.writes[1] as { chatSessions: unknown[] }).chatSessions).toEqual([]);
    });
    test("a new chat draft prevents submission and temporary-node cleanup", async () => {
        const f = fixture("chat");
        await expect(executeTeamUpscale(f.input, f.deps)).rejects.toThrow();
        expect(f.writes).toHaveLength(1);
        expect(f.readLive().nodes).toHaveLength(3);
        expect(f.readLive().chatSessions).toHaveLength(1);
    });
    test("an uncertain operation keeps its temporary output", async () => {
        const f = fixture("pending");
        await expect(executeTeamUpscale(f.input, f.deps)).rejects.toThrow();
        expect(f.writes).toHaveLength(1);
        expect(f.readLive().nodes).toHaveLength(3);
    });
    test("switching away and back cannot clean up the previous owner's output", async () => {
        const f = fixture("switch");
        await expect(executeTeamUpscale(f.input, f.deps)).rejects.toThrow();
        expect(f.writes).toHaveLength(1);
        expect(f.readLive().nodes).toHaveLength(3);
    });
});

function batchFixture(behavior: "cancel" | "chat" | "pending" | "switch" | "submit") {
    const base = fixture("cancel");
    const second: CanvasNodeData = { id: "source-2", type: CanvasNodeType.Image, title: "第二张", position: { x: 0, y: 180 }, width: 100, height: 100, metadata: { storageKey: "resource:second" } };
    base.input.nodesRef.current = [...base.input.nodesRef.current, second];
    base.input.connectionsRef.current = [...base.input.connectionsRef.current, { id: "edge-2", fromNodeId: second.id, toNodeId: "processor" }];
    let chats: unknown[] = [], pending = false;
    const readLive = () => ({ ...base.readLive(), chatSessions: chats }) as ReturnType<TeamUpscaleExecutionInput["readLiveCanvasContent"]>;
    const deps = {
        ...base.deps,
        generate: async (_session: TeamCanvasSession, input: Parameters<TeamUpscaleBatchExecutionPorts["generate"]>[1]) => {
            await input.prepare();
            if (behavior === "chat") chats = [{ id: "new-chat", messages: [{ content: "草稿" }] }];
            if (behavior === "pending") pending = true;
            if (behavior === "switch") { setActiveUserScope("other", { persist: false }); setActiveUserScope(base.input.session.scope, { persist: false }); input.assertCurrent?.(); }
            if (behavior === "chat" || behavior === "pending") { if (!input.unchanged() || pending) throw new Error("保留原批次"); }
            return { recovered: false, submitted: behavior === "submit" };
        },
        confirmed: async () => ({ ...readLive(), id: "canvas", revision: 3 }),
        pending: async () => pending ? { kind: "batch" } : undefined,
    } as unknown as TeamUpscaleBatchExecutionPorts;
    const input = { ...base.input, sourceNodeIds: ["source", "source-2"], readLiveCanvasContent: readLive, confirm: async () => false } as TeamUpscaleBatchExecutionInput;
    return { ...base, deps, input, readLive };
}

describe("team batch upscale editor ownership", () => {
    test("cancel removes all temporary outputs without changing chats", async () => {
        const f = batchFixture("cancel");
        expect(await executeTeamUpscaleBatch(f.input, f.deps)).toEqual({ recovered: false, submitted: false });
        expect(f.writes).toHaveLength(2);
        expect(f.readLive().nodes.map(node => node.id)).toEqual(["source", "processor", "source-2"]);
        expect(f.readLive().connections.map(edge => edge.id)).toEqual(["edge", "edge-2"]);
        expect((f.writes[1] as { chatSessions: unknown[] }).chatSessions).toEqual([]);
    });
    test("empty and duplicate selections do not write a canvas", async () => {
        const f = batchFixture("cancel");
        for (const sourceNodeIds of [[], ["source", "source"]]) await expect(executeTeamUpscaleBatch({ ...f.input, sourceNodeIds }, f.deps)).rejects.toThrow("请选择");
        expect(f.writes).toHaveLength(0);
        expect(f.readLive().nodes).toHaveLength(3);
    });
    for (const behavior of ["chat", "pending", "switch"] as const) {
        test(`${behavior} preserves all output nodes`, async () => {
            const f = batchFixture(behavior);
            await expect(executeTeamUpscaleBatch(f.input, f.deps)).rejects.toThrow();
            expect(f.writes).toHaveLength(1);
            expect(f.readLive().nodes).toHaveLength(5);
            if (behavior === "chat") expect(f.readLive().chatSessions).toHaveLength(1);
        });
    }
    test("a submitted batch keeps both output nodes", async () => {
        const f = batchFixture("submit");
        expect(await executeTeamUpscaleBatch(f.input, f.deps)).toEqual({ recovered: false, submitted: true });
        expect(f.writes).toHaveLength(1);
        expect(f.readLive().nodes).toHaveLength(5);
        expect(f.readLive().connections).toHaveLength(4);
    });
});
