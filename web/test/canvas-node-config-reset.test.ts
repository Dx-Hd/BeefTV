import { describe, expect, test } from "bun:test";
import { applyNodeConfigPatch, createCanvasNode } from "../src/lib/canvas/canvas-project-domain";
import { ensureMediaNodeMinimumSize, resizeEmptyVideoNode } from "../src/lib/canvas/canvas-node-size";
import { buildGenerationConfig } from "../src/lib/canvas/canvas-generation-config";
import { resetInterruptedGeneration } from "../src/lib/canvas/canvas-project-generation";
import { modelCapabilityConfigFor } from "../src/lib/model-capabilities";
import { createModelChannel, defaultConfig, effectiveConfigForCustomChannels } from "../src/stores/use-config-store";
import { CanvasNodeType, type CanvasNodeData } from "../src/types/canvas";

function imageNode(metadata: Record<string, unknown> = {}): CanvasNodeData {
    return {
        id: "image-1",
        type: CanvasNodeType.Image,
        title: "图片",
        position: { x: 0, y: 0 },
        width: 400,
        height: 400,
        metadata: metadata as CanvasNodeData["metadata"],
    };
}

describe("空视频节点比例", () => {
    const center = { x: 500, y: 400 };
    const expectCenter = (node: CanvasNodeData) => {
        expect(node.position.x + node.width / 2).toBeCloseTo(center.x);
        expect(node.position.y + node.height / 2).toBeCloseTo(center.y);
    };

    test("创建时使用已选比例，切换比例保持中心点", () => {
        const node = createCanvasNode(CanvasNodeType.Video, center, { size: "9:16" });
        expect(node.width / node.height).toBeCloseTo(9 / 16);
        expect(node.width).toBeGreaterThanOrEqual(420);
        expectCenter(node);
        expect(node.width).toBeCloseTo(420, 6);
        expect(node.height).toBeCloseTo((420 * 16) / 9, 6);
        const landscape = applyNodeConfigPatch(node, { size: "16:9" });
        expect([landscape.width, landscape.height]).toEqual([720, 405]);
        expectCenter(landscape);
        expect(ensureMediaNodeMinimumSize(node)).toEqual(node);
    });

    test("没有节点级比例时使用模型实际配置，后续仍可切换", () => {
        const node = createCanvasNode(CanvasNodeType.Video, center);
        const config = buildGenerationConfig({ ...defaultConfig, size: "9:16" }, node, "video");
        const initialized = resizeEmptyVideoNode(node, config.size);
        expect(node.width).toBeGreaterThanOrEqual(420);
        expect(initialized.width / initialized.height).toBeCloseTo(9 / 16);
        expect(initialized.width).toBeGreaterThanOrEqual(420);
        expect(initialized.metadata?.size).toBeUndefined();
        expect(applyNodeConfigPatch(initialized, { size: "1:1" }).width / applyNodeConfigPatch(initialized, { size: "1:1" }).height).toBeCloseTo(1);
        expectCenter(initialized);
    });

    test("重新打开画布时保留旧空视频的保存尺寸和位置", () => {
        const node = createCanvasNode(CanvasNodeType.Video, center);
        const saved = { ...node, metadata: { ...node.metadata, size: "9:16" } };
        expect(resetInterruptedGeneration([saved])[0]).toBe(saved);
    });

    test("重新选择比例覆盖旧手动尺寸并保持中心点", () => {
        const saved = { ...createCanvasNode(CanvasNodeType.Video, center), width: 300, height: 200, position: { x: center.x - 150, y: center.y - 100 }, metadata: { size: "16:9", manualSize: true } } as CanvasNodeData;
        const changed = applyNodeConfigPatch(saved, { size: "9:16" });
        expect(changed.width).toBeCloseTo(420, 6);
        expect(changed.height).toBeCloseTo((420 * 16) / 9, 6);
        expect(changed.metadata?.manualSize).toBe(false);
        expectCenter(changed);
        expect(applyNodeConfigPatch(changed, { size: "16:9" })).toMatchObject({ width: 720, height: 405 });
        expect(ensureMediaNodeMinimumSize(changed)).toBe(changed);
    });

    test("保留已有素材及锁定、工作流节点，自动适配不覆盖无法辨别的旧尺寸", () => {
        const node = createCanvasNode(CanvasNodeType.Video, center);
        const variants = [
            ...["content", "storageKey", "previewContent", "fileUpload"].map((key) => ({ ...node, metadata: { ...node.metadata, [key]: key === "fileUpload" ? {} : "resource" } })),
            { ...node, metadata: { ...node.metadata, locked: true } },
            { ...node, metadata: { ...node.metadata, workflowSlot: true } },
        ] as CanvasNodeData[];
        for (const saved of variants) {
            const changed = applyNodeConfigPatch(saved, { size: "9:16" });
            expect([changed.width, changed.height, changed.position]).toEqual([saved.width, saved.height, saved.position]);
            const restored = ensureMediaNodeMinimumSize(changed);
            expect([restored.width, restored.height, restored.position]).toEqual([saved.width, saved.height, saved.position]);
        }
        const historical = { ...node, width: 350, height: 210 };
        expect(resizeEmptyVideoNode(historical, "9:16")).toBe(historical);
        const historicalWithSize = { ...node, width: 350, height: 210, metadata: { ...node.metadata, size: "16:9" } };
        expect(resizeEmptyVideoNode(historicalWithSize, "9:16")).toBe(historicalWithSize);
    });
});

