export function resourceIdFromStorageKey(storageKey?: string) {
    return storageKey?.startsWith("resource:") ? storageKey.slice("resource:".length) : "";
}

export function isResourceUrlForBase(url: string | undefined, apiBaseURL: string) {
    const base = String(apiBaseURL).replace(/\/+$/, "");
    const path = url?.split(/[?#]/, 1)[0] || "";
    return (path.startsWith(`${base}/resources/`) || path.startsWith(`${base}/team/resources/`)) && path.endsWith("/file");
}

const RESOURCE_FILE_PATH = /\/(?:api\/)?(?:team\/)?resources\/([^/]+)\/file$/;

function resourceIdFromResourceFilePath(path: string) {
    const match = path.match(RESOURCE_FILE_PATH);
    if (!match) return "";
    try {
        return decodeURIComponent(match[1]);
    } catch {
        return "";
    }
}

function resourceIdFromTrustedLocalFileUrl(url: string) {
    try {
        const parsed = new URL(url, "http://127.0.0.1");
        if (parsed.protocol === "wails:") return resourceIdFromResourceFilePath(parsed.pathname);
        if ((parsed.protocol === "http:" || parsed.protocol === "https:") && (parsed.hostname === "127.0.0.1" || parsed.hostname === "localhost" || (typeof window !== "undefined" && parsed.origin === window.location.origin))) {
            return resourceIdFromResourceFilePath(parsed.pathname);
        }
        if (url.startsWith("/") && !url.startsWith("//")) return resourceIdFromResourceFilePath(parsed.pathname);
        return "";
    } catch {
        return "";
    }
}

export function ownedResourceIdFromMediaRefForBase(storageKey: string | undefined, url: string | undefined, apiBaseURL: string) {
    const fromKey = resourceIdFromStorageKey(storageKey);
    if (fromKey) return fromKey;
    if (!url?.trim()) return "";
    if (isResourceUrlForBase(url, apiBaseURL)) return resourceIdFromResourceFilePath(url.split(/[?#]/, 1)[0] || "");
    return resourceIdFromTrustedLocalFileUrl(url);
}

export function teamResourceFileUrl(id: string, apiBaseURL: string) {
    return `${String(apiBaseURL).replace(/\/+$/, "")}/team/resources/${encodeURIComponent(id)}/file`;
}
