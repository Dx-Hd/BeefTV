import { expect, test } from "bun:test";

import { buildNodeGenerationContext, compileNodeGenerationReferences } from "../src/components/canvas/canvas-node-generation";
import { createCanvasNode } from "../src/lib/canvas/canvas-project-domain";
import { buildVideoGenerationMetadata } from "../src/lib/canvas/canvas-project-generation";
import { defaultModelCapabilityConfig } from "../src/lib/model-capabilities";
import { mediaConversionSourceFingerprint } from "../src/lib/media-conversion/contracts";
import { executeTeamCanvasGeneration, prepareTeamGenerationNode, verifyTeamGenerationQuote } from "../src/pages/canvas/team-canvas-generation-executor";
import { normalizeTeamConversionSources } from "../src/pages/canvas/team-canvas-generation-special-references";
import { loadTeamGenerationAssets, verifyTeamGenerationAssetsUnchanged } from "../src/pages/canvas/team-canvas-generation-assets";
import { apiClient } from "../src/services/api/request";
import { createTeamCanvasGenerationCoordinator, teamCanvasIntentKey } from "../src/services/team-canvas-generation";
import { loadTeamCanvasCatalog, teamCanvasCatalog } from "../src/services/team-canvas-models";
import { endTeamCanvasSession, startTeamCanvasSession } from "../src/services/team-canvas-session";
import { teamCanvasModelConfig } from "../src/stores/use-config-store";
import { CanvasNodeType } from "../src/types/canvas";

const auth = { session: "fixture", member: { id: "member", teamId: "team", active: true, role: "editor" } } as any;
const revision = (value: string) => value.repeat(64);

async function withTeam<T>(work: (fixture: any) => Promise<T>, videoProtocol = "openai") {
    const previous = apiClient.defaults.adapter;
    const paths: string[] = [];
    const documents = new Map<string, any>([
        ["picture", { id: "picture", kind: "image", title: "图片素材", teamRevision: revision("a"), data: { storageKey: "resource:image-resource", mimeType: "image/png" } }],
        ["clip", { id: "clip", kind: "video", title: "视频素材", teamRevision: revision("b"), data: { storageKey: "resource:video-resource", mimeType: "video/mp4" } }],
        ["sound", { id: "sound", kind: "audio", title: "音频素材", teamRevision: revision("c"), data: { storageKey: "resource:audio-resource", mimeType: "audio/wav" } }],
        ["words", { id: "words", kind: "text", title: "文字素材", teamRevision: revision("d"), data: { content: "红色小船 🌊" } }],
    ]);
    const resources = new Map<string, any>([
        ["image-resource", { id: "image-resource", kind: "image", status: "ready", mimeType: "image/png", size: 100, width: 100, height: 100 }],
        ["video-resource", { id: "video-resource", kind: "video", status: "ready", mimeType: "video/mp4", size: 200, width: 640, height: 360, durationMs: 5000 }],
        ["audio-resource", { id: "audio-resource", kind: "audio", status: "ready", mimeType: "audio/wav", size: 300, durationMs: 3000 }],
    ]);
    const capability = defaultModelCapabilityConfig("openai", "fixture::video");
    capability.video!.operations = ["reference_to_video"];
    capability.video!.references.maxImages = 4;
    capability.video!.references.maxVideos = 4;
    capability.video!.references.maxAudios = 4;
    apiClient.defaults.adapter = async (request) => {
        const path = request.url || "";
        paths.push(path);
        if (!path.startsWith("/team/")) throw new Error(`personal route attempted: ${path}`);
        if (request.headers?.get("Authorization") !== "Bearer fixture") throw new Error("missing team authorization");
        let data: any;
        if (path === "/team/models") data = { models: [
            { modelKey: "fixture::image", displayName: "Image", capability: "image", protocol: "openai" },
            { modelKey: "fixture::video", displayName: "Video", capability: "video", protocol: videoProtocol, capabilityConfig: capability },
            { modelKey: "fixture::audio", displayName: "Audio", capability: "audio", protocol: "openai" },
        ] };
        else if (path === "/team/image-point-rates") data = [{ modelKey: "fixture::image", size: "1024x1024", quality: "standard", pointsPerImage: 8, allowReferenceImage: true }];
        else if (path === "/team/point-rates") data = [{ modelKey: "fixture::video", resolution: "720p", pointsPerSecond: 2, allowPortrait: true, allowGenerateAudio: true, allowImageReferences: true, allowVideoReferences: true, allowAudioReferences: true }];
        else if (path === "/team/audio-point-rates") data = [{ modelKey: "fixture::audio", voice: "voice", format: "mp3", pointsPerThousand: 3 }];
        else if (path.startsWith("/team/assets/")) data = documents.get(decodeURIComponent(path.slice("/team/assets/".length)));
        else if (path.startsWith("/team/resources/")) data = resources.get(decodeURIComponent(path.slice("/team/resources/".length)));
        if (!data) throw new Error("synthetic team item unavailable");
        return { config: request, data: { code: 0, data }, headers: {}, status: 200, statusText: "OK" };
    };
    const team = startTeamCanvasSession(auth, "canvas");
    try {
        await loadTeamCanvasCatalog(team);
        const config = teamCanvasModelConfig(teamCanvasCatalog(team));
        return await work({ team, config, paths, documents, resources });
    } finally {
        endTeamCanvasSession(team);
        apiClient.defaults.adapter = previous;
    }
}

