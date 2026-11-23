import { expect, test } from "bun:test";
import { executeArtCritique } from "../src/services/art-critique-execution";
import { defaultConfig } from "../src/stores/use-config-store";
import { createCanvasNode } from "../src/lib/canvas/canvas-project-domain";
import { CanvasNodeType } from "../src/types/canvas";
import { runArtCritiquePipeline, type ArtCritiquePipelineOptions } from "../src/lib/art-critique/pipeline";
import { endTeamCanvasSession, startTeamCanvasSession } from "../src/services/team-canvas-session";

const source = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { storageKey: "resource:original" });
const options = () => ({ canvasId: "canvas", nodeId: "analysis", runId: "run", source, config: defaultConfig, signal: new AbortController().signal, onTaskCreated: (_stage: string, _id: string) => {} });

test("分析阶段使用资源引用、记录后台任务并拒绝重复阶段提交", async () => {
    let submitted = 0;
    const created: string[] = [];
    const input = options();
    input.onTaskCreated = (stage, id) => created.push(`${stage}:${id}`);
    await executeArtCritique(input, {
        inspectImage: async () => ({ storageKey: "resource:original", encodedBytes: 30 }),
        runTask: async (request) => {
            submitted++;
            expect(JSON.stringify(request.messages)).toContain("resource:original");
            expect(request.metadata).toMatchObject({ source: "art-critique", runId: "run", nodeId: "analysis" });
            request.onTaskCreated?.({ id: "task-1" } as never);
            return { content: "{}", toolCalls: [] };
        },
        runPipeline: async (config, image, opts: ArtCritiquePipelineOptions = {}) => {
            expect(image.dataUrl).toBe("resource:original");
            const stage = { config, messages: [{ role: "user" as const, content: [{ type: "image_url" as const, image_url: { url: image.dataUrl } }] }], tool: { type: "function" as const, name: "review", description: "review", parameters: {} }, toolName: "review", signal: input.signal };
            await opts.requestStage!(stage);
            await expect(opts.requestStage!(stage)).rejects.toThrow("重复");
            return {} as never;
        },
    });
    expect(submitted).toBe(1);
    expect(created).toEqual(["review:task-1"]);
});

test("准备素材期间取消不会提交后台模型任务", async () => {
    const controller = new AbortController();
    let submitted = false;
    await expect(executeArtCritique({ ...options(), signal: controller.signal }, {
        inspectImage: async () => { controller.abort(); return { storageKey: "resource:image", encodedBytes: 30 }; },
        runTask: async () => { submitted = true; return { content: "", toolCalls: [] }; },
        runPipeline: async () => { throw new Error("不应开始分析"); },
    })).rejects.toThrow();
    expect(submitted).toBe(false);
});

test("团队上下文在读取图片或调用模型前阻断批改", async () => {
    const team = startTeamCanvasSession({ session: "fixture", member: { id: "member", teamId: "team", login: "fixture", displayName: "测试", role: "editor", active: true } }, "canvas");
    const calls: string[] = [];
    try {
        await expect(executeArtCritique(options(), {
            inspectImage: async () => { calls.push("inspect"); return { storageKey: "resource:image", encodedBytes: 30 }; },
            runTask: async () => { calls.push("task"); return { content: "", toolCalls: [] }; },
            runPipeline: async () => { calls.push("pipeline"); return {} as never; },
        })).rejects.toThrow("团队审美批改暂不可用");
        expect(calls).toEqual([]);
    } finally {
        endTeamCanvasSession(team);
    }
});

test("准备个人图片时切入团队不会继续提交模型", async () => {
    let release!: () => void;
    let started!: () => void;
    const waiting = new Promise<void>((resolve) => { release = resolve; });
    const ready = new Promise<void>((resolve) => { started = resolve; });
    let submitted = false;
    const pending = executeArtCritique(options(), {
        inspectImage: async () => { started(); await waiting; return { storageKey: "resource:image", encodedBytes: 30 }; },
        runTask: async () => { submitted = true; return { content: "", toolCalls: [] }; },
        runPipeline: async () => { submitted = true; return {} as never; },
    });
    await ready;
    const team = startTeamCanvasSession({ session: "fixture", member: { id: "member", teamId: "team", login: "fixture", displayName: "测试", role: "editor", active: true } }, "canvas");
    try {
        release();
        await expect(pending).rejects.toMatchObject({ name: "AbortError" });
        expect(submitted).toBe(false);
    } finally {
        endTeamCanvasSession(team);
    }
});

test("审批执行器中止不能被管线降级为已完成报告", async () => {
    await expect(runArtCritiquePipeline({ ...defaultConfig, textModel: "model" }, { dataUrl: "resource:image", title: "image", sourceFingerprint: "image" }, {
        requestStage: async ({ toolName }) => {
            if (toolName === "analyze_art_scene") throw new DOMException("报价服务不可用", "AbortError");
            return { content: "", toolCalls: [{ id: toolName, type: "function", function: { name: toolName, arguments: JSON.stringify({ candidates: [] }) } }] };
        },
    })).rejects.toThrow("报价服务不可用");
});
