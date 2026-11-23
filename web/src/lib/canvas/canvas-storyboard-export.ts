import type { StoryboardRow } from "@/types/canvas";
import { sanitizeDownloadFileName } from "@/lib/canvas/canvas-media-download";

const DETAIL_FIELDS: Array<{ key: keyof StoryboardRow; label: string }> = [
    { key: "plotDescription", label: "画面描述" },
    { key: "dialogue", label: "台词/旁白" },
    { key: "narrativeIntent", label: "镜头意图" },
    { key: "viewerPOV", label: "观众视点" },
    { key: "performanceBlocking", label: "表演调度" },
    { key: "emotion", label: "情绪" },
    { key: "lightingAndAtmosphere", label: "光影氛围" },
    { key: "audioEffects", label: "音效" },
    { key: "camera", label: "镜头设计" },
    { key: "motion", label: "运镜" },
    { key: "timeBeats", label: "时间节拍" },
    { key: "imageGenerationPrompt", label: "图片提示词" },
    { key: "videoMotionPrompt", label: "视频提示词" },
    { key: "continuityOut", label: "连续性出口" },
    { key: "negativePrompt", label: "负面要求" },
];

function text(value: unknown) {
    return typeof value === "string" ? value.trim() : "";
}

function cell(value: string) {
    return value.replace(/\s+/g, " ").replace(/\|/g, "\\|").trim();
}

function joinList(values: string[] | undefined) {
    return (values || []).map(text).filter(Boolean).join("、");
}

export function buildStoryboardExportMarkdown(title: string, rows: StoryboardRow[], nodeTitles?: ReadonlyMap<string, string>) {
    const heading = title.trim() || "分镜脚本";
    const totalSeconds = rows.reduce((sum, row) => sum + (Number(row.durationSeconds) || 0), 0);
    const lines: string[] = [`# ${heading}`, "", `共 ${rows.length} 个镜头 · 总时长 ${totalSeconds}s`, ""];

    if (rows.length) {
        lines.push("| 镜号 | 时长 | 景别 | 画面描述 | 台词/旁白 | 运镜 |", "| --- | --- | --- | --- | --- | --- |");
        for (const row of rows) {
            lines.push(`| ${row.shotNumber} | ${Number(row.durationSeconds) || 0}s | ${cell(text(row.shotSize))} | ${cell(text(row.plotDescription))} | ${cell(text(row.dialogue))} | ${cell(text(row.motion))} |`);
        }
        lines.push("");
    }

    for (const row of rows) {
        const meta = [`时长 ${Number(row.durationSeconds) || 0}s`];
        if (text(row.shotSize)) meta.push(`景别 ${text(row.shotSize)}`);
        lines.push(`## 镜头 ${row.shotNumber}`, "", meta.join(" · "), "");

        for (const field of DETAIL_FIELDS) {
            const value = text(row[field.key]);
            if (value) lines.push(`**${field.label}**：${value}`, "");
        }

        const characters = joinList((row.characters || []).map((item) => item.characterName));
        if (characters) lines.push(`**角色**：${characters}`, "");
        const mustHave = joinList(row.mustHave);
        if (mustHave) lines.push(`**必备要素**：${mustHave}`, "");
        const optionalDetails = joinList(row.optionalDetails);
        if (optionalDetails) lines.push(`**可选细节**：${optionalDetails}`, "");
        const assets = joinList((row.assetBindings || []).map((binding) => nodeTitles?.get(binding.nodeId) || ""));
        if (assets) lines.push(`**关联资产**：${assets}`, "");
    }

    return lines.join("\n").trim() + "\n";
}

export function downloadStoryboardMarkdown(title: string, rows: StoryboardRow[], nodeTitles?: ReadonlyMap<string, string>) {
    const fileName = sanitizeDownloadFileName(`${title.trim() || "分镜脚本"}.md`, "分镜脚本.md");
    const blob = new Blob([buildStoryboardExportMarkdown(title, rows, nodeTitles)], { type: "text/markdown;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const anchor = document.createElement("a");
    anchor.href = url;
    anchor.download = fileName;
    document.body.appendChild(anchor);
    anchor.click();
    anchor.remove();
    URL.revokeObjectURL(url);
}