function generatedNode(prepared: ReturnType<typeof prepareTeamGenerationNode>) {
    return prepared.nodes.find((node) => node.id === prepared.nodeId)!;
}

function quoted(prepared: ReturnType<typeof prepareTeamGenerationNode>, mode: "image" | "video" | "audio") {
    const text = generatedNode(prepared).metadata?.composerContent || "";
    return { canvasId: "canvas", nodeId: prepared.nodeId, canvasRevision: 3, configRevision: 4,
        referenceNodeIds: [...prepared.references.image, ...prepared.references.video, ...prepared.references.audio],
        pricing: { rateRevision: 5, modelKey: prepared.modelKey, kind: mode, resolution: "720p", durationMs: 0, points: 8, pointsPerSecond: 0, ...(mode === "video" ? { generateAudio: false } : {}), ...(mode === "audio" ? { textCharacters: Array.from(text).length } : { referenceImages: prepared.references.image.length }) } } as const;
}

test("direct video keeps both reference images, their order, and connected audio", async () => withTeam(async ({ team, config }) => {
    const first = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { status: "success", storageKey: "resource:first" });
    const second = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 250 }, { status: "success", storageKey: "resource:second" });
    const sound = createCanvasNode(CanvasNodeType.Audio, { x: 0, y: 500 }, { status: "success", content: "/api/team/resources/sound/file", storageKey: "resource:sound", mimeType: "audio/wav" });
    const source = createCanvasNode(CanvasNodeType.Video, { x: 500, y: 0 }, { model: "fixture::video", videoEditOperation: "reference_to_video", videoReferenceOrder: [second.id, first.id, sound.id] });
    const connections = [first, second, sound].map((node) => ({ id: `edge-${node.id}`, fromNodeId: node.id, toNodeId: source.id }));
    const prepared = prepareTeamGenerationNode({ session: team, source, mode: "video", prompt: "以 @图片1 为主，配合 @图片2 和 @音频1", config, nodes: [first, second, sound, source], connections, previousMayRetry: false });
    const target = generatedNode(prepared);
    expect(prepared.references).toEqual({ image: [second.id, first.id], video: [], audio: [sound.id] });
    expect(prepared.connections.filter((edge) => edge.toNodeId === target.id).map((edge) => edge.fromNodeId)).toEqual([second.id, first.id, sound.id]);
    expect(target.metadata?.composerContent).toBe("以 @图片2 为主，配合 @图片1 和 @音频1");
    expect(target.metadata?.videoEditOperation).toBeUndefined();
}, "newapi-channel-2"));

test("regenerating an emotion edit retains its composite and bound references", async () => withTeam(async ({ team, config }) => {
    const source = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { status: "success", storageKey: "resource:source" });
    const crop = createCanvasNode(CanvasNodeType.Image, { x: 500, y: 0 }, { status: "success", storageKey: "resource:crop" });
    const character = createCanvasNode(CanvasNodeType.Image, { x: 500, y: 500 }, { status: "success", storageKey: "resource:character" });
    const emotionEdit = { sourceNodeId: source.id, cropNodeId: crop.id, characterNodeId: character.id, characterName: "角色", presetId: "neutral", intimacy: 0, arousal: 0, label: "中性", faceBox: { id: "face", x: 20, y: 20, width: 30, height: 30, source: "manual" as const }, editRegion: { x: 0, y: 0, width: 80, height: 80 }, sourceWidth: 100, sourceHeight: 100, editMode: "local-composite" as const };
    const result = createCanvasNode(CanvasNodeType.Image, { x: 1000, y: 0 }, { status: "success", storageKey: "resource:result", taskId: "settled-task", model: "fixture::image", count: 1, prompt: "编辑表情", composerContent: "编辑表情", emotionEdit });
    const nodes = [source, crop, character, result];
    const connections = [{ id: "crop-edge", fromNodeId: crop.id, toNodeId: result.id }, { id: "character-edge", fromNodeId: character.id, toNodeId: result.id }];
    const build = (currentNodes = nodes, currentConnections = connections) => prepareTeamGenerationNode({ session: team, source: currentNodes.find(node => node.id === result.id)!, mode: "image", prompt: "编辑表情", config, nodes: currentNodes, connections: currentConnections, previousMayRetry: false });
    const prepared = build();
    expect(prepared.nodeId).not.toBe(result.id);
    expect(generatedNode(prepared).metadata?.emotionEdit).toEqual(emotionEdit);
    expect(prepared.references.image).toEqual([crop.id, character.id]);
    expect(prepared.connections.filter(edge => edge.toNodeId === prepared.nodeId).map(edge => edge.fromNodeId)).toEqual([crop.id, character.id]);
    expect(() => build(nodes, [...connections].reverse())).toThrow("表情参考素材已变化");
    const multiple = nodes.map(node => node.id === result.id ? { ...node, metadata: { ...node.metadata, count: 2 } } : node);
    expect(() => build(multiple)).toThrow("表情参考素材已变化");
}));