describe("音频节点尺寸", () => {
    test("打开画布时只调整旧的默认尺寸，保留媒体和手动布局", () => {
        const source: CanvasNodeData = {
            id: "audio-1", type: CanvasNodeType.Audio, title: "旁白", position: { x: 12, y: 34 }, width: 320, height: 320,
            metadata: { content: "/api/resources/audio/file", storageKey: "resource:audio", durationMs: 2904, status: "success" },
        };
        const [restored] = resetInterruptedGeneration([source]);
        expect(restored).toEqual({ ...source, height: 148 });
        expect(resetInterruptedGeneration([restored])[0]).toBe(restored);
        for (const metadata of [{ manualSize: true }, { freeResize: true }, { locked: true }, { workflowSlot: true }]) {
            const protectedNode = { ...source, metadata: { ...source.metadata, ...metadata } } as CanvasNodeData;
            expect(resetInterruptedGeneration([protectedNode])[0]).toBe(protectedNode);
        }
        const customSize = { ...source, width: 400, height: 240 };
        expect(resetInterruptedGeneration([customSize])[0]).toBe(customSize);
    });
});

describe("applyNodeConfigPatch 模型切换清理生成参数", () => {
    test("切换模型标识时清理旧模型的能力档位参数，回落全局配置", () => {
        const node = imageNode({
            model: "default::gpt-image-2",
            size: "1:1",
            quality: "high",
            count: 2,
            transparentBackground: "true",
        });
        const next = applyNodeConfigPatch(node, { model: "default::grok-imagine-video" });
        expect(next.metadata?.model).toBe("default::grok-imagine-video");
        expect(next.metadata?.size).toBeUndefined();
        expect(next.metadata?.quality).toBeUndefined();
        expect(next.metadata?.count).toBeUndefined();
        expect(next.metadata?.transparentBackground).toBeUndefined();
    });

    test("视频参数随模型切换一并清理", () => {
        const node = imageNode({
            model: "default::seedance-video",
            seconds: "10",
            vquality: "1080p",
            generateAudio: "true",
            watermark: "false",
            draft: "true",
            returnLastFrame: "true",
        });
        const next = applyNodeConfigPatch(node, { model: "default::veo-3" });
        expect(next.metadata?.seconds).toBeUndefined();
        expect(next.metadata?.vquality).toBeUndefined();
        expect(next.metadata?.generateAudio).toBeUndefined();
        expect(next.metadata?.watermark).toBeUndefined();
        expect(next.metadata?.draft).toBeUndefined();
        expect(next.metadata?.returnLastFrame).toBeUndefined();
    });

    test("视频生成配置仅在 480p 时保留 videoDraft 并透传 videoReturnLastFrame", () => {
        const draft480 = buildGenerationConfig(
            defaultConfig,
            {
                id: "video-1",
                type: CanvasNodeType.Video,
                title: "视频",
                position: { x: 0, y: 0 },
                width: 400,
                height: 300,
                metadata: {
                    vquality: "480p",
                    draft: "true",
                    returnLastFrame: "true",
                },
            },
            "video",
        );
        expect(draft480.videoDraft).toBe("true");
        expect(draft480.videoReturnLastFrame).toBe("true");

        const draft720 = buildGenerationConfig(
            defaultConfig,
            {
                id: "video-2",
                type: CanvasNodeType.Video,
                title: "视频",
                position: { x: 0, y: 0 },
                width: 400,
                height: 300,
                metadata: {
                    vquality: "720p",
                    draft: "true",
                    returnLastFrame: "false",
                },
            },
            "video",
        );
        expect(draft720.videoDraft).toBe("false");
        expect(draft720.videoReturnLastFrame).toBe("false");

        const baseChannel = createModelChannel({
            id: "BeefTV",
            name: "BeefTV",
            scope: "system",
            baseUrl: "https://beeftv.app/v1",
            models: ["seedance-2.5"],
            modelProfiles: [
                {
                    model: "seedance-2.5",
                    capability: "video",
                    protocol: "newapi",
                    capabilityConfig: {
                        version: 1,
                        video: {
                            operations: ["text_to_video", "image_to_video"],
                            defaultOperation: "text_to_video",
                            duration: { selection: "range", min: 4, max: 15, step: 1, default: 5 },
                            ratios: ["16:9"],
                            defaultRatio: "16:9",
                            resolutions: ["720p", "1080p"],
                            defaultResolution: "720p",
                            generateAudio: { supported: false, default: false },
                            watermark: { supported: true, default: false },
                            references: {
                                maxImages: 9,
                                maxVideos: 3,
                                maxAudios: 3,
                                maxImageBytes: 30 * 1024 * 1024,
                                maxVideoBytes: 200 * 1024 * 1024,
                                maxAudioBytes: 15 * 1024 * 1024,
                                maxVideoDurationSeconds: 15,
                                maxAudioDurationSeconds: 15,
                            },
                        },
                    },
                },
            ],
        });
        const normalizedConfig = effectiveConfigForCustomChannels({ ...defaultConfig, channels: [baseChannel] }, false);
        const cap = modelCapabilityConfigFor(normalizedConfig, "BeefTV::seedance-2.5");
        expect(cap.video?.draft?.supported).toBe(true);
        expect(cap.video?.returnLastFrame?.supported).toBe(true);
        expect(cap.video?.resolutions.includes("480p")).toBe(true);
        expect(cap.video?.operations.includes("draft_to_final")).toBe(true);
    });

    test("音频参数随模型切换一并清理", () => {
        const node = imageNode({
            model: "default::tts-1",
            audioVoice: "alloy",
            audioFormat: "mp3",
            audioSpeed: "1.25",
            audioInstructions: "温暖、自然",
        });
        const next = applyNodeConfigPatch(node, { model: "default::gpt-4o-mini-tts" });
        expect(next.metadata?.audioVoice).toBeUndefined();
        expect(next.metadata?.audioFormat).toBeUndefined();
        expect(next.metadata?.audioSpeed).toBeUndefined();
        expect(next.metadata?.audioInstructions).toBeUndefined();
    });

    test("同一模型标识的参数调整不受影响", () => {
        const node = imageNode({ model: "default::gpt-image-2", size: "1:1", quality: "high" });
        const next = applyNodeConfigPatch(node, { model: "default::gpt-image-2", quality: "medium" });
        expect(next.metadata?.model).toBe("default::gpt-image-2");
        expect(next.metadata?.quality).toBe("medium");
        expect(next.metadata?.size).toBe("1:1");
    });

    test("非模型 patch（仅调整参数）不触发清理", () => {
        const node = imageNode({ model: "default::gpt-image-2", size: "1:1" });
        const next = applyNodeConfigPatch(node, { size: "16:9" });
        expect(next.metadata?.size).toBe("16:9");
        expect(next.metadata?.model).toBe("default::gpt-image-2");
    });

    test("模型切换时同批显式参数仍优先于清理", () => {
        const node = imageNode({ model: "default::gpt-image-2", size: "1:1", quality: "high" });
        const next = applyNodeConfigPatch(node, { model: "default::grok-imagine-video", size: "16:9" });
        expect(next.metadata?.model).toBe("default::grok-imagine-video");
        expect(next.metadata?.size).toBe("16:9");
        expect(next.metadata?.quality).toBeUndefined();
    });

    test("内容型字段不随模型切换清理", () => {
        const node = imageNode({ model: "default::gpt-image-2", prompt: "一只猫", composerContent: "生成一只猫" });
        const next = applyNodeConfigPatch(node, { model: "default::grok-imagine-video" });
        expect(next.metadata?.prompt).toBe("一只猫");
        expect(next.metadata?.composerContent).toBe("生成一只猫");
    });
});
