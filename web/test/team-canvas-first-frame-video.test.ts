import { expect, test } from "bun:test";
import { createCanvasNode, createStoryboardRow } from "../src/lib/canvas/canvas-project-domain";
import { defaultModelCapabilityConfig } from "../src/lib/model-capabilities";
import { getActiveUserScope, setActiveUserScope } from "../src/lib/user-scope";
import { executeTeamStoryboardFirstFrameVideos, syncTeamStoryboardFirstFrameRecovery } from "../src/pages/canvas/team-canvas-first-frame-video";
import { executeTeamCanvasGeneration, prepareTeamGenerationNode, verifyTeamGenerationQuote } from "../src/pages/canvas/team-canvas-generation-executor";
import { remapTeamVideoPromptReferences, remapTeamVideoReferenceOrder } from "../src/pages/canvas/team-canvas-video-frames";
import { apiClient } from "../src/services/api/request";
import type { TeamCanvas, TeamGenerationBatchRequest, TeamGenerationCharge, TeamGenerationQuote } from "../src/services/api/team-member";
import { createTeamCanvasGenerationCoordinator, teamCanvasIntentKey, teamTextCanvasIntentKey, type TeamCanvasGenerationPorts } from "../src/services/team-canvas-generation";
import { loadTeamCanvasCatalog, teamCanvasCatalog } from "../src/services/team-canvas-models";
import { endTeamCanvasSession, startTeamCanvasSession } from "../src/services/team-canvas-session";
import { teamCanvasModelConfig } from "../src/stores/use-config-store";
import { CanvasNodeType, type CanvasConnection, type CanvasNodeData } from "../src/types/canvas";

async function fixture(work: (fixture: any) => Promise<void>, role: "editor" | "viewer" = "editor", frameRoles?: string[]) {
    const previous = apiClient.defaults.adapter;
    const capabilityConfig = defaultModelCapabilityConfig("newapi", "fixture-video");
    capabilityConfig.video!.operations = ["text_to_video", "image_to_video", "reference_to_video"];
    if (frameRoles) capabilityConfig.video!.operationFrameRoles = { image_to_video: frameRoles, reference_to_video: frameRoles };
    apiClient.defaults.adapter = async (request) => {
        const path = request.url || "";
        if (!path.startsWith("/team/") || request.headers?.get("Authorization") !== "Bearer fixture") throw new Error("unexpected personal request");
        let data: unknown;
        if (path === "/team/models") data = { models: [{ modelKey: "beeftv::fixture-video", displayName: "Video", capability: "video", protocol: "newapi", capabilityConfig, videoCapabilitiesVersion: "fixture-v1" }] };
        else if (path === "/team/point-rates") data = [{ modelKey: "beeftv::fixture-video", resolution: "720p", pointsPerSecond: 3, allowImageReferences: true }];
        else if (path === "/team/image-point-rates" || path === "/team/audio-point-rates") data = [];
        else throw new Error(`unexpected route ${path}`);
        return { config: request, data: { code: 0, data }, headers: {}, status: 200, statusText: "OK" };
    };
    const previousScope = getActiveUserScope();
    const session = startTeamCanvasSession({ session: "fixture", member: { id: "member", teamId: "team", active: true, role } } as any, "canvas");
    setActiveUserScope(session.scope, { persist: false });
    try {
        await loadTeamCanvasCatalog(session);
        const config = teamCanvasModelConfig(teamCanvasCatalog(session));
        const script = createCanvasNode(CanvasNodeType.Script, { x: 0, y: 0 }, { storyboard: { rows: [createStoryboardRow(1, { id: "row-a", imageNodeId: "frame-a", videoMotionPrompt: "红色小船" }), createStoryboardRow(2, { id: "row-b", imageNodeId: "frame-b", videoMotionPrompt: "蓝色天空" })], visibleColumns: ["shotNumber"], referenceNodeIds: [] } });
        script.id = "script";
        const image = (id: string) => { const node = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { content: `data:image/png;base64,${id}`, storageKey: `resource:${id}`, status: "success" }); node.id = id; return node; };
        const nodesRef: { current: CanvasNodeData[] } = { current: [script, image("frame-a"), image("frame-b")] };
        const connectionsRef: { current: CanvasConnection[] } = { current: [] };
        let chatSessions = [{ id: "chat-a", title: "原草稿", messages: [], createdAt: "fixture", updatedAt: "fixture" }];
        let activeChatId: string | null = "chat-a";
        let preservedLive: any;
        let server = { id: "canvas", revision: 2, nodes: nodesRef.current, connections: connectionsRef.current, chatSessions, activeChatId };
        const memory = new Map<string, unknown>(), events: string[] = [];
        const operations = new Map<string, { charges: TeamGenerationCharge[]; points: number }>();
        let lost = false, allow = true, quoteFrameMismatch = false, cost = 0, sequence = 0;
        let onConfirm = async () => {};
        const deps: TeamCanvasGenerationPorts = {
            read: async (key) => memory.get(key), write: async (key, value) => { events.push("write"); memory.set(key, structuredClone(value)); }, remove: async (key) => { events.push("remove"); memory.delete(key); }, check: () => {}, createId: () => `operation-${++sequence}`,
            quote: async () => { throw new Error("unexpected single quote"); }, submit: async () => { throw new Error("unexpected single submit"); },
            quoteBatch: async (_token, canvasId, items) => {
                events.push("quote");
                const details = items.map((item) => {
                    const node = server.nodes.find((value) => value.id === item.nodeId)!;
                    const references = server.connections.filter((edge) => edge.toNodeId === node.id).map((edge) => server.nodes.find((value) => value.id === edge.fromNodeId)).filter((value) => value && ["image", "video", "audio"].includes(value.type)).map((value) => value!.id);
                    const meta = node.metadata!;
                    const advanced = Boolean(meta.videoEndFrameNodeId || meta.videoMiddleFrameNodeId || meta.videoMiddleFrameTime != null || meta.videoReferenceOrder != null);
                    const roles = [{ id: meta.videoStartFrameNodeId, name: "first", role: "first_frame" }, { id: meta.videoEndFrameNodeId, name: "last", role: "last_frame" }, { id: meta.videoMiddleFrameNodeId, name: "middle", role: "middle_frame" }];
                    const order = [...(meta.videoReferenceOrder || []), ...references.filter((id) => !meta.videoReferenceOrder?.includes(id))];
                    const emitted = order.flatMap((id) => {
                        const source = server.nodes.find((value) => value.id === id)!;
                        const selected = roles.filter((role) => role.id === id);
                        return (selected.length ? selected.map((role) => role.role) : ["reference"]).map((role) => ({ nodeId: id, kind: source.type, storageKey: source.metadata!.storageKey, role }));
                    });
                    const quote = { canvasId, nodeId: node.id, canvasRevision: server.revision, configRevision: 4, ...(advanced ? { videoFramePlan: { operation: meta.videoEditOperation, frameRoles: roles.filter((role) => role.id).map((role) => role.name).join(","), middleFrameTime: meta.videoMiddleFrameTime, references: emitted } } : { firstFrameNodeId: quoteFrameMismatch ? "wrong-frame" : meta.videoStartFrameNodeId }), referenceNodeIds: references, pricing: { rateRevision: 5, modelKey: meta.model!, kind: "video", referenceImages: advanced ? emitted.length : references.length, generateAudio: meta.generateAudio === "true", points: 18 } } as TeamGenerationQuote;
                    return { count: 1, quote };
                });
                return { canvasId, canvasRevision: server.revision, totalTasks: items.length, totalPoints: details.length * 18, items: details };
            },
            submitBatch: async (_token, request: TeamGenerationBatchRequest) => {
                events.push(`submit:${request.operationId}`);
                let result = operations.get(request.operationId);
                const replayed = Boolean(result);
                if (!result) {
                    if (request.canvasRevision !== server.revision) throw new Error("canvas conflict");
                    const charges = request.items.map((item, index) => ({ id: `charge-${index}`, teamId: "team", memberId: "member", canvasId: "canvas", nodeId: item.nodeId, taskId: `task-${index}`, status: "reserved" as const, kind: "video", modelKey: "beeftv::fixture-video", points: 18 }));
                    result = { charges, points: charges.length * 18 };
                    operations.set(request.operationId, result);
                    cost += result.points;
                    server = { ...server, revision: server.revision + 1, nodes: server.nodes.map((node) => { const charge = charges.find((item) => item.nodeId === node.id); return charge ? { ...node, metadata: { ...node.metadata, taskId: charge.taskId, taskStatus: "queued", status: "loading" as const } } : node; }) };
                }
                if (lost) { lost = false; throw new Error("lost response"); }
                return { ...result, replayed };
            },
            canvas: async () => server as TeamCanvas,
        };
        const coordinator = createTeamCanvasGenerationCoordinator(deps);
        const input = { session, scriptNodeId: "script", rowIds: ["row-a", "row-b"], config, nodesRef, connectionsRef, readLiveCanvasContent: () => ({ nodes: nodesRef.current, connections: connectionsRef.current, chatSessions, activeChatId }), setNodes: () => {}, setConnections: () => {}, signal: new AbortController().signal, confirm: async () => { await onConfirm(); return allow; } };
        const ports = { generate: coordinator.generateBatch, capabilities: async () => ({ batch: true }), persist: async (_id: string, patch: any) => { events.push("persist"); server = { ...server, ...structuredClone(patch), revision: server.revision + 1 }; }, project: () => server, preserveLive: async (_id: string, live: any) => { events.push("preserve"); preservedLive = structuredClone(live); }, sync: async (_session: unknown, _charges: unknown, assertCurrent?: () => void) => { assertCurrent?.(); nodesRef.current = server.nodes; connectionsRef.current = server.connections; }, loadAssets: async () => [], verifyAssets: async () => {} };
        await work({ session, input, ports, deps, coordinator, nodesRef, connectionsRef, memory, events, operations, server: () => server, preserved: () => preservedLive, editChat: (title: string, id = "chat-a") => { chatSessions = [{ ...chatSessions[0], id, title }]; activeChatId = id; }, cost: () => cost, cancel: () => { allow = false; }, accept: () => { allow = true; }, lose: () => { lost = true; }, mismatch: () => { quoteFrameMismatch = true; }, onConfirm: (fn: () => Promise<void>) => { onConfirm = fn; } });
    } finally {
        endTeamCanvasSession(session);
        setActiveUserScope(previousScope, { persist: false });
        apiClient.defaults.adapter = previous;
    }
}