test("JSON multi-image generation retains both ordinary references in the selected order", async () => withTeam(async ({ team, config }) => {
    const sources = ["a", "b"].map((id) => createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { status: "success", storageKey: "resource:" + id }));
    const [first, second] = sources;
    const target = createCanvasNode(CanvasNodeType.Video, { x: 500, y: 0 }, { model: "fixture::video", videoEditOperation: "reference_to_video", videoReferenceOrder: [second.id, first.id] });
    const connections = sources.map(node => ({ id: "edge-" + node.id, fromNodeId: node.id, toNodeId: target.id }));
    const prepared = prepareTeamGenerationNode({ session: team, source: target, mode: "video", prompt: "使用 @图片1 和 @图片2", config, nodes: [...sources, target], connections, previousMayRetry: false });
    expect(prepared.references.image).toEqual([second.id, first.id]);
    expect(generatedNode(prepared).metadata?.composerContent).toBe("使用 @图片2 和 @图片1");
}, "newapi-video-references"));

test("team assets are read from authenticated team records and ready resources", async () => withTeam(async ({ team, paths, documents, resources }) => {
    const prompt = "@[asset:picture] @[asset:clip] @[asset:sound] @[asset:words] @[asset:picture]";
    const snapshots = await loadTeamGenerationAssets(team, prompt);
    expect(snapshots.map((item) => item.asset.kind)).toEqual(["image", "video", "audio", "text"]);
    expect(snapshots.map((item) => item.asset.id)).toEqual(["picture", "clip", "sound", "words"]);
    expect(snapshots[0].asset.data.storageKey).toBe("resource:image-resource");
    expect(paths.every((path: string) => path.startsWith("/team/"))).toBe(true);
    await verifyTeamGenerationAssetsUnchanged(team, prompt, snapshots);
    documents.get("words").teamRevision = revision("e");
    documents.get("words").data.content = "changed";
    await expect(verifyTeamGenerationAssetsUnchanged(team, prompt, snapshots)).rejects.toThrow("已变化");
    documents.get("picture").data.storageKey = "resource:outside-team";
    await expect(loadTeamGenerationAssets(team, "@[asset:picture]")).rejects.toThrow("unavailable");
    documents.get("picture").data.storageKey = "resource:image-resource";
    resources.get("image-resource").status = "pending";
    await expect(loadTeamGenerationAssets(team, "@[asset:picture]")).rejects.toThrow("不可用");
    await expect(verifyTeamGenerationAssetsUnchanged(team, prompt, snapshots)).rejects.toThrow("不可用");
}));

test("missing, foreign, archived, malformed and unverifiable assets fail closed", async () => withTeam(async ({ team, documents, resources }) => {
    await expect(loadTeamGenerationAssets(team, "@[asset:missing]")).rejects.toThrow("unavailable");
    documents.get("words").id = "different";
    await expect(loadTeamGenerationAssets(team, "@[asset:words]")).rejects.toThrow("不可用");
    documents.get("words").id = "words";
    documents.get("words").teamRevision = "not-a-revision";
    await expect(loadTeamGenerationAssets(team, "@[asset:words]")).rejects.toThrow("版本");
    documents.get("words").teamRevision = revision("d");
    documents.get("words").status = "archived";
    await expect(loadTeamGenerationAssets(team, "@[asset:words]")).rejects.toThrow("不可用");
    documents.get("words").status = "confirmed";
    documents.get("words").data.content = "嵌套 @[asset:picture]";
    await expect(loadTeamGenerationAssets(team, "@[asset:words]")).rejects.toThrow("内嵌引用");
    documents.get("picture").data.storageKey = "file:local-only";
    await expect(loadTeamGenerationAssets(team, "@[asset:picture]")).rejects.toThrow("资源");
    documents.get("picture").data.storageKey = "resource:image-resource";
    resources.get("image-resource").kind = "video";
    await expect(loadTeamGenerationAssets(team, "@[asset:picture]")).rejects.toThrow("不可用");
    resources.get("image-resource").kind = "image";
    resources.get("image-resource").id = "different";
    await expect(loadTeamGenerationAssets(team, "@[asset:picture]")).rejects.toThrow("不匹配");
    const controller = new AbortController();
    controller.abort();
    await expect(loadTeamGenerationAssets(team, "@[asset:picture]", controller.signal)).rejects.toMatchObject({ name: "AbortError" });
}));

test("switching teams during a lookup cannot reuse the old response", async () => withTeam(async ({ team }) => {
    const previous = apiClient.defaults.adapter as any;
    let replacement: any;
    apiClient.defaults.adapter = async (request) => {
        const response = await previous(request);
        if (request.url === "/team/assets/words") {
            endTeamCanvasSession(team);
            replacement = startTeamCanvasSession({ ...auth, member: { ...auth.member, teamId: "other-team" } }, "canvas");
        }
        return response;
    };
    try {
        await expect(loadTeamGenerationAssets(team, "@[asset:words]")).rejects.toThrow("团队已切换");
    } finally {
        if (replacement) endTeamCanvasSession(replacement);
        apiClient.defaults.adapter = previous;
    }
}));

