import type { MenuProps } from "antd";
import { Trash2 } from "lucide-react";
import { Fragment } from "react";

import type { canvasThemes } from "@/lib/canvas-theme";
import { pinVideoVersion, type StoryboardVideoChoice } from "@/lib/canvas/canvas-storyboard-composition";
import { pipelineStatusLabel, type CanvasStoryboardPipelineProgress, type StoryboardPipelineStage } from "@/lib/canvas/canvas-storyboard-progress";
import type { StoryboardRow } from "@/types/canvas";

export function compositionRowLabel(row: StoryboardRow, choice: StoryboardVideoChoice) {
    if (row.excludeFromFinal) return "已排除";
    if (!row.finalVideoVersion) return "";
    if (!choice.selected) return "版本缺失";
    const label = choice.selected.metadata?.versionLabel;
    return label ? `版本 ${label}` : "已选版";
}

export function compositionRowMenu(
    row: StoryboardRow, choice: StoryboardVideoChoice, canDelete: boolean,
    update: (patch: Partial<StoryboardRow>) => void, remove: () => void,
): MenuProps["items"] {
    const follow = !row.finalVideoVersion;
    const versions = [...choice.versions].sort((a, b) => (a.metadata?.versionLabel || "").localeCompare(b.metadata?.versionLabel || "") || a.id.localeCompare(b.id));
    return [
        { key: "exclude", label: row.excludeFromFinal ? "重新加入成片" : "从成片排除", onClick: () => update({ excludeFromFinal: !row.excludeFromFinal }) },
        {
            key: "version", label: "成片选版", disabled: !versions.length && follow,
            children: [
                { key: "follow", label: follow ? "✓ 跟随主版本" : "跟随主版本", onClick: () => update({ finalVideoVersion: undefined }) },
                ...versions.map((node) => {
                    const selected = !follow && choice.selected?.id === node.id;
                    const name = node.metadata?.versionLabel ? `版本 ${node.metadata.versionLabel}` : node.title;
                    return { key: `version-${node.id}`, label: `${selected ? "✓ " : ""}选用${name}`, onClick: () => update({ finalVideoVersion: pinVideoVersion(node) }) };
                }),
            ],
        },
        { type: "divider" },
        { key: "delete", label: "删除镜头", icon: <Trash2 className="size-3.5" />, danger: true, disabled: !canDelete, onClick: remove },
    ];
}

function storyboardStepState(stage: StoryboardPipelineStage): "done" | "current" | "error" | "idle" {
    if (stage.failed > 0 && stage.success === 0) return "error";
    if (stage.success > 0) return "done";
    if (stage.loading > 0 || stage.incomplete > 0) return "current";
    return "idle";
}

export function StoryboardMiniPipeline({ pipeline, theme, rows, merging }: { pipeline: CanvasStoryboardPipelineProgress; theme: (typeof canvasThemes)[keyof typeof canvasThemes]; rows: StoryboardRow[]; merging: boolean }) {
    const final = pipeline.final;
    const finalLabel = merging ? "合成中" : final.state === "none" ? "合并成片" : pipelineStatusLabel(final);
    const steps: Array<{ key: string; label: string; state: "done" | "current" | "error" | "idle"; hint: string }> = [
        { key: "script", label: "分镜", state: rows.length > 0 ? "done" : "idle", hint: rows.length > 0 ? `${rows.length} 个镜头` : "待添加镜头" },
        { key: "images", label: "分镜图（可选）", state: storyboardStepState(pipeline.images), hint: pipelineStatusLabel(pipeline.images) },
        { key: "videos", label: "视频", state: storyboardStepState(pipeline.videos), hint: pipelineStatusLabel(pipeline.videos) },
        {
            key: "final",
            label: final.state === "preview" && !merging ? `${finalLabel} ${final.included}/${final.required}` : finalLabel,
            state: merging ? "current" : final.success ? "done" : final.failed ? "error" : final.loading || final.included || final.state === "stale" ? "current" : "idle",
            hint: `${finalLabel} · 可用 ${final.included}/${final.required} 镜${rows.length > final.required ? ` · 已排除 ${rows.length - final.required} 镜` : ""}`,
        },
    ];
    return (
        <div
            className="flex h-9 shrink-0 items-center justify-center overflow-hidden border-b px-4"
            style={{ borderColor: theme.node.stroke, background: theme.node.fill }}
            onMouseDown={(event) => event.stopPropagation()}
            onPointerDown={(event) => event.stopPropagation()}
        >
            {steps.map((step, index) => (
                <Fragment key={step.key}>
                    {index > 0 ? <span className="mx-2.5 h-px min-w-3.5 flex-1 max-w-20" style={{ background: theme.node.stroke }} /> : null}
                    <span
                        className="flex items-center gap-1.5 whitespace-nowrap text-[var(--fs-tiny)]"
                        title={step.hint}
                        style={{
                            color: step.state === "done" ? theme.node.muted : step.state === "current" ? theme.accent.primary : step.state === "error" ? theme.accent.danger : theme.node.faint,
                            fontWeight: step.state === "current" || step.state === "error" ? 700 : 500,
                        }}
                    >
                        <span
                            className="size-2 shrink-0 rounded-full"
                            style={{
                                background: step.state === "done" ? theme.node.activeStroke : step.state === "current" ? theme.accent.primary : step.state === "error" ? theme.accent.danger : theme.node.stroke,
                                boxShadow: step.state === "current" ? `0 0 0 3px ${theme.accent.primarySoft}` : undefined,
                            }}
                        />
                        {step.label}
                    </span>
                </Fragment>
            ))}
        </div>
    );
}