test("普通团队视频节点保留首帧并在已有结果时创建新目标", async () => fixture(async (f) => {
    const frame = f.nodesRef.current.find((node: CanvasNodeData) => node.id === "frame-a")!;
    const source = createCanvasNode(CanvasNodeType.Video, { x: 400, y: 0 }, { model: "beeftv::fixture-video", prompt: "小船驶过", videoStartFrameNodeId: frame.id });
    source.id = "ordinary-video";
    const connection: CanvasConnection = { id: "frame-edge", fromNodeId: frame.id, toNodeId: source.id };
    const prepare = (video: CanvasNodeData) => prepareTeamGenerationNode({ session: f.session, source: video, mode: "video", prompt: "小船驶过", config: f.input.config, nodes: [frame, video], connections: [connection], previousMayRetry: false });
    const first = prepare(source);
    expect(first.nodeId).toBe(source.id);
    expect(first.references.image).toEqual([frame.id]);
    expect(first.nodes.find((node) => node.id === first.nodeId)?.metadata).toMatchObject({ videoEditOperation: "image_to_video", videoStartFrameNodeId: frame.id });
    const completed = { ...source, metadata: { ...source.metadata, content: "video-output", storageKey: "resource:old-video", taskId: "old-task", taskStatus: "succeeded" as const } };
    const next = prepare(completed);
    expect(next.nodeId).not.toBe(source.id);
    expect(next.nodes.find((node) => node.id === source.id)?.metadata).toEqual(completed.metadata);
    expect(next.nodes.find((node) => node.id === next.nodeId)?.metadata).toMatchObject({ videoEditOperation: "image_to_video", videoStartFrameNodeId: frame.id });
    expect(next.connections.filter((edge) => edge.fromNodeId === frame.id && edge.toNodeId === next.nodeId)).toHaveLength(1);
}));