test("mixed media and text match personal prompt and reference ordering, including retry", async () => withTeam(async ({ team, config }) => {
    const source = createCanvasNode(CanvasNodeType.Video, { x: 0, y: 0 }, { model: config.videoModel, seconds: "5" });
    const existing = createCanvasNode(CanvasNodeType.Image, { x: -400, y: 0 }, { content: "/api/team/resources/existing/file", storageKey: "resource:existing", mimeType: "image/png" });
    const nodes = [existing, source];
    const connections = [{ id: "existing-edge", fromNodeId: existing.id, toNodeId: source.id }];
    const prompt = "@[asset:picture] 配合 @[node:" + existing.id + "]，@[asset:clip] 和 @[asset:sound]，文字 @[asset:words]";
    const snapshots = await loadTeamGenerationAssets(team, prompt);
    const raw = buildNodeGenerationContext(source.id, nodes, connections, prompt, snapshots.map((item) => item.asset), true, { preserveMediaBindings: true });
    const selectedConfig = { ...config, model: config.videoModel };
    const expected = compileNodeGenerationReferences(raw, selectedConfig, buildVideoGenerationMetadata(source, raw, selectedConfig).videoEditOperation);
    const input = { session: team, source, mode: "video" as const, prompt, config, nodes, connections, previousMayRetry: false, assetSnapshots: snapshots };
    const prepared = prepareTeamGenerationNode(input);
    const target = generatedNode(prepared);
    expect(target.metadata?.composerContent).toBe(expected.prompt);
    expect(target.metadata?.composerContent).not.toContain("@[asset:");
    expect(source.metadata?.composerContent).not.toBe(expected.prompt);
    const idFor = (id: string) => prepared.nodes.find((node) => (node.metadata as any)?.teamGenerationAssetId === id)?.id || id;
    expect(prepared.references.image).toEqual(expected.referenceImages.map((item) => idFor(item.id)));
    expect(prepared.references.video).toEqual(expected.referenceVideos.map((item) => idFor(item.id)));
    expect(prepared.references.audio).toEqual(expected.referenceAudios.map((item) => idFor(item.id)));
    for (const id of [...prepared.references.image, ...prepared.references.video, ...prepared.references.audio]) {
        const node = prepared.nodes.find((item) => item.id === id)!;
        expect(node.metadata?.storageKey?.startsWith("resource:")).toBe(true);
        expect(prepared.connections.some((edge) => edge.fromNodeId === id && edge.toNodeId === target.id)).toBe(true);
    }
    const textNode = prepared.nodes.find((node) => (node.metadata as any)?.teamGenerationAssetId === "words")!;
    expect(textNode.metadata?.content).toBe("红色小船 🌊");
    expect(prepared.connections.some((edge) => edge.fromNodeId === textNode.id && edge.toNodeId === target.id)).toBe(true);
    verifyTeamGenerationQuote(quoted(prepared, "video"), { mode: "video", modelKey: prepared.modelKey, references: prepared.references, nodes: prepared.nodes });
    const mismatched = { ...quoted(prepared, "video"), referenceNodeIds: [...prepared.references.image].reverse().concat(prepared.references.video, prepared.references.audio) };
    expect(() => verifyTeamGenerationQuote(mismatched, { mode: "video", modelKey: prepared.modelKey, references: prepared.references, nodes: prepared.nodes })).toThrow("不一致");
    const retried = prepareTeamGenerationNode({ ...input, source: target, prompt: target.metadata?.composerContent || "", nodes: prepared.nodes, connections: prepared.connections, previousMayRetry: true });
    expect(generatedNode(retried).metadata?.composerContent).toBe(expected.prompt);
    expect(retried.references).toEqual(prepared.references);
    expect(retried.nodes.filter((node) => (node.metadata as any)?.teamGenerationAssetId === "picture")).toHaveLength(1);
    const copiedFields = ["model", "prompt", "composerContent", "teamGenerationPromptInput", "teamGenerationCompiledPrompt", "count", "seconds", "size", "vquality", "generateAudio"];
    const copiedMetadata = Object.fromEntries(copiedFields.filter((field) => field in target.metadata).map((field) => [field, (target.metadata as any)[field]]));
    const batchChild = { ...target, id: "failed-batch-child", metadata: { ...copiedMetadata, status: "error" as const, taskId: "failed-task" } };
    const copiedEdges = prepared.connections.filter((edge) => edge.toNodeId === target.id).map((edge) => ({ ...edge, id: `copy-${edge.id}`, toNodeId: batchChild.id }));
    const batchRetry = prepareTeamGenerationNode({ ...input, source: batchChild, prompt: batchChild.metadata.composerContent || "", nodes: [...prepared.nodes, batchChild], connections: [...prepared.connections, ...copiedEdges], previousMayRetry: true });
    expect(generatedNode(batchRetry).metadata?.composerContent).toBe(expected.prompt);
    expect(batchRetry.references).toEqual(prepared.references);
    const reused = prepareTeamGenerationNode({ ...input, nodes: prepared.nodes, connections: prepared.connections });
    expect(reused.nodeId).toBe(prepared.nodeId);
    expect(reused.nodes.length).toBe(prepared.nodes.length);
}));

