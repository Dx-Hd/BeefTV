import { requireTeamDrawingContext, type TeamDrawingContext } from "@/lib/canvas/canvas-drawing-guard";
import { http } from "@/services/api/request";
import { resourceFileUrl, resourceStorageKey } from "@/services/api/resources";

export type CanvasDrawingRenderDraft = {
    blob: Blob;
    pageId: string;
    width: number;
    height: number;
    mimeType: string;
    background: "white";
    storageKey?: string;
    url?: string;
};

export function liveRenderPublication(render: CanvasDrawingRenderDraft): CanvasDrawingRenderDraft {
    const resourceId = resourceIdFromRender(render);
    return {
        ...render,
        storageKey: render.storageKey || (resourceId ? resourceStorageKey(resourceId) : render.storageKey),
        url: resourceId ? resourceFileUrl(resourceId) : staleProcessUrl(render.url) ? undefined : render.url,
    };
}

function resourceIdFromRender(render: Pick<CanvasDrawingRenderDraft, "storageKey" | "url">) {
    const fromKey = render.storageKey?.startsWith("resource:") ? render.storageKey.slice("resource:".length) : "";
    if (fromKey) return fromKey;
    const url = render.url || "";
    const match = url.match(/\/resources\/([^/?#]+)\/file/);
    if (!match) return "";
    try {
        return decodeURIComponent(match[1]);
    } catch {
        return "";
    }
}

function staleProcessUrl(url?: string) {
    if (!url) return false;
    if (url.startsWith("blob:")) return true;
    try {
        const parsed = new URL(url, "http://127.0.0.1");
        return (parsed.protocol === "http:" || parsed.protocol === "https:")
            && (parsed.hostname === "127.0.0.1" || parsed.hostname === "localhost");
    } catch {
        return false;
    }
}

export async function fetchDrawingResourceBlob(resourceId: string, team?: TeamDrawingContext) {
    requireTeamDrawingContext(team);
    if (team) {
        const blob = await (await import("@/services/team-resource")).readTeamResource(team.session, resourceId);
        requireTeamDrawingContext(team);
        return blob;
    }
    try {
        const response = await http.raw<Blob>({
            method: "get",
            url: `/resources/${encodeURIComponent(resourceId)}/file?proxy=1`,
            responseType: "blob",
        });
        return response.data instanceof Blob ? response.data : new Blob([response.data as BlobPart]);
    } catch {
        return null;
    }
}