test("团队视频保留关键帧并核对重复素材、顺序和时间", async () => fixture(async (f) => {
    const first = f.nodesRef.current.find((node: CanvasNodeData) => node.id === "frame-a")!;
    const middle = f.nodesRef.current.find((node: CanvasNodeData) => node.id === "frame-b")!;
    const source = createCanvasNode(CanvasNodeType.Video, { x: 400, y: 0 }, { model: "beeftv::fixture-video", prompt: "小船驶过", videoEditOperation: "image_to_video", videoStartFrameNodeId: first.id, videoEndFrameNodeId: first.id, videoMiddleFrameNodeId: middle.id, videoMiddleFrameTime: 1.5, videoReferenceOrder: [middle.id] });
    source.id = "advanced-video";
    const connections: CanvasConnection[] = [{ id: "first-edge", fromNodeId: first.id, toNodeId: source.id }, { id: "middle-edge", fromNodeId: middle.id, toNodeId: source.id }];
    const prepared = prepareTeamGenerationNode({ session: f.session, source, mode: "video", prompt: "小船驶过", config: f.input.config, nodes: [first, middle, source], connections, previousMayRetry: false });
    const target = prepared.nodes.find((node) => node.id === prepared.nodeId)!;
    expect(target.metadata).toMatchObject({ videoStartFrameNodeId: first.id, videoEndFrameNodeId: first.id, videoMiddleFrameNodeId: middle.id, videoMiddleFrameTime: 1.5, videoReferenceOrder: [middle.id] });
    const quote = {
        canvasId: "canvas", nodeId: prepared.nodeId, canvasRevision: 1, configRevision: 2, referenceNodeIds: [first.id, middle.id],
        videoFramePlan: { operation: "image_to_video", frameRoles: "first,last,middle", middleFrameTime: 1.5, references: [
            { nodeId: middle.id, kind: "image", storageKey: "resource:frame-b", role: "middle_frame" },
            { nodeId: first.id, kind: "image", storageKey: "resource:frame-a", role: "first_frame" },
            { nodeId: first.id, kind: "image", storageKey: "resource:frame-a", role: "last_frame" },
        ] },
        pricing: { modelKey: prepared.modelKey, kind: "video", rateRevision: 1, referenceImages: 3, generateAudio: target.metadata?.generateAudio === "true", points: 30 },
    } as TeamGenerationQuote;
    const expected = { mode: "video" as const, modelKey: prepared.modelKey, references: prepared.references, nodes: prepared.nodes, connections: prepared.connections };
    expect(() => verifyTeamGenerationQuote(quote, expected)).not.toThrow();
    for (const change of [
        (value: TeamGenerationQuote) => { value.videoFramePlan!.middleFrameTime = 2; },
        (value: TeamGenerationQuote) => { value.videoFramePlan!.references[0].role = "reference"; },
        (value: TeamGenerationQuote) => { value.videoFramePlan!.references.reverse(); },
        (value: TeamGenerationQuote) => { value.pricing.referenceImages = 2; },
    ]) {
        const changed = structuredClone(quote);
        change(changed);
        expect(() => verifyTeamGenerationQuote(changed, expected)).toThrow("关键帧");
    }
}));

test("团队参考视频核对顺序并保持提示词引用身份", async () => fixture(async (f) => {
    const first = f.nodesRef.current.find((node: CanvasNodeData) => node.id === "frame-a")!;
    const second = f.nodesRef.current.find((node: CanvasNodeData) => node.id === "frame-b")!;
    const clip = createCanvasNode(CanvasNodeType.Video, { x: 0, y: 200 }, { content: "synthetic-video", storageKey: "resource:clip", status: "success" });
    clip.id = "clip";
    const source = createCanvasNode(CanvasNodeType.Video, { x: 400, y: 0 }, { model: "beeftv::fixture-video", prompt: "@图片1 遇到 @图片2，参考 @视频1", videoEditOperation: "reference_to_video", videoReferenceOrder: [clip.id, second.id, first.id] });
    source.id = "ordered-video";
    const connections: CanvasConnection[] = [first, second, clip].map((node) => ({ id: `edge-${node.id}`, fromNodeId: node.id, toNodeId: source.id }));
    const prepared = prepareTeamGenerationNode({ session: f.session, source, mode: "video", prompt: source.metadata!.prompt!, config: f.input.config, nodes: [first, second, clip, source], connections, previousMayRetry: false });
    const target = prepared.nodes.find((node) => node.id === prepared.nodeId)!;
    expect(target.metadata?.composerContent).toBe("@图片2 遇到 @图片1，参考 @视频1");
    const quote = { canvasId: "canvas", nodeId: target.id, canvasRevision: 1, configRevision: 2, referenceNodeIds: [first.id, second.id, clip.id], videoFramePlan: { operation: "reference_to_video", frameRoles: "", references: [{ nodeId: clip.id, kind: "video", storageKey: "resource:clip", role: "reference" }, { nodeId: second.id, kind: "image", storageKey: "resource:frame-b", role: "reference" }, { nodeId: first.id, kind: "image", storageKey: "resource:frame-a", role: "reference" }] }, pricing: { modelKey: prepared.modelKey, kind: "video", rateRevision: 1, referenceImages: 2, referenceVideos: 1, generateAudio: false, points: 30 } } as TeamGenerationQuote;
    const expected = { mode: "video" as const, modelKey: prepared.modelKey, references: prepared.references, nodes: prepared.nodes, connections: prepared.connections };
    expect(() => verifyTeamGenerationQuote(quote, expected)).not.toThrow();
    const changed = structuredClone(quote);
    changed.videoFramePlan!.references.reverse();
    expect(() => verifyTeamGenerationQuote(changed, expected)).toThrow();
}));

