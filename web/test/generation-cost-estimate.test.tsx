import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";

import { GenerationCostLabel } from "../src/components/generation/generation-cost-badge";
import { buildGenerationConfig } from "../src/lib/canvas/canvas-generation-config";
import { createCanvasNode } from "../src/lib/canvas/canvas-project-domain";
import {
    batchTableCostTargets,
    canvasNodeCostTarget,
    creationComposerCostTarget,
    estimateBatchCostSummaryText,
    formatInlineCostEstimate,
} from "../src/lib/generation-cost-estimate";
import { defaultModelCapabilityConfig } from "../src/lib/model-capabilities";
import { defaultConfig, type AiConfig } from "../src/stores/use-config-store";
import { CanvasNodeType, type CanvasBatchRow } from "../src/types/canvas";

const fixtureConfig: AiConfig = {
    ...defaultConfig,
    channels: [
        {
            id: "beeftv",
            name: "BeefTV 官方算力",
            baseUrl: "https://beeftv.example",
            apiKey: "fixture",
            apiFormat: "openai",
            models: ["fixture-image", "fixture-video", "fixture-audio"],
            modelProfiles: [
                { model: "fixture-image", capability: "image", capabilityConfig: defaultModelCapabilityConfig("image"), capabilitySource: "user" },
                { model: "fixture-video", capability: "video", capabilityConfig: defaultModelCapabilityConfig("video"), capabilitySource: "user" },
                { model: "fixture-audio", capability: "audio", capabilityConfig: defaultModelCapabilityConfig("audio"), capabilitySource: "user" },
            ],
        },
    ],
    imageModel: "beeftv::fixture-image",
    videoModel: "beeftv::fixture-video",
    audioModel: "beeftv::fixture-audio",
};

describe("formatInlineCostEstimate", () => {
    test("展示服务端积分预估和未配置提示", () => {
        expect(formatInlineCostEstimate({
            amount: 405,
            label: "预计 405 积分",
            basis: "720p，15 秒 × 27 积分/秒",
            text: "预计 405 积分（720p，15 秒 × 27 积分/秒）；积分扣减尚未启用",
        })).toEqual({
            label: "预计 405 积分",
            tooltip: "预计 405 积分（720p，15 秒 × 27 积分/秒）；积分扣减尚未启用",
        });
        expect(formatInlineCostEstimate({
            amount: null,
            label: "积分未配置",
            basis: "当前模型或参数尚未设置积分",
            text: "当前模型或参数尚未设置积分；积分扣减尚未启用",
        })?.label).toBe("积分未配置");
        expect(formatInlineCostEstimate(null)).toBeNull();
    });
});