test("转换图片引用保留节点身份和顺序，并拒绝过期或不一致的来源", async () => withTeam(async ({ team, config }) => {
    const original = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { storageKey: "resource:original", mimeType: "image/png" });
    const conversion = createCanvasNode(CanvasNodeType.MediaConversion, { x: 100, y: 0 }, {
        storageKey: "resource:converted", mimeType: "image/png", mediaConversion: { schemaVersion: 1, operation: "grayscale", status: "completed", outputKind: "image", sourceNodeId: original.id, sourceFingerprint: mediaConversionSourceFingerprint(original), resultStorageKey: "resource:converted" },
    });
    const other = createCanvasNode(CanvasNodeType.Image, { x: 200, y: 0 }, { storageKey: "resource:other", mimeType: "image/png" });
    const target = createCanvasNode(CanvasNodeType.Image, { x: 300, y: 0 }, { model: config.imageModel });
    const nodes = [original, conversion, other, target];
    const connections = [
        { id: "source-conversion", fromNodeId: original.id, toNodeId: conversion.id },
        { id: "conversion-target", fromNodeId: conversion.id, toNodeId: target.id },
        { id: "other-target", fromNodeId: other.id, toNodeId: target.id },
    ];
    const build = (currentNodes = nodes, edges = connections) => prepareTeamGenerationNode({ session: team, source: currentNodes.find((item) => item.id === target.id)!, mode: "image", prompt: "参考两张图片", config, nodes: currentNodes, connections: edges, previousMayRetry: false });
    const prepared = build();
    expect(prepared.references.image).toEqual([conversion.id, other.id]);
    const expected = { mode: "image" as const, modelKey: prepared.modelKey, references: prepared.references, nodes: prepared.nodes, connections: prepared.connections };
    const quote = quoted(prepared, "image");
    verifyTeamGenerationQuote(quote, expected);
    expect(() => verifyTeamGenerationQuote({ ...quote, referenceNodeIds: [other.id, conversion.id] }, expected)).toThrow("不一致");
    expect(() => verifyTeamGenerationQuote({ ...quote, referenceNodeIds: [other.id] }, expected)).toThrow("尚未提交");
    expect(() => verifyTeamGenerationQuote({ ...quote, pricing: { ...quote.pricing, referenceImages: 1 } }, expected)).toThrow("参考数量");
    expect(() => verifyTeamGenerationQuote({ ...quote, pricing: { ...quote.pricing, referenceImages: undefined } }, expected)).toThrow("参考数量");
    const changed = (metadata: typeof conversion.metadata) => nodes.map((node) => node.id === conversion.id ? { ...node, metadata } : node);
    expect(() => build(changed({ ...conversion.metadata, storageKey: "image:local-only" }))).toThrow("转换");
    expect(() => build(changed({ ...conversion.metadata, mediaConversion: { ...conversion.metadata!.mediaConversion!, outputKind: "video" } }))).toThrow("转换");
    expect(() => build(changed({ ...conversion.metadata, mediaConversion: { ...conversion.metadata!.mediaConversion!, sourceFingerprint: "v1-stale" } }))).toThrow("转换");
    expect(() => build(changed({ ...conversion.metadata, mediaConversion: { ...conversion.metadata!.mediaConversion!, status: "processing" } }))).toThrow("转换");
    expect(() => build(nodes, [...connections, { id: "second-source", fromNodeId: other.id, toNodeId: conversion.id }])).toThrow("转换");
}));

test("团队转换按规范化来源保存指纹，真实来源变化不会被修复成有效引用", async () => withTeam(async ({ team, config }) => {
    const original = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { storageKey: "resource:original", content: "blob:fixture-preview", mimeType: "image/png" });
    const conversion = createCanvasNode(CanvasNodeType.MediaConversion, { x: 100, y: 0 }, { storageKey: "resource:converted", mediaConversion: { schemaVersion: 1, operation: "grayscale", status: "completed", outputKind: "image", sourceNodeId: original.id, sourceFingerprint: mediaConversionSourceFingerprint(original), resultStorageKey: "resource:converted" } });
    const target = createCanvasNode(CanvasNodeType.Image, { x: 200, y: 0 }, { model: config.imageModel });
    const edges = [{ id: "source", fromNodeId: original.id, toNodeId: conversion.id }, { id: "target", fromNodeId: conversion.id, toNodeId: target.id }];
    const normalized = normalizeTeamConversionSources([original, conversion, target], edges, [target.id]);
    const savedSource = normalized.find((node) => node.id === original.id)!;
    const savedConversion = normalized.find((node) => node.id === conversion.id)!;
    expect(savedSource.metadata?.content).toContain("/team/resources/original/file");
    expect(savedConversion.metadata?.mediaConversion?.sourceFingerprint).toBe(mediaConversionSourceFingerprint(savedSource));
    expect(prepareTeamGenerationNode({ session: team, source: target, mode: "image", prompt: "绘制", config, nodes: normalized, connections: edges, previousMayRetry: false }).references.image).toEqual([conversion.id]);
    const changed = { ...original, metadata: { ...original.metadata, storageKey: "resource:different" } };
    const stale = normalizeTeamConversionSources([changed, conversion, target], edges, [target.id]);
    expect(() => prepareTeamGenerationNode({ session: team, source: target, mode: "image", prompt: "绘制", config, nodes: stale, connections: edges, previousMayRetry: false })).toThrow("转换");
    const configNode = createCanvasNode(CanvasNodeType.Config, { x: 400, y: 0 }, {});
    const configEdges = [{ id: "source", fromNodeId: original.id, toNodeId: conversion.id }, { id: "configuration", fromNodeId: target.id, toNodeId: configNode.id }, { id: "reference", fromNodeId: conversion.id, toNodeId: configNode.id }];
    const configured = normalizeTeamConversionSources([original, conversion, target, configNode], configEdges, [target.id]);
    const configuredSource = configured.find((node) => node.id === original.id)!;
    expect(configured.find((node) => node.id === conversion.id)?.metadata?.mediaConversion?.sourceFingerprint).toBe(mediaConversionSourceFingerprint(configuredSource));
}));