test("角色视频保留原提示词与自定义顺序，并核对展开后的发送计划", async () => fixture(async (f) => {
    const plain: CanvasNodeData = f.nodesRef.current.find((node: CanvasNodeData) => node.id === "frame-a")!;
    const role = { ...createCanvasNode(CanvasNodeType.Text, { x: 0, y: 0 }, { workflowKind: "character", characterAssetId: "role" }), id: "role" };
    const clip = { ...createCanvasNode(CanvasNodeType.Video, { x: 0, y: 200 }, { content: "clip", storageKey: "resource:clip" }), id: "clip" };
    const prompt = "@角色1 看 @图片1，跟随 @视频1";
    const order = [clip.id, role.id];
    const source = { ...createCanvasNode(CanvasNodeType.Video, { x: 400, y: 0 }, { model: "beeftv::fixture-video", composerContent: prompt, videoEditOperation: "reference_to_video", videoReferenceOrder: order, generateAudio: "false" }), id: "output" };
    const nodes = [role, plain, clip, source];
    const connections = nodes.slice(0, -1).map((node) => ({ id: `edge-${node.id}`, fromNodeId: node.id, toNodeId: source.id }));
    const input = { session: f.session, source, mode: "video" as const, prompt, config: f.input.config, nodes, connections, previousMayRetry: false };
    const prepared = prepareTeamGenerationNode(input);
    const target = prepared.nodes.find((node) => node.id === prepared.nodeId)!;
    expect(target.metadata).toMatchObject({ composerContent: prompt, videoEditOperation: "reference_to_video", videoReferenceOrder: order });
    expect(prepareTeamGenerationNode({ ...input, nodes: prepared.nodes, connections: prepared.connections }).nodeId).toBe(prepared.nodeId);
    expect(() => prepareTeamGenerationNode({ ...input, source: { ...source, metadata: { ...source.metadata, videoStartFrameNodeId: plain.id } } })).toThrow("关键帧");
    const planRefs: NonNullable<TeamGenerationQuote["videoFramePlan"]>["references"] = [
        { nodeId: clip.id, kind: "video", storageKey: "resource:clip", role: "reference" },
        { nodeId: role.id, kind: "image", storageKey: "resource:role", role: "reference" },
        { nodeId: plain.id, kind: "image", storageKey: "resource:frame-a", role: "reference" },
        { nodeId: "a".repeat(64), kind: "image", storageKey: "resource:role-view", role: "reference" },
        { nodeId: "b".repeat(64), kind: "audio", storageKey: "resource:role-voice", role: "reference" },
    ];
    const plan = { operation: "reference_to_video" as const, frameRoles: "", references: planRefs };
    const quote: TeamGenerationQuote = {
        canvasId: "canvas", nodeId: target.id, canvasRevision: 2, configRevision: 3,
        referenceNodeIds: [clip.id, role.id, plain.id], effectivePrompt: "@图片1 看 @图片2，跟随 @视频1", promptFingerprint: "c".repeat(64),
        videoFramePlan: plan,
        pricing: { modelKey: prepared.modelKey, kind: "video", rateRevision: 1, points: 135, pointsPerSecond: 27, resolution: "720p", durationMs: 5000, generateAudio: false, referenceImages: 3, referenceVideos: 1, referenceAudios: 1 },
    };
    const expected = { mode: "video" as const, modelKey: prepared.modelKey, nodes: prepared.nodes, connections: prepared.connections, references: prepared.references };
    expect(() => verifyTeamGenerationQuote(quote, expected)).not.toThrow();
    const change = (references: typeof planRefs) => ({ ...quote, videoFramePlan: { ...plan, references } });
    expect(() => verifyTeamGenerationQuote(change([planRefs[1], planRefs[0], ...planRefs.slice(2)]), expected)).toThrow("角色视频参考顺序");
    expect(() => verifyTeamGenerationQuote(change([...planRefs.slice(0, 2), { ...planRefs[2], storageKey: "resource:other" }, ...planRefs.slice(3)]), expected)).toThrow("角色视频参考顺序");
    expect(() => verifyTeamGenerationQuote({ ...quote, pricing: { ...quote.pricing, referenceAudios: 3 } }, expected)).toThrow("参考数量");
}));