describe("generation cost targets", () => {
    test("画布视频与图片节点在未输入提示词前就能按当前秒数与参数构造估算请求", () => {
        const videoNode = createCanvasNode(CanvasNodeType.Video, { x: 0, y: 0 }, { size: "9:16", seconds: "4", vquality: "720p" });
        const videoConfig = buildGenerationConfig(fixtureConfig, videoNode, "video");
        expect(
            canvasNodeCostTarget({
                mode: "video",
                config: videoConfig,
                referenceImages: 1,
                referenceVideos: 0,
                referenceAudios: 2,
                prompt: "",
            }),
        ).toEqual({
            modelKey: "beeftv::fixture-video",
            kind: "video",
            parameters: { size: "9:16", vquality: "720", seconds: "4", generateAudio: "false", count: "1" },
            referenceImages: 1,
            referenceVideos: 0,
            referenceAudios: 2,
        });

        const audioConfig = buildGenerationConfig(fixtureConfig, createCanvasNode(CanvasNodeType.Audio, { x: 0, y: 0 }, { audioVoice: "alloy", audioFormat: "wav", audioSpeed: "1" }), "audio");
        expect(canvasNodeCostTarget({ mode: "audio", config: audioConfig, referenceImages: 0, referenceVideos: 0, prompt: "   " })).toBeNull();
        expect(canvasNodeCostTarget({ mode: "audio", config: audioConfig, referenceImages: 0, referenceVideos: 0, prompt: " 欢迎收看牛肉粉 " })).toEqual({
            modelKey: "beeftv::fixture-audio",
            kind: "audio",
            parameters: { count: "1", audioVoice: "alloy", audioFormat: "wav", audioSpeed: "1", audioPitch: "0", audioVolume: "1" },
            text: " 欢迎收看牛肉粉 ",
            referenceImages: 0,
            referenceVideos: 0,
            referenceAudios: 0,
        });
    });

    test("独立创作页与批量创作表按实际提交参数生成估算目标", () => {
        const imageProfile = defaultModelCapabilityConfig("image").image!;
        const videoProfile = defaultModelCapabilityConfig("video").video!;
        expect(
            creationComposerCostTarget({
                mode: "video",
                model: "beeftv::fixture-video",
                imageProfile,
                videoProfile,
                ratio: "16:9",
                quality: "auto",
                count: "1",
                seconds: "10",
                videoQuality: "720p",
                referenceImages: 2,
                referenceVideos: 0,
                referenceAudios: 1,
            }),
        ).toEqual({
            modelKey: "beeftv::fixture-video",
            kind: "video",
            parameters: { size: "16:9", vquality: "720", seconds: "10", count: "1" },
            referenceImages: 2,
            referenceVideos: 0,
            referenceAudios: 1,
        });
        expect(
            creationComposerCostTarget({
                mode: "text",
                model: "beeftv::fixture-video",
                imageProfile,
                videoProfile,
                ratio: "16:9",
                quality: "auto",
                count: "1",
                seconds: "10",
                videoQuality: "720p",
                referenceImages: 0,
                referenceVideos: 0,
            }),
        ).toBeNull();

        const existingOutput = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { size: "1536x1024", quality: "high", count: 2 });
        const rows: CanvasBatchRow[] = [
            { id: "r1", enabled: true, inputNodeIds: ["in-1", "in-2"], prompt: "换装 1", outputNodeId: existingOutput.id },
            { id: "r2", enabled: true, inputNodeIds: ["in-1"], prompt: "换装 2" },
        ];
        expect(batchTableCostTargets(fixtureConfig, rows, [existingOutput])).toEqual([
            {
                modelKey: "beeftv::fixture-image",
                kind: "image",
                parameters: { size: "1536x1024", quality: "high", count: "2", transparentBackground: "false" },
                referenceImages: 2,
            },
            {
                modelKey: "beeftv::fixture-image",
                kind: "image",
                parameters: { size: "1:1", quality: "auto", count: "1", transparentBackground: "false" },
                referenceImages: 1,
            },
        ]);
    });

    test("积分标签输出等宽数字、原生按钮触发语义与无障碍完整说明", () => {
        const html = renderToStaticMarkup(
            <GenerationCostLabel
                display={{
                    label: "预计 405 积分",
                    tooltip: "预计 405 积分（720p，15 秒 × 27 积分/秒）；积分扣减尚未启用",
                }}
            />,
        );
        expect(html).toContain("预计 405 积分");
        expect(html).toContain("<button");
        expect(html).toContain("tabular-nums");
        expect(html).toContain("积分预估：预计 405 积分（720p，15 秒 × 27 积分/秒）；积分扣减尚未启用");
    });

    test("超过 200 行的批量估算直接透传服务端单次汇总，失败时回退安全说明", async () => {
        const targets = Array.from({ length: 250 }, (_, index) => ({
            modelKey: "beeftv::fixture-image",
            kind: "image" as const,
            parameters: { size: "1:1", count: String((index % 2) + 1) },
        }));
        let receivedLength = 0;
        const totalText = await estimateBatchCostSummaryText(targets, undefined, async (batch) => {
            receivedLength = batch.length;
            return {
                items: [],
                summary: { amount: 87.5, priced: 250, unknown: 0, text: "预计费用：¥87.5" },
            };
        });
        expect(receivedLength).toBe(250);
        expect(totalText).toBe("预计费用：¥87.5");

        const fallback = await estimateBatchCostSummaryText(targets.slice(0, 2), undefined, async () => {
            throw new Error("boom");
        });
        expect(fallback).toBe("预计积分：暂时无法计算");
    });
});