test("绘图作为图片报价时保留连接顺序并检查版本和数量", async () => withTeam(async ({ team, config }) => {
    const drawing = createCanvasNode(CanvasNodeType.Drawing, { x: 0, y: 0 }, { drawingId: "sketch", drawingRevision: 2, drawingShapeCount: 1, drawingPageCount: 1 });
    const image = createCanvasNode(CanvasNodeType.Image, { x: 100, y: 0 }, { storageKey: "resource:image", mimeType: "image/png" });
    const target = createCanvasNode(CanvasNodeType.Image, { x: 200, y: 0 }, { model: config.imageModel });
    const nodes = [drawing, image, target];
    const connections = [{ id: "draw", fromNodeId: drawing.id, toNodeId: target.id }, { id: "image", fromNodeId: image.id, toNodeId: target.id }];
    const build = (current = nodes) => prepareTeamGenerationNode({ session: team, source: target, mode: "image", prompt: "绘制", config, nodes: current, connections, previousMayRetry: false });
    const prepared = build();
    expect(prepared.references.image).toEqual([drawing.id, image.id]);
    const expected = { mode: "image" as const, modelKey: prepared.modelKey, references: prepared.references, nodes: prepared.nodes, connections: prepared.connections };
    verifyTeamGenerationQuote(quoted(prepared, "image"), expected);
    expect(() => verifyTeamGenerationQuote({ ...quoted(prepared, "image"), pricing: { ...quoted(prepared, "image").pricing, referenceImages: 1 } }, expected)).toThrow("参考数量");
    for (const metadata of [{ ...drawing.metadata, drawingRevision: 0 }, { ...drawing.metadata, drawingShapeCount: 0 }, { ...drawing.metadata, generationErrorCode: "canvas_conflict" }]) {
        expect(() => build(nodes.map((node) => node.id === drawing.id ? { ...node, metadata } : node))).toThrow("绘图");
    }
}));

test("转换图片报价未包含原引用或被拒绝时不确认、不提交", async () => withTeam(async ({ team, config }) => {
    const original = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { storageKey: "resource:original", mimeType: "image/png" });
    const conversion = createCanvasNode(CanvasNodeType.MediaConversion, { x: 100, y: 0 }, { storageKey: "resource:converted", mediaConversion: { schemaVersion: 1, operation: "grayscale", status: "completed", outputKind: "image", sourceNodeId: original.id, sourceFingerprint: mediaConversionSourceFingerprint(original), resultStorageKey: "resource:converted" } });
    const target = createCanvasNode(CanvasNodeType.Image, { x: 200, y: 0 }, { model: config.imageModel });
    const nodesRef = { current: [original, conversion, target] };
    const connectionsRef = { current: [{ id: "source", fromNodeId: original.id, toNodeId: conversion.id }, { id: "target", fromNodeId: conversion.id, toNodeId: target.id }] };
    const memory = new Map<string, any>();
    let canvasRevision = 1, confirmations = 0, submissions = 0, rejectQuote = false;
    const coordinator = createTeamCanvasGenerationCoordinator({
        read: async (key) => memory.get(key), write: async (key, value) => { memory.set(key, value); }, remove: async (key) => { memory.delete(key); }, check: () => {}, createId: () => "operation",
        quote: async (_token, _canvas, nodeId) => {
            if (rejectQuote) throw new Error("unsupported reference");
            return { canvasId: "canvas", nodeId, canvasRevision, configRevision: 4, referenceNodeIds: [], pricing: { rateRevision: 5, modelKey: "fixture::image", kind: "image", resolution: "1024x1024", durationMs: 0, points: 8, pointsPerSecond: 0 } };
        },
        quoteBatch: async () => { throw new Error("unexpected batch"); }, submit: async () => { submissions++; throw new Error("unexpected submit"); }, submitBatch: async () => { submissions++; throw new Error("unexpected batch submit"); }, canvas: async () => { throw new Error("unexpected canvas"); },
    });
    const ports = { generate: coordinator.generate, persist: async () => { canvasRevision++; }, project: () => ({ revision: canvasRevision }), readCanvas: async () => ({ id: "canvas", revision: canvasRevision, nodes: nodesRef.current, connections: connectionsRef.current }), sync: async () => {} };
    const input = { session: team, nodeId: target.id, mode: "image" as const, prompt: "绘制", config, nodesRef, connectionsRef, setNodes: () => {}, setConnections: () => {}, signal: new AbortController().signal, confirm: async () => { confirmations++; return true; } };
    await expect(executeTeamCanvasGeneration(input, ports)).rejects.toThrow("不一致");
    rejectQuote = true;
    await expect(executeTeamCanvasGeneration(input, ports)).rejects.toThrow("转换图片暂时无法完成积分报价");
    expect(confirmations).toBe(0);
    expect(submissions).toBe(0);
    expect(memory.size).toBe(0);
}));