for (const operation of ["image_to_video", "reference_to_video"] as const) {
    for (const repeated of [false, true]) test(`角色视频 ${operation} 核对${repeated ? "重复帧槽" : "单首帧"}及真实节点顺序`, async () => fixture(async (f) => {
        const plain: CanvasNodeData = f.nodesRef.current.find((node: CanvasNodeData) => node.id === "frame-a")!;
        const role = { ...createCanvasNode(CanvasNodeType.Text, { x: 0, y: 0 }, { workflowKind: "character", characterAssetId: "role" }), id: "role" };
        const prompt = "@角色1 看 @图片1";
        const source = { ...createCanvasNode(CanvasNodeType.Video, { x: 400, y: 0 }, {
            model: "beeftv::fixture-video", composerContent: prompt, seconds: "5", generateAudio: "false",
            videoEditOperation: operation, videoStartFrameNodeId: plain.id,
            ...(repeated ? { videoEndFrameNodeId: plain.id, videoMiddleFrameNodeId: plain.id, videoMiddleFrameTime: 1.5, videoReferenceOrder: [role.id, plain.id] } : {}),
        }), id: "output" };
        const nodes = [role, plain, source];
        const connections = [role, plain].map((node) => ({ id: `edge-${node.id}`, fromNodeId: node.id, toNodeId: source.id }));
        const input = { session: f.session, source, mode: "video" as const, prompt, config: f.input.config, nodes, connections, previousMayRetry: false };
        const prepared = prepareTeamGenerationNode(input);
        const target = prepared.nodes.find((node) => node.id === prepared.nodeId)!;
        expect(target.metadata).toMatchObject({ composerContent: prompt, videoEditOperation: operation, videoStartFrameNodeId: plain.id });
        expect(prepared.nodes.find((node) => node.id === source.id)?.metadata).toEqual(source.metadata);
        expect(prepareTeamGenerationNode({ ...input, nodes: prepared.nodes, connections: prepared.connections }).nodeId).toBe(prepared.nodeId);
        const roleRef = { nodeId: role.id, kind: "image" as const, storageKey: "resource:role", role: "reference" as const };
        const frame = { nodeId: plain.id, kind: "image" as const, storageKey: plain.metadata!.storageKey!, role: "first_frame" as const };
        const emitted = repeated ? [roleRef, frame, { ...frame, role: "last_frame" as const }, { ...frame, role: "middle_frame" as const }] : [frame, roleRef];
        const quote: TeamGenerationQuote = {
            canvasId: "canvas", nodeId: target.id, canvasRevision: 2, configRevision: 3,
            referenceNodeIds: repeated ? [role.id, plain.id] : [plain.id, role.id],
            effectivePrompt: repeated ? "@图片1 看 @图片2" : "@图片2 看 @图片1", promptFingerprint: "c".repeat(64),
            videoFramePlan: { operation, frameRoles: repeated ? "first,last,middle" : "first", ...(repeated ? { middleFrameTime: 1.5 } : {}), references: emitted },
            pricing: { modelKey: prepared.modelKey, kind: "video", rateRevision: 1, points: 205, pointsPerSecond: 41, durationMs: 5000, generateAudio: false, referenceImages: emitted.length },
        };
        const expected = { mode: "video" as const, modelKey: prepared.modelKey, nodes: prepared.nodes, connections: prepared.connections, references: prepared.references };
        expect(() => verifyTeamGenerationQuote(quote, expected)).not.toThrow();
        for (const change of [
            (value: TeamGenerationQuote) => { value.videoFramePlan!.frameRoles = "first,last"; },
            (value: TeamGenerationQuote) => { value.videoFramePlan!.references.reverse(); },
            (value: TeamGenerationQuote) => { value.videoFramePlan!.references.find((item) => item.nodeId === role.id)!.role = "first_frame"; },
            (value: TeamGenerationQuote) => { value.videoFramePlan!.references.find((item) => item.nodeId === plain.id)!.storageKey = "resource:other"; },
            (value: TeamGenerationQuote) => { value.referenceNodeIds!.push(plain.id); },
            (value: TeamGenerationQuote) => { value.pricing.referenceImages = emitted.length - 1; },
            (value: TeamGenerationQuote) => { value.videoFramePlan!.middleFrameTime = 2; },
        ]) {
            const changed = structuredClone(quote);
            change(changed);
            expect(() => verifyTeamGenerationQuote(changed, expected)).toThrow();
        }
        const changedSource = { ...source, metadata: { ...source.metadata, videoStartFrameNodeId: role.id } };
        expect(() => prepareTeamGenerationNode({ ...input, source: changedSource, nodes: [role, plain, changedSource] })).toThrow("关键帧");
        const forgedTarget = { ...target, metadata: { ...target.metadata, videoStartFrameNodeId: "a".repeat(64) } };
        expect(() => verifyTeamGenerationQuote(quote, { ...expected, nodes: prepared.nodes.map((node) => node.id === target.id ? forgedTarget : node) })).toThrow();
    }, "editor", ["first", "first,last,middle"]));
}

test("团队视频参考顺序绑定素材展开后的节点", () => {
    const asset = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { storageKey: "resource:asset" });
    asset.id = "expanded-asset";
    Object.assign(asset.metadata!, { teamGenerationAssetId: "library-asset" });
    const frame = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { storageKey: "resource:frame" });
    frame.id = "frame";
    const refs = { image: ["frame", "expanded-asset"], video: [], audio: [] };
    expect(remapTeamVideoReferenceOrder(["library-asset", "frame"], refs, [frame, asset])).toEqual(["expanded-asset", "frame"]);
    expect(() => remapTeamVideoReferenceOrder(["missing"], refs, [frame, asset])).toThrow();
    expect(() => remapTeamVideoReferenceOrder(["library-asset", "expanded-asset"], refs, [frame, asset])).toThrow();
    expect(remapTeamVideoPromptReferences("@图片1 与 @图片2", refs, { videoStartFrameNodeId: "frame", videoEndFrameNodeId: "frame" })).toBe("@图片1 与 @图片3");
    expect(() => remapTeamVideoPromptReferences("@图片3", refs, {})).toThrow("没有对应的参考素材");
});

test("团队分镜批量生成保留镜头关键帧并提交一次", async () => fixture(async (f) => {
    const video = createCanvasNode(CanvasNodeType.Video, { x: 500, y: 100 }, { videoStartFrameNodeId: "frame-a", videoEndFrameNodeId: "frame-a", videoMiddleFrameNodeId: "frame-b", videoMiddleFrameTime: 1.5 });
    video.id = "shot-video";
    const script = f.nodesRef.current.find((node: CanvasNodeData) => node.id === "script")!;
    script.metadata!.storyboard!.rows[0].videoNodeId = video.id;
    f.nodesRef.current.push(video);
    f.input.rowIds = ["row-a"];
    const result = await executeTeamStoryboardFirstFrameVideos(f.input, f.ports);
    expect(result.submitted).toBe(true);
    expect(f.cost()).toBe(18);
    expect(f.events.filter((event: string) => event.startsWith("submit:"))).toHaveLength(1);
    const saved = f.server().nodes.find((node: CanvasNodeData) => node.id === video.id)!;
    expect(saved.metadata).toMatchObject({ videoStartFrameNodeId: "frame-a", videoEndFrameNodeId: "frame-a", videoMiddleFrameNodeId: "frame-b", videoMiddleFrameTime: 1.5 });
    expect(f.server().connections.some((edge: CanvasConnection) => edge.fromNodeId === "frame-b" && edge.toNodeId === video.id)).toBe(true);
}));

test("团队首帧视频取消只保存草稿，确认复用镜头和首帧", async () => fixture(async (f) => {
    f.cancel();
    expect(await executeTeamStoryboardFirstFrameVideos(f.input, f.ports)).toEqual({ recovered: false, submitted: false });
    const script = f.nodesRef.current.find((node: CanvasNodeData) => node.id === "script")!;
    const rows = script.metadata!.storyboard!.rows;
    const ids = rows.map((row: any) => row.videoNodeId);
    expect(ids.every(Boolean)).toBe(true);
    for (const row of rows) {
        const video = f.nodesRef.current.find((node: CanvasNodeData) => node.id === row.videoNodeId)!;
        expect(video.metadata?.videoEditOperation).toBe("image_to_video");
        expect(video.metadata?.videoStartFrameNodeId).toBe(row.imageNodeId);
        expect(f.connectionsRef.current.some((edge: CanvasConnection) => edge.fromNodeId === row.imageNodeId && edge.toNodeId === video.id)).toBe(true);
    }
    expect(f.operations.size).toBe(0);
    f.accept();
    expect((await executeTeamStoryboardFirstFrameVideos(f.input, f.ports)).submitted).toBe(true);
    expect(f.cost()).toBe(36);
    expect(f.nodesRef.current.find((node: CanvasNodeData) => node.id === "script")!.metadata!.storyboard!.rows.map((row: any) => row.videoNodeId)).toEqual(ids);
}));

