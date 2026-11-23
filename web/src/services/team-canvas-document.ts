import { ownedResourceIdFromMediaRefForBase, resourceIdFromStorageKey, teamResourceFileUrl } from "@/lib/resource-reference";
import * as apiRequest from "@/services/api/request";
import type { CanvasProject } from "@/stores/canvas/use-canvas-store";

export function normalizeTeamCanvasProject(project: CanvasProject, rejectUnbacked = false): CanvasProject {
    const nonMediaMetadata = new WeakSet<object>();
    for (const node of project.nodes) {
        const isMedia = node.type === "image" || node.type === "video" || node.type === "audio";
        if (!isMedia && node.metadata) nonMediaMetadata.add(node.metadata);
        if (rejectUnbacked && isMedia && node.metadata?.content?.startsWith("blob:") && !resourceIdFromStorageKey(node.metadata.storageKey)) {
            throw new Error("画布素材尚未保存到团队，请重新上传");
        }
    }
    const apiBaseURL = apiRequest.apiBaseURL;
    let changed = false;
    const normalized = JSON.parse(JSON.stringify(project, (_key, value: unknown) => {
        if (!value || typeof value !== "object" || Array.isArray(value) || nonMediaMetadata.has(value)) return value;
        const record = value as Record<string, unknown>;
        const resourceId = typeof record.storageKey === "string" ? resourceIdFromStorageKey(record.storageKey) : "";
        if (!resourceId) return value;
        const canonical = teamResourceFileUrl(resourceId, apiBaseURL);
        const copy = { ...record };
        for (const key of ["content", "url", "dataUrl"]) {
            const current = copy[key];
            if (typeof current !== "string" || current === canonical) continue;
            if (!current || current.startsWith("blob:") || ownedResourceIdFromMediaRefForBase(undefined, current, apiBaseURL) === resourceId) {
                copy[key] = canonical;
                changed = true;
            }
        }
        for (const key of ["coverUrl", "previewContent"]) {
            if (typeof copy[key] === "string" && copy[key].startsWith("blob:")) {
                copy[key] = "";
                changed = true;
            }
        }
        return copy;
    })) as CanvasProject;
    for (const node of normalized.nodes) {
        if (node.type !== "image" && node.type !== "video" && node.type !== "audio") continue;
        const resourceId = resourceIdFromStorageKey(node.metadata?.storageKey);
        if (resourceId && !node.metadata?.content) {
            node.metadata = { ...node.metadata, content: teamResourceFileUrl(resourceId, apiBaseURL) };
            changed = true;
        }
    }
    return changed ? normalized : project;
}
