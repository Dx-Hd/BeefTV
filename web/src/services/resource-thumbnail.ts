import { getActiveUserScope } from "@/lib/user-scope";
import { ownedResourceIdFromMediaRefForBase } from "@/lib/resource-reference";
import { apiBaseURL, http, personalAccountId } from "@/services/api/request";
import { getTeamCanvasSession, isTeamCanvasContext, teamCanvasLifetimeSignal } from "@/services/team-canvas-session";

type Pending = { controller: AbortController; readers: number; result: Promise<Blob> };
const pending = new Map<string, Pending>();
const teamSessions = new WeakMap<object, number>();
let sessionCounter = 0;

function aborted() { return new DOMException("请求已取消", "AbortError"); }

// Canvas moves update node.updatedAt, not the resource bytes. Immutable media
// IDs already identify the revision unless a resource URL supplies a version.
export function mediaRevision(url?: string) {
    if (!url?.includes("?") || !ownedResourceIdFromMediaRefForBase(undefined, url, apiBaseURL)) return;
    const version = new URLSearchParams(url.slice(url.indexOf("?") + 1).split("#", 1)[0]).get("v");
    return version && /^[\w:.+@-]{1,128}$/.test(version) ? version : undefined;
}

function thumbnailPath(id: string, version: string, team: boolean) {
    if (!id || id === "." || id === ".." || /[\\/\x00-\x1f]/.test(id)) throw new Error("无效的资源编号");
    const tag = /^[\w:.+@-]{1,128}$/.test(version) ? version : "";
    return (team ? "/team" : "") + "/resources/" + encodeURIComponent(id) + "/thumbnail" + (tag ? "?v=" + encodeURIComponent(tag) : "");
}

async function loadThumbnail(url: string, signal: AbortSignal, token?: string) {
    const { data } = await http.raw<Blob>({
        method: "get", url, responseType: "blob", timeout: 30_000, signal,
        headers: token ? { Authorization: "Bearer " + token } : undefined,
    });
    if (signal.aborted) throw aborted();
    if (!(data instanceof Blob) || !data.size || data.type.split(";")[0] !== "image/jpeg") throw new Error("缩略图暂不可用");
    return data;
}

/** The team library runs outside the canvas iframe and has no active canvas session. */
export async function readTeamLibraryThumbnail(token: string, id: string, version: string | undefined, signal: AbortSignal) {
    if (!token.trim()) throw new Error("请重新进入团队");
    return loadThumbnail(thumbnailPath(id, version || "", true), signal, token);
}

/** Share only simultaneous readers. HTTP revalidation owns freshness across visits.
 * A thumbnail miss must never silently download a full image or video.
 */
export async function readResourceThumbnail(id: string, version = "", signal?: AbortSignal): Promise<Blob> {
    if (signal?.aborted) return Promise.reject(aborted());
    const team = getTeamCanvasSession();
    if (!team && isTeamCanvasContext()) return Promise.reject(new Error("请重新进入团队"));
    if (team && !teamSessions.has(team)) teamSessions.set(team, ++sessionCounter);
    const scope = getActiveUserScope();
    const account = personalAccountId();
    const url = thumbnailPath(id, version, Boolean(team));
    const key = JSON.stringify([team && teamSessions.get(team), scope, account, url]);
    let request = pending.get(key);
    if (!request) {
        const controller = new AbortController();
        const lifetime = team && teamCanvasLifetimeSignal(team);
        const endSession = () => controller.abort();
        lifetime?.addEventListener("abort", endSession, { once: true });
        const result = loadThumbnail(url, controller.signal, team?.auth.session).then((data) => {
            if (controller.signal.aborted || getTeamCanvasSession() !== team || scope !== getActiveUserScope() || account !== personalAccountId()) throw aborted();
            return data;
        }).finally(() => {
            lifetime?.removeEventListener("abort", endSession);
            if (pending.get(key)?.controller === controller) pending.delete(key);
        });
        request = { controller, result, readers: 0 };
        pending.set(key, request);
    }
    const entry = request;
    entry.readers += 1;
    return new Promise<Blob>((resolve, reject) => {
        const cancel = () => {
            if (--entry.readers === 0) {
                if (pending.get(key) === entry) pending.delete(key);
                entry.controller.abort();
            }
            reject(aborted());
        };
        signal?.addEventListener("abort", cancel, { once: true });
        entry.result.then(resolve, reject).finally(() => signal?.removeEventListener("abort", cancel));
    });
}