test("团队首帧视频避开已有画布节点", async () => fixture(async (f) => {
    const script = f.nodesRef.current.find((node: CanvasNodeData) => node.id === "script")!;
    const obstacle = createCanvasNode(CanvasNodeType.Image, { x: script.position.x + script.width + 250, y: script.position.y + 120 }, { content: "fixture" });
    obstacle.id = "obstacle";
    f.nodesRef.current = [...f.nodesRef.current, obstacle];
    const original = [...f.nodesRef.current];
    await executeTeamStoryboardFirstFrameVideos(f.input, f.ports);
    const videos = f.nodesRef.current.filter((node: CanvasNodeData) => node.type === CanvasNodeType.Video);
    expect(videos).toHaveLength(2);
    for (const [index, video] of videos.entries()) {
        for (const other of [...original, ...videos.slice(0, index)]) {
            const overlaps = video.position.x < other.position.x + other.width && video.position.x + video.width > other.position.x && video.position.y < other.position.y + other.height && video.position.y + video.height > other.position.y;
            expect(overlaps).toBe(false);
        }
    }
}));

test("团队首帧视频回执丢失仅恢复原操作", async () => fixture(async (f) => {
    f.lose();
    await expect(executeTeamStoryboardFirstFrameVideos(f.input, f.ports)).rejects.toThrow("尚未确认");
    expect(f.memory.get(teamCanvasIntentKey(f.session))).toMatchObject({ request: { operationId: "operation-1" } });
    expect(await executeTeamStoryboardFirstFrameVideos(f.input, f.ports)).toEqual({ recovered: true, submitted: false });
    expect(f.events.filter((event: string) => event.startsWith("submit:"))).toEqual(["submit:operation-1", "submit:operation-1"]);
    expect(f.cost()).toBe(36);
}));

test("首帧报价不匹配、资源缺失和作用域切换均不得提交", async () => {
    await fixture(async (f) => {
        f.mismatch();
        await expect(executeTeamStoryboardFirstFrameVideos(f.input, f.ports)).rejects.toThrow("首帧");
        expect(f.operations.size).toBe(0);
    });
    await fixture(async (f) => {
        f.nodesRef.current = f.nodesRef.current.filter((node: CanvasNodeData) => node.id !== "frame-b");
        await expect(executeTeamStoryboardFirstFrameVideos(f.input, f.ports)).rejects.toThrow("首帧");
        expect(f.events).toEqual([]);
    });
    await fixture(async (f) => {
        f.onConfirm(async () => { setActiveUserScope("other-team", { persist: false }); });
        await expect(executeTeamStoryboardFirstFrameVideos(f.input, f.ports)).rejects.toThrow();
        expect(f.operations.size).toBe(0);
    });
    await fixture(async (f) => {
        await expect(executeTeamStoryboardFirstFrameVideos(f.input, f.ports)).rejects.toThrow("没有生成权限");
        expect(f.events).toEqual([]);
    }, "viewer");
});

test("首帧报价保存实时聊天，确认期间聊天变化阻断提交", async () => fixture(async (f) => {
    f.editChat("尚未进入 store 的聊天", "chat-live");
    f.onConfirm(async () => f.editChat("确认期间的新草稿", "chat-new"));
    await expect(executeTeamStoryboardFirstFrameVideos(f.input, f.ports)).rejects.toThrow("画布已变化");
    expect(f.server().chatSessions[0].title).toBe("尚未进入 store 的聊天");
    expect(f.server().activeChatId).toBe("chat-live");
    expect(f.input.readLiveCanvasContent().chatSessions[0].title).toBe("确认期间的新草稿");
    expect(f.events.some((event: string) => event.startsWith("submit:"))).toBe(false);
    expect(f.cost()).toBe(0);
}));

test("首帧原操作恢复保护实时聊天和作用域", async () => fixture(async (f) => {
    f.lose();
    await expect(executeTeamStoryboardFirstFrameVideos(f.input, f.ports)).rejects.toThrow("尚未确认");
    f.editChat("恢复前的新草稿", "chat-recovery");
    const original = f.ports.preserveLive;
    f.ports.preserveLive = async (id: string, live: unknown) => { await original(id, live); setActiveUserScope("other-team", { persist: false }); };
    await expect(executeTeamStoryboardFirstFrameVideos(f.input, f.ports)).rejects.toThrow("尚未确认");
    expect(f.memory.get(teamCanvasIntentKey(f.session))).toMatchObject({ request: { operationId: "operation-1" } });
    expect(f.preserved().chatSessions[0].title).toBe("恢复前的新草稿");
    expect(f.preserved().activeChatId).toBe("chat-recovery");
    setActiveUserScope(f.session.scope, { persist: false });
    f.ports.preserveLive = original;
    expect(await executeTeamStoryboardFirstFrameVideos(f.input, f.ports)).toEqual({ recovered: true, submitted: false });
    expect(f.cost()).toBe(36);
    expect(f.events.filter((event: string) => event.startsWith("submit:"))).toEqual(["submit:operation-1", "submit:operation-1", "submit:operation-1"]);
}));

