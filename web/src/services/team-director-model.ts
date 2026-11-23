import { LoadingManager } from "three";
import { GLTFLoader } from "three-stdlib";

import { disposeDirectorObject3D } from "@/lib/canvas/director/director-resources";
import { ownedResourceIdFromMediaRef } from "@/services/api/resources";
import { resolveMediaUrl } from "@/services/file-storage";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";

function modelReferences(data: ArrayBuffer): string[] {
    const view = new DataView(data);
    let jsonBytes = new Uint8Array(data);
    if (data.byteLength >= 4 && view.getUint32(0, true) === 0x46546c67) {
        if (data.byteLength < 20 || view.getUint32(12, true) > data.byteLength - 20 || view.getUint32(16, true) !== 0x4e4f534a) {
            throw new Error("3D 模型格式无效");
        }
        jsonBytes = new Uint8Array(data, 20, view.getUint32(12, true));
    }
    const model = JSON.parse(new TextDecoder().decode(jsonBytes)) as { buffers?: { uri?: unknown }[]; images?: { uri?: unknown }[] };
    return [...(model.buffers || []), ...(model.images || [])].flatMap((item) => {
        if (item.uri === undefined) return [];
        if (typeof item.uri !== "string") throw new Error("3D 模型素材引用无效");
        return [item.uri];
    });
}

export async function loadTeamDirectorModel(sourceUrl: string, session: TeamCanvasSession) {
    requireCurrentTeamCanvasSession(session);
    const response = await fetch(sourceUrl);
    if (!response.ok) throw new Error("团队 3D 模型读取失败");
    const data = await response.arrayBuffer();
    requireCurrentTeamCanvasSession(session);
    const resolved = new Map<string, string>();
    for (const reference of modelReferences(data)) {
        if (/^data:/i.test(reference)) continue;
        const resourceId = ownedResourceIdFromMediaRef(undefined, reference);
        if (!resourceId) throw new Error("3D 模型的外部素材需要先保存为团队素材");
        const url = await resolveMediaUrl(`resource:${resourceId}`);
        requireCurrentTeamCanvasSession(session);
        if (!url.startsWith("blob:")) throw new Error("团队 3D 模型素材读取失败");
        resolved.set(reference, url);
    }
    const manager = new LoadingManager();
    manager.setURLModifier((url) => {
        requireCurrentTeamCanvasSession(session);
        if (/^(?:data|blob):/i.test(url)) return url;
        const resource = resolved.get(url);
        if (!resource) throw new Error("3D 模型的外部素材需要先保存为团队素材");
        return resource;
    });
    const gltf = await new GLTFLoader(manager).parseAsync(data, "");
    try {
        requireCurrentTeamCanvasSession(session);
        return gltf;
    } catch (error) {
        disposeDirectorObject3D(gltf.scene);
        throw error;
    }
}