test("转换来源保存读回不一致时停止报价和提交", async () => withTeam(async ({ team, config }) => {
    const source = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { storageKey: "resource:original", content: "blob:preview", mimeType: "image/png" });
    const conversion = createCanvasNode(CanvasNodeType.MediaConversion, { x: 100, y: 0 }, { storageKey: "resource:converted", mediaConversion: { schemaVersion: 1, operation: "grayscale", status: "completed", outputKind: "image", sourceNodeId: source.id, sourceFingerprint: mediaConversionSourceFingerprint(source), resultStorageKey: "resource:converted" } });
    const target = createCanvasNode(CanvasNodeType.Image, { x: 200, y: 0 }, { model: config.imageModel });
    const nodesRef = { current: [source, conversion, target] };
    const connectionsRef = { current: [{ id: "source", fromNodeId: source.id, toNodeId: conversion.id }, { id: "target", fromNodeId: conversion.id, toNodeId: target.id }] };
    let quotes = 0, submissions = 0;
    const coordinator = createTeamCanvasGenerationCoordinator({ read: async () => undefined, write: async () => {}, remove: async () => {}, check: () => {}, createId: () => "operation", quote: async () => { quotes++; throw new Error("unexpected quote"); }, quoteBatch: async () => { throw new Error("unexpected batch"); }, submit: async () => { submissions++; throw new Error("unexpected submit"); }, submitBatch: async () => { throw new Error("unexpected submit"); }, canvas: async () => { throw new Error("unexpected canvas"); } });
    const ports = { generate: coordinator.generate, persist: async () => {}, project: () => ({ revision: 2 }), readCanvas: async () => ({ id: "canvas", revision: 2, nodes: nodesRef.current.map((node) => node.id === source.id ? { ...node, metadata: { ...node.metadata, storageKey: "resource:replaced" } } : node), connections: connectionsRef.current }), sync: async () => {} };
    await expect(executeTeamCanvasGeneration({ session: team, nodeId: target.id, mode: "image", prompt: "绘制", config, nodesRef, connectionsRef, setNodes: () => {}, setConnections: () => {}, signal: new AbortController().signal, confirm: async () => true }, ports)).rejects.toThrow("已保存画布不一致");
    expect(quotes).toBe(0); expect(submissions).toBe(0);
}));

test("audio pricing checks expanded text length and rejects mismatched quotes", async () => withTeam(async ({ team, config }) => {
    const source = createCanvasNode(CanvasNodeType.Audio, { x: 0, y: 0 }, { model: config.audioModel });
    const prompt = "朗读 @[asset:words]";
    const snapshots = await loadTeamGenerationAssets(team, prompt);
    const prepared = prepareTeamGenerationNode({ session: team, source, mode: "audio", prompt, config, nodes: [source], connections: [], previousMayRetry: false, assetSnapshots: snapshots });
    const compiled = generatedNode(prepared).metadata?.composerContent || "";
    expect(compiled).toContain("红色小船 🌊");
    expect(compiled).not.toContain("@[asset:words]");
    const correct = quoted(prepared, "audio");
    verifyTeamGenerationQuote(correct, { mode: "audio", modelKey: prepared.modelKey, references: prepared.references, nodes: prepared.nodes });
    expect(() => verifyTeamGenerationQuote({ ...correct, pricing: { ...correct.pricing, textCharacters: Array.from(compiled).length + 1 } }, { mode: "audio", modelKey: prepared.modelKey, references: prepared.references, nodes: prepared.nodes })).toThrow("文字长度");
}));

test("canvas edits during asset lookup stop before saving or quoting", async () => withTeam(async ({ team, config }) => {
    const source = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { model: config.imageModel });
    const nodesRef = { current: [source] };
    const connectionsRef = { current: [] as any[] };
    const previous = apiClient.defaults.adapter as any;
    let release!: () => void;
    let signalRequested!: () => void;
    const wait = new Promise<void>((resolve) => { release = resolve; });
    const requested = new Promise<void>((resolve) => { signalRequested = resolve; });
    apiClient.defaults.adapter = async (request) => {
        if (request.url === "/team/assets/words") { signalRequested(); await wait; }
        return previous(request);
    };
    const memory = new Map<string, any>();
    let saved = 0;
    let quoted = 0;
    const coordinator = createTeamCanvasGenerationCoordinator({
        read: async (key) => memory.get(key), write: async (key, value) => { memory.set(key, value); }, remove: async (key) => { memory.delete(key); }, check: () => {}, createId: () => "new-operation",
        quote: async () => { quoted++; throw new Error("unexpected quote"); }, quoteBatch: async () => { throw new Error("unexpected batch"); },
        submit: async () => { throw new Error("unexpected submit"); }, submitBatch: async () => { throw new Error("unexpected batch submit"); }, canvas: async () => { throw new Error("unexpected canvas"); },
    });
    const ports = { generate: coordinator.generate, persist: async () => { saved++; }, project: () => ({ revision: 1 }), sync: async () => {} };
    const input = { session: team, nodeId: source.id, mode: "image" as const, prompt: "@[asset:words]", config, nodesRef, connectionsRef, setNodes: () => {}, setConnections: () => {}, signal: new AbortController().signal, confirm: async () => true };
    try {
        const pending = executeTeamCanvasGeneration(input, ports);
        await requested;
        nodesRef.current = [{ ...source, title: "用户的新编辑" }];
        release();
        await expect(pending).rejects.toThrow("画布已变化");
        expect(saved).toBe(0);
        expect(quoted).toBe(0);
        expect(memory.size).toBe(0);
    } finally {
        release();
        apiClient.defaults.adapter = previous;
    }
}));