test("普通图片和文本原操作恢复复用完整草稿保护", async () => {
    for (const kind of ["image", "text"] as const) await fixture(async (f) => {
        const target = createCanvasNode(kind === "image" ? CanvasNodeType.Image : CanvasNodeType.Text, { x: 0, y: 0 }, { status: "idle" });
        target.id = `ordinary-${kind}`;
        f.nodesRef.current = [...f.nodesRef.current, target];
        f.server().nodes = [...f.server().nodes, { ...target, metadata: { ...target.metadata, taskId: "ordinary-task", status: "loading" } }];
        f.editChat(`${kind} 的未保存聊天`, `chat-${kind}`);
        const request = { operationId: `original-${kind}`, canvasId: "canvas", nodeId: target.id, canvasRevision: 2, configRevision: 4, rateRevision: 5 };
        const charge = { id: "ordinary-charge", teamId: "team", memberId: "member", canvasId: "canvas", nodeId: target.id, taskId: "ordinary-task", status: "reserved", points: 7, kind, modelKey: `fixture::${kind}`, canvasRevision: 2, configRevision: 4, rateRevision: 5 };
        const key = kind === "image" ? teamCanvasIntentKey(f.session) : teamTextCanvasIntentKey(f.session);
        f.memory.set(key, kind === "image" ? { request, points: 7 } : { kind: "text", request: { ...request, maxOutputTokens: 100 }, points: 7, modelKey: "fixture::text" });
        f.deps.submit = async () => ({ charge, replayed: true });
        f.deps.submitText = async () => ({ charge, replayed: true });
        const recovered = await f.coordinator.restore(f.session, async (_document: unknown, charges: TeamGenerationCharge[]) => syncTeamStoryboardFirstFrameRecovery(f.session, charges, f.input.readLiveCanvasContent, () => {}, f.ports));
        expect(recovered).toHaveLength(1);
        expect(f.preserved().chatSessions[0].title).toBe(`${kind} 的未保存聊天`);
        expect(f.preserved().activeChatId).toBe(`chat-${kind}`);
        expect(f.nodesRef.current.find((node: CanvasNodeData) => node.id === target.id).metadata?.taskId).toBe("ordinary-task");
        expect(f.memory.has(key)).toBe(false);
    });
});

test("恢复回执的对象字段顺序不同不会误拦", async () => fixture(async (f) => {
    f.lose();
    await expect(executeTeamStoryboardFirstFrameVideos(f.input, f.ports)).rejects.toThrow("尚未确认");
    const reordered = (value: any): any => Array.isArray(value) ? value.map(reordered) : value && typeof value === "object" ? Object.fromEntries(Object.entries(value).reverse().map(([key, item]) => [key, reordered(item)])) : value;
    f.ports.sync = async (_session: unknown, _charges: unknown, assertCurrent?: () => void) => {
        f.nodesRef.current = reordered(f.server().nodes);
        f.connectionsRef.current = reordered(f.server().connections);
        assertCurrent?.();
    };
    expect(await executeTeamStoryboardFirstFrameVideos(f.input, f.ports)).toEqual({ recovered: true, submitted: false });
    expect(f.cost()).toBe(36);
}));

test("恢复回读期间节点或连线变化保留草稿和原意图", async () => {
    for (const kind of ["nodes", "connections"]) await fixture(async (f) => {
        f.lose();
        await expect(executeTeamStoryboardFirstFrameVideos(f.input, f.ports)).rejects.toThrow("尚未确认");
        const preserve = f.ports.preserveLive;
        const sync = f.ports.sync;
        let synced = false;
        f.ports.preserveLive = async (id: string, live: unknown) => {
            await preserve(id, live);
            if (kind === "nodes") f.nodesRef.current = f.nodesRef.current.map((node: CanvasNodeData) => node.id === "script" ? { ...node, title: "恢复期间的节点草稿" } : node);
            else f.connectionsRef.current = [...f.connectionsRef.current, { id: "draft-edge", fromNodeId: "frame-a", toNodeId: "frame-b" }];
        };
        f.ports.sync = async (...args: Parameters<typeof sync>) => { synced = true; return sync(...args); };
        await expect(executeTeamStoryboardFirstFrameVideos(f.input, f.ports)).rejects.toThrow("尚未确认");
        expect(synced).toBe(false);
        expect(f.memory.get(teamCanvasIntentKey(f.session))).toMatchObject({ request: { operationId: "operation-1" } });
        expect(f.cost()).toBe(36);
        if (kind === "nodes") expect(f.nodesRef.current.find((node: CanvasNodeData) => node.id === "script").title).toBe("恢复期间的节点草稿");
        else expect(f.connectionsRef.current.some((edge: CanvasConnection) => edge.id === "draft-edge")).toBe(true);
    });
});

test("恢复回读期间聊天变化保留原意图并可重新核对", async () => fixture(async (f) => {
    f.lose();
    await expect(executeTeamStoryboardFirstFrameVideos(f.input, f.ports)).rejects.toThrow("尚未确认");
    const original = f.ports.preserveLive;
    f.ports.preserveLive = async (id: string, live: unknown) => { await original(id, live); f.editChat("回读时的新聊天", "chat-during-sync"); };
    await expect(executeTeamStoryboardFirstFrameVideos(f.input, f.ports)).rejects.toThrow("尚未确认");
    expect(f.input.readLiveCanvasContent().chatSessions[0].title).toBe("回读时的新聊天");
    expect(f.memory.get(teamCanvasIntentKey(f.session))).toMatchObject({ request: { operationId: "operation-1" } });
    f.ports.preserveLive = original;
    expect(await executeTeamStoryboardFirstFrameVideos(f.input, f.ports)).toEqual({ recovered: true, submitted: false });
    expect(f.preserved().activeChatId).toBe("chat-during-sync");
    expect(f.cost()).toBe(36);
}));

