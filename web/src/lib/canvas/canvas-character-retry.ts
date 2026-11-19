import type { NodeGenerationContext } from "@/components/canvas/canvas-node-generation";
import type { GenerationTask } from "@/services/api/task-center";

/** Freeze re-created requests to the versions actually used by the original task. */
export function pinRetryCharacterReferences(context: NodeGenerationContext | null, task: GenerationTask) {
    let versions: unknown;
    try {
        versions = JSON.parse(task.inputJson || "").metadata?.resolvedCharacterVersions;
    } catch {
        throw new Error("原任务缺少角色版本快照，无法安全重试");
    }
    if (!Array.isArray(versions)) throw new Error("原任务缺少角色版本快照，无法安全重试");

    const versionByAsset = new Map<string, { versionId: string; count: number }>();
    for (const value of versions) {
        const assetId = typeof value?.assetId === "string" ? value.assetId.trim() : "";
        const versionId = typeof value?.versionId === "string" ? value.versionId.trim() : "";
        if (!assetId || !versionId) throw new Error("原任务的角色版本快照不完整，无法安全重试");
        const saved = versionByAsset.get(assetId);
        if (saved && saved.versionId !== versionId) throw new Error("原任务包含无法区分的角色版本，请回到画布重新生成");
        versionByAsset.set(assetId, { versionId, count: (saved?.count || 0) + 1 });
    }

    const references = context?.characterReferences || [];
    if (references.length !== versions.length) throw new Error("角色引用已变化，请回到画布重新生成");
    const characterReferences = references.map((reference) => {
        const saved = versionByAsset.get(reference.assetId);
        if (!saved || saved.count === 0) throw new Error("角色引用已变化，请回到画布重新生成");
        saved.count -= 1;
        return { ...reference, requestedVersionId: saved.versionId };
    });
    return context ? { ...context, characterReferences } : null;
}

/** Do not substitute a current/default voice for the voice saved by the task. */
export function requireRetryCharacterVoice(context: NodeGenerationContext, task: GenerationTask) {
    if (!context.characterReferences.length) return;
    let saved: unknown;
    try {
        saved = JSON.parse(task.inputJson || "").metadata?.resolvedCharacterVoiceKey;
    } catch {
        throw new Error("原任务缺少角色声音快照，无法安全重试");
    }
    if (typeof saved !== "string" || !saved.trim()) throw new Error("原任务缺少角色声音快照，无法安全重试");
    if (context.resolvedCharacterVoices.length !== 1 || context.resolvedCharacterVoices[0].voiceKey !== saved) throw new Error("原任务的角色声音已失效或变化，无法安全重试");
}
