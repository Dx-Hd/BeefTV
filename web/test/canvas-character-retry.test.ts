import { afterEach, expect, mock, spyOn, test } from "bun:test";
import { hydrateNodeGenerationContext, type NodeGenerationContext } from "@/components/canvas/canvas-node-generation";
import { pinRetryCharacterReferences, requireRetryCharacterVoice } from "@/lib/canvas/canvas-character-retry";
import { authorizeNewCanvasRetry, retryStoredCanvasGeneration } from "@/services/canvas-video-retry";
import * as projects from "@/services/api/projects";
import type { GenerationTask } from "@/services/api/task-center";

const restores: Array<() => void> = [];
afterEach(() => { for (const restore of restores.splice(0).reverse()) restore(); });

function characterContext(): NodeGenerationContext {
    return { prompt: "角色出场", referenceImages: [], referenceVideos: [], referenceAudios: [], characterReferences: [{ nodeId: "role-node", assetId: "role", requestedVersionId: "v2" }], resolvedCharacterVersions: [], resolvedCharacterVoices: [], textCount: 0, imageCount: 0, videoCount: 0, audioCount: 0 };
}

function storedTask(mode = "image", metadata: Record<string, unknown> = { nodeId: "target", resolvedCharacterVersions: [{ assetId: "role", versionId: "v1" }] }): GenerationTask {
    return { id: "original", projectId: "canvas", type: `canvas_${mode}`, status: "failed", outcome: { phase: "failed", regenerate: "allowed", reason: "task_failed" }, inputJson: JSON.stringify({ mode, metadata }), retryInputHash: "a".repeat(64), prompt: "original prompt" } as GenerationTask;
}

test("a confirmed new request hydrates the saved historical character version", async () => {
    const detail = spyOn(projects, "getProjectCharacter").mockImplementation(async (_project, _asset, versionId) => ({
        asset: { id: "role", title: "禾禾" },
        character: { versionId, definition: { role: versionId === "v1" ? "旧设定" : "新设定" }, representations: [{ id: "primary", resourceId: versionId === "v1" ? "old-image" : "new-image", role: "primary" }] },
    } as Awaited<ReturnType<typeof projects.getProjectCharacter>>));
    restores.push(() => detail.mockRestore());
    const pinned = pinRetryCharacterReferences(characterContext(), storedTask())!;
    const hydrated = await hydrateNodeGenerationContext(pinned, "canvas", "project", "image");
    expect(detail).toHaveBeenCalledWith("project", "role", "v1");
    expect(hydrated.resolvedCharacterVersions).toEqual([{ assetId: "role", versionId: "v1" }]);
    expect(hydrated.referenceImages[0]?.storageKey).toBe("resource:old-image");
    expect(hydrated.prompt).toContain("旧设定");
});

test("missing, malformed, changed and ambiguous character snapshots fail before hydration", () => {
    expect(() => pinRetryCharacterReferences(characterContext(), storedTask("image", { nodeId: "target" }))).toThrow("缺少角色版本快照");
    expect(() => pinRetryCharacterReferences(characterContext(), storedTask("image", { resolvedCharacterVersions: [{ assetId: "role" }] }))).toThrow("角色版本快照不完整");
    expect(() => pinRetryCharacterReferences(null, storedTask())).toThrow("角色引用已变化");
    const different = { ...characterContext(), characterReferences: [{ nodeId: "role-node", assetId: "another" }] };
    expect(() => pinRetryCharacterReferences(different, storedTask())).toThrow("角色引用已变化");
    const ambiguous = storedTask("image", { resolvedCharacterVersions: [{ assetId: "role", versionId: "v1" }, { assetId: "role", versionId: "v2" }] });
    expect(() => pinRetryCharacterReferences(characterContext(), ambiguous)).toThrow("无法区分的角色版本");
    expect(pinRetryCharacterReferences(null, storedTask("image", { resolvedCharacterVersions: [] }))).toBeNull();
});

test("character audio reconstruction rejects a missing or changed saved voice", () => {
    const context = { ...characterContext(), resolvedCharacterVoices: [{ assetId: "role", versionId: "v1", characterName: "禾禾", voiceKey: "voice-original", instructions: "" }] };
    const original = storedTask("audio", { nodeId: "target", resolvedCharacterVersions: [{ assetId: "role", versionId: "v1" }], resolvedCharacterVoiceKey: "voice-original" });
    expect(() => requireRetryCharacterVoice(context, original)).not.toThrow();
    expect(() => requireRetryCharacterVoice({ ...context, resolvedCharacterVoices: [] }, original)).toThrow("声音已失效或变化");
    expect(() => requireRetryCharacterVoice({ ...context, resolvedCharacterVoices: [{ ...context.resolvedCharacterVoices[0], voiceKey: "voice-current" }] }, original)).toThrow("声音已失效或变化");
    expect(() => requireRetryCharacterVoice(context, storedTask("audio"))).toThrow("缺少角色声音快照");
});

test.each(["text", "image", "video", "audio"] as const)("%s retry resumes the original saved task", async (mode) => {
    const original = storedTask(mode);
    const queryGenerationTask = mock(async () => original);
    const retryGenerationTask = mock(async () => ({ ...original, status: "queued" as const }));
    const waitForGenerationTask = mock(async () => ({ ...original, status: "succeeded" as const }));
    const updates: string[] = [];
    const result = await retryStoredCanvasGeneration("original", mode, new AbortController().signal, (task) => updates.push(task.id), { projectId: "canvas", nodeIds: ["target"] }, { queryGenerationTask, retryGenerationTask, waitForGenerationTask });
    expect(result.id).toBe("original");
    expect(retryGenerationTask.mock.calls[0]?.[0]).toBe("original");
    expect(updates).toEqual(["original"]);
    expect(result.inputJson).toBe(original.inputJson);
});