test("团队首帧失败重试保留镜头身份并核对原任务和报价", async () => fixture(async (f) => {
    await executeTeamStoryboardFirstFrameVideos(f.input, f.ports);
    const row = f.nodesRef.current.find((node: CanvasNodeData) => node.id === "script")!.metadata!.storyboard!.rows[0];
    const videoId = row.videoNodeId!;
    const frameId = row.imageNodeId!;
    f.nodesRef.current = f.nodesRef.current.map((node: CanvasNodeData) => node.id === videoId ? { ...node, metadata: { ...node.metadata, status: "error", taskStatus: "failed", generationSubmissionState: undefined } } : node);
    const source = f.nodesRef.current.find((node: CanvasNodeData) => node.id === videoId)!;
    const adapter = apiClient.defaults.adapter as any;
    let chargeStatus: "reserved" | "refunded" = "reserved";
    let chargeTask = source.metadata!.taskId!;
    let wrongFrame = false;
    let accept = false;
    let submissions = 0;
    let confirmations = 0;
    apiClient.defaults.adapter = async (request) => {
        if (request.url === `/team/generation/task/${encodeURIComponent(source.metadata!.taskId!)}`) return { config: request, data: { code: 0, data: { charge: { id: "old-charge", teamId: "team", memberId: "member", canvasId: "canvas", nodeId: videoId, taskId: chargeTask, status: chargeStatus, points: 18 }, taskStatus: "failed", progress: 0, outcome: { phase: "failed", regenerate: "allowed" } } }, headers: {}, status: 200, statusText: "OK" };
        return adapter(request);
    };
    const ports = {
        ...f.ports,
        generate: async (_session: unknown, execution: any) => {
            const target = await execution.prepare();
            const node = f.server().nodes.find((item: CanvasNodeData) => item.id === target.nodeId)!;
            const quote = { canvasId: "canvas", nodeId: target.nodeId, canvasRevision: target.revision, configRevision: 4, firstFrameNodeId: wrongFrame ? "different-frame" : frameId, referenceNodeIds: [frameId], pricing: { rateRevision: 5, modelKey: node.metadata!.model!, kind: "video", generateAudio: node.metadata!.generateAudio === "true", points: 18 } } as TeamGenerationQuote;
            if (!(await execution.confirm(quote, 1, 18))) return { recovered: false, submitted: false };
            if (!execution.unchanged()) throw new Error("changed after confirmation");
            submissions++;
            return { recovered: false, submitted: true };
        },
    };
    const retry = () => executeTeamCanvasGeneration({ session: f.session, nodeId: videoId, mode: "video", prompt: source.metadata!.composerContent!, config: f.input.config, nodesRef: f.nodesRef, connectionsRef: f.connectionsRef, setNodes: () => {}, setConnections: () => {}, signal: new AbortController().signal, confirm: async () => { confirmations++; return accept; } }, ports);
    await expect(retry()).rejects.toThrow("积分仍在核对");
    expect(submissions).toBe(0);
    chargeStatus = "refunded";
    chargeTask = "different-task";
    await expect(retry()).rejects.toThrow("原任务不属于");
    chargeTask = source.metadata!.taskId!;
    wrongFrame = true;
    await expect(retry()).rejects.toThrow("报价的首帧");
    expect(confirmations).toBe(0);
    wrongFrame = false;
    expect(await retry()).toEqual({ recovered: false, submitted: false });
    expect(submissions).toBe(0);
    accept = true;
    expect(await retry()).toEqual({ recovered: false, submitted: true });
    expect(submissions).toBe(1);
    const current = f.nodesRef.current.find((node: CanvasNodeData) => node.id === videoId)!;
    expect(current.metadata).toMatchObject({ taskId: source.metadata!.taskId, videoEditOperation: "image_to_video", videoStartFrameNodeId: frameId });
    expect(f.nodesRef.current.find((node: CanvasNodeData) => node.id === "script")!.metadata!.storyboard!.rows[0].videoNodeId).toBe(videoId);
    expect(f.connectionsRef.current.filter((edge: CanvasConnection) => edge.toNodeId === videoId && edge.fromNodeId === frameId)).toHaveLength(1);
}));

test("首帧重试展开素材时保留旧任务绑定并拒绝镜头变更", async () => fixture(async (f) => {
    await executeTeamStoryboardFirstFrameVideos(f.input, f.ports);
    const script = f.nodesRef.current.find((node: CanvasNodeData) => node.id === "script")!;
    const row = script.metadata!.storyboard!.rows[0];
    const source = f.nodesRef.current.find((node: CanvasNodeData) => node.id === row.videoNodeId)!;
    source.metadata = { ...source.metadata, status: "error", taskStatus: "failed", generationSubmissionState: undefined };
    const prompt = "@[asset:words] 在海边";
    const snapshots = [{ asset: { id: "words", kind: "text", title: "文字", coverUrl: "", tags: [], createdAt: "", updatedAt: "", data: { content: "海浪" } }, revision: "a".repeat(64) }] as any;
    const base = { session: f.session, source, mode: "video" as const, prompt, config: f.input.config, nodes: f.nodesRef.current, connections: f.connectionsRef.current, previousMayRetry: true, assetSnapshots: snapshots };
    const prepared = prepareTeamGenerationNode(base);
    expect(prepared.nodeId).toBe(source.id);
    expect(prepared.nodes.filter((node) => node.id === source.id)).toHaveLength(1);
    expect(prepared.nodes.find((node) => node.id === source.id)!.metadata).toMatchObject({ taskId: source.metadata!.taskId, videoEditOperation: "image_to_video", videoStartFrameNodeId: row.imageNodeId });
    expect(prepared.nodes.find((node) => node.id === source.id)!.metadata!.generatedFromNodeId).toBeUndefined();
    expect(prepared.connections.filter((edge) => edge.toNodeId === source.id && edge.fromNodeId === row.imageNodeId)).toHaveLength(1);
    expect(prepared.nodes.find((node) => node.id === "script")!.metadata!.storyboard!.rows[0].videoNodeId).toBe(source.id);
    const quote = { canvasId: "canvas", nodeId: source.id, canvasRevision: 3, configRevision: 4, firstFrameNodeId: row.imageNodeId, referenceNodeIds: [...prepared.references.image, ...prepared.references.video, ...prepared.references.audio], pricing: { rateRevision: 5, modelKey: prepared.modelKey, kind: "video", generateAudio: prepared.nodes.find((node) => node.id === source.id)!.metadata!.generateAudio === "true", points: 18 } } as TeamGenerationQuote;
    verifyTeamGenerationQuote(quote, { mode: "video", modelKey: prepared.modelKey, references: prepared.references, nodes: prepared.nodes, connections: prepared.connections });
    expect(() => prepareTeamGenerationNode({ ...base, previousMayRetry: false })).toThrow("原任务尚未确认");
    expect(() => prepareTeamGenerationNode({ ...base, connections: base.connections.filter((edge: CanvasConnection) => !(edge.toNodeId === source.id && edge.fromNodeId === row.imageNodeId)) })).toThrow("连接已变化");
}));