test("asset changes during confirmation stop submission; lost receipts replay the original operation", async () => withTeam(async ({ team, config, documents, paths }) => {
    const original = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { model: config.imageModel });
    const nodesRef = { current: [original] };
    const connectionsRef = { current: [] as any[] };
    let server: any = { id: "canvas", revision: 1, nodes: nodesRef.current, connections: [] };
    const memory = new Map<string, any>();
    const charges = new Map<string, any>();
    const requests: string[] = [];
    const quotedTexts: string[] = [];
    let operation = 0;
    let loseReceipt = false;
    const coordinator = createTeamCanvasGenerationCoordinator({
        read: async (key) => memory.get(key), write: async (key, value) => { memory.set(key, structuredClone(value)); }, remove: async (key) => { memory.delete(key); }, check: () => {}, createId: () => `operation-${++operation}`,
        quote: async (_token, _canvas, nodeId) => {
            const target = server.nodes.find((node: any) => node.id === nodeId);
            quotedTexts.push(target.metadata.composerContent);
            const references = server.connections.filter((edge: any) => edge.toNodeId === nodeId).map((edge: any) => server.nodes.find((node: any) => node.id === edge.fromNodeId)).filter((node: any) => ["image", "video", "audio"].includes(node?.type)).map((node: any) => node.id);
            return { canvasId: "canvas", nodeId, canvasRevision: server.revision, configRevision: 4, referenceNodeIds: references, pricing: { rateRevision: 5, modelKey: "fixture::image", kind: "image", resolution: "1024x1024", durationMs: 0, points: 8, pointsPerSecond: 0 } };
        },
        quoteBatch: async () => { throw new Error("unexpected batch"); },
        submit: async (_token, request) => {
            requests.push(request.operationId);
            let charge = charges.get(request.operationId);
            const replayed = Boolean(charge);
            if (!charge) {
                charge = { id: "charge", memberId: "member", canvasId: "canvas", nodeId: request.nodeId, taskId: "task", status: "reserved", points: 8 };
                charges.set(request.operationId, charge);
                server = { ...server, revision: server.revision + 1, nodes: server.nodes.map((node: any) => node.id === request.nodeId ? { ...node, metadata: { ...node.metadata, taskId: "task" } } : node) };
            }
            if (loseReceipt) { loseReceipt = false; throw new Error("lost response"); }
            return { charge, replayed };
        },
        submitBatch: async () => { throw new Error("unexpected batch"); },
        canvas: async () => server,
    });
    const ports = {
        generate: coordinator.generate,
        persist: async (_id: string, patch: any) => { server = { ...server, ...structuredClone(patch), revision: server.revision + 1 }; },
        project: () => server,
        sync: async (_session: any, result: any[]) => { expect(server.nodes.some((node: any) => node.id === result[0].nodeId && node.metadata.taskId === result[0].taskId)).toBe(true); },
    };
    const prompt = "画面 @[asset:words] 和 @[asset:picture]";
    const input = { session: team, nodeId: original.id, mode: "image" as const, prompt, config, nodesRef, connectionsRef,
        setNodes: (value: any) => { nodesRef.current = value; }, setConnections: (value: any) => { connectionsRef.current = value; }, signal: new AbortController().signal,
        confirm: async () => { documents.get("words").teamRevision = revision("e"); documents.get("words").data.content = "蓝色小船"; return true; },
    };
    await expect(executeTeamCanvasGeneration(input, ports)).rejects.toThrow("素材已变化");
    expect(memory.size).toBe(0);
    expect(charges.size).toBe(0);
    expect(quotedTexts[0]).toContain("红色小船");
    input.confirm = async () => true;
    loseReceipt = true;
    await expect(executeTeamCanvasGeneration(input, ports)).rejects.toThrow("尚未确认");
    expect(quotedTexts[1]).toContain("蓝色小船");
    expect(charges.size).toBe(1);
    expect(memory.has(teamCanvasIntentKey(team))).toBe(true);
    const readsBeforeRecovery = paths.filter((path: string) => path.startsWith("/team/assets/")).length;
    expect(await executeTeamCanvasGeneration(input, ports)).toEqual({ recovered: true, submitted: false });
    expect(requests).toEqual(["operation-1", "operation-1"]);
    expect(charges.size).toBe(1);
    expect(memory.size).toBe(0);
    expect(paths.filter((path: string) => path.startsWith("/team/assets/")).length).toBe(readsBeforeRecovery);
}));
