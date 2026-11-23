import { describe, expect, test } from "bun:test";

import { buildStoryboardExportMarkdown } from "@/lib/canvas/canvas-storyboard-export";
import { createStoryboardRow } from "@/lib/canvas/canvas-project-domain";

describe("storyboard markdown export", () => {
    test("empty storyboard still produces a titled document", () => {
        expect(buildStoryboardExportMarkdown("", [])).toBe("# 分镜脚本\n\n共 0 个镜头 · 总时长 0s\n");
    });

    test("summarizes shot count and total duration under the title", () => {
        const rows = [createStoryboardRow(1, { durationSeconds: 6 }), createStoryboardRow(2, { durationSeconds: 4 })];
        const md = buildStoryboardExportMarkdown("第1集 分镜", rows);
        expect(md.startsWith("# 第1集 分镜\n")).toBe(true);
        expect(md).toContain("共 2 个镜头 · 总时长 10s");
        expect(md.endsWith("\n")).toBe(true);
    });

    test("renders an overview table that escapes pipes and collapses newlines", () => {
        const rows = [createStoryboardRow(1, { shotSize: "中景", plotDescription: "推门进入\n光线昏暗", dialogue: "你来了 | 真的吗", motion: "缓慢推近" })];
        const md = buildStoryboardExportMarkdown("分镜", rows);
        expect(md).toContain("| 镜号 | 时长 | 景别 | 画面描述 | 台词/旁白 | 运镜 |");
        expect(md).toContain("| 1 | 6s | 中景 | 推门进入 光线昏暗 | 你来了 \\| 真的吗 | 缓慢推近 |");
    });

    test("writes a detail section per shot with only non-empty fields", () => {
        const rows = [createStoryboardRow(1, { shotSize: "特写", plotDescription: "反打", emotion: "紧张", imageGenerationPrompt: "cinematic close-up" })];
        const md = buildStoryboardExportMarkdown("分镜", rows);
        expect(md).toContain("## 镜头 1");
        expect(md).toContain("时长 6s · 景别 特写");
        expect(md).toContain("**画面描述**：反打");
        expect(md).toContain("**情绪**：紧张");
        expect(md).toContain("**图片提示词**：cinematic close-up");
        expect(md).not.toContain("**台词/旁白**");
        expect(md).not.toContain("**运镜**");
    });

    test("joins characters, must-have and optional details", () => {
        const rows = [createStoryboardRow(1, { characters: [{ characterName: "林深" }, { characterName: "苏晚" }], mustHave: ["红伞", "雨夜"], optionalDetails: ["霓虹"] })];
        const md = buildStoryboardExportMarkdown("分镜", rows);
        expect(md).toContain("**角色**：林深、苏晚");
        expect(md).toContain("**必备要素**：红伞、雨夜");
        expect(md).toContain("**可选细节**：霓虹");
    });

    test("resolves asset bindings through node titles and skips unknown ids", () => {
        const rows = [createStoryboardRow(1, { assetBindings: [{ nodeId: "n1", role: "character", priority: 1 }, { nodeId: "missing", role: "environment", priority: 2 }] })];
        const md = buildStoryboardExportMarkdown("分镜", rows, new Map([["n1", "林深 立绘"]]));
        expect(md).toContain("**关联资产**：林深 立绘");
        expect(md).not.toContain("missing");
    });
});