test("stored retry refuses missing snapshots, changed targets and another canvas before dispatch", async () => {
    const retryGenerationTask = mock(async () => storedTask());
    for (const task of [
        { ...storedTask(), inputJson: undefined },
        storedTask("image", { nodeId: "different", resolvedCharacterVersions: [] }),
        { ...storedTask(), projectId: "other" },
    ]) {
        await expect(retryStoredCanvasGeneration("original", "image", new AbortController().signal, () => {}, { projectId: "canvas", nodeIds: ["target"] }, {
            queryGenerationTask: async () => task, retryGenerationTask, waitForGenerationTask: async () => task,
        })).rejects.toThrow();
    }
    expect(retryGenerationTask).not.toHaveBeenCalled();
});

test("a native multi-image task validates every target, and does not resend a running task", async () => {
    const task = { ...storedTask("image", { nodeId: "one", outputNodeIds: ["one", "two"], resolvedCharacterVersions: [] }), status: "running" as const, outcome: { phase: "running" as const, regenerate: "blocked" as const, reason: "task_running" } };
    const retryGenerationTask = mock(async () => task);
    const observed: string[] = [];
    await retryStoredCanvasGeneration("original", "image", new AbortController().signal, (update) => observed.push(update.id), { projectId: "canvas", nodeIds: ["one", "two"] }, {
        queryGenerationTask: async () => task, retryGenerationTask, waitForGenerationTask: async () => task,
    });
    expect(observed).toEqual(["original"]);
    expect(retryGenerationTask).not.toHaveBeenCalled();
    for (const nodeIds of [["one", "other"], ["one"]]) {
        await expect(retryStoredCanvasGeneration("original", "image", new AbortController().signal, () => {}, { projectId: "canvas", nodeIds }, {
            queryGenerationTask: async () => task, retryGenerationTask, waitForGenerationTask: async () => task,
        })).rejects.toThrow("输出节点已变化");
    }
    expect(retryGenerationTask).not.toHaveBeenCalled();
});

test("a newer backend outcome requiring confirmation prevents a silent batch retry", async () => {
    const task = { ...storedTask(), outcome: { phase: "failed", regenerate: "confirm", reason: "charged_result_unrecoverable" } } as GenerationTask;
    const retryGenerationTask = mock(async () => task);
    await expect(retryStoredCanvasGeneration("original", "image", new AbortController().signal, () => {}, { projectId: "canvas", nodeIds: ["target"] }, {
        queryGenerationTask: async () => task, retryGenerationTask, waitForGenerationTask: async () => task,
    })).rejects.toThrow("上次已扣费");
    expect(retryGenerationTask).not.toHaveBeenCalled();
});

test("a failed task without a backend outcome is never resubmitted", async () => {
    const task = { ...storedTask(), outcome: undefined };
    const retryGenerationTask = mock(async () => task);
    await expect(retryStoredCanvasGeneration("original", "image", new AbortController().signal, () => {}, { projectId: "canvas", nodeIds: ["target"] }, {
        queryGenerationTask: async () => task, retryGenerationTask, waitForGenerationTask: async () => task,
    })).rejects.toThrow("原任务状态尚未确认");
    expect(retryGenerationTask).not.toHaveBeenCalled();
});

test("confirmation cannot authorize a new request after the original becomes retrievable", async () => {
    const original = { ...storedTask(), outcome: { phase: "failed", regenerate: "confirm", reason: "charged_result_unrecoverable" } } as GenerationTask;
    const later = { ...original, outcome: { phase: "retrievable", regenerate: "blocked", reason: "provider_result_pending" } } as GenerationTask;
    const query = mock(async () => query.mock.calls.length === 1 ? original : later);
    const confirm = mock(async () => true);
    await expect(authorizeNewCanvasRetry(original, "image", { projectId: "canvas", nodeIds: ["target"] }, new AbortController().signal, confirm, query)).rejects.toThrow();
    expect(confirm).toHaveBeenCalledTimes(1);
    expect(query).toHaveBeenCalledTimes(2);
});

test("new-request confirmation is invalidated by changed outcome or task snapshot", async () => {
    const original = { ...storedTask(), outcome: { phase: "failed", regenerate: "confirm", reason: "charged_result_unrecoverable" } } as GenerationTask;
    for (const changed of [
        { ...original, outcome: { phase: "failed", regenerate: "confirm", reason: "input_rejected" } },
        { ...original, inputJson: JSON.stringify({ mode: "image", metadata: { nodeId: "target", resolvedCharacterVersions: [] } }) },
        { ...original, retryInputHash: "b".repeat(64) },
    ] as GenerationTask[]) {
        let calls = 0;
        await expect(authorizeNewCanvasRetry(original, "image", { projectId: "canvas", nodeIds: ["target"] }, new AbortController().signal, async () => true, async () => ++calls === 1 ? original : changed)).rejects.toThrow("已变化");
    }
    const confirmed = await authorizeNewCanvasRetry(original, "image", { projectId: "canvas", nodeIds: ["target"] }, new AbortController().signal, async () => true, async () => original);
    expect(confirmed?.reason).toBe("charged_result_unrecoverable");
    await expect(authorizeNewCanvasRetry({ ...original, retryInputHash: undefined }, "image", { projectId: "canvas", nodeIds: ["target"] }, new AbortController().signal, async () => true, async () => original)).rejects.toThrow("缺少可核对的输入快照");
});
