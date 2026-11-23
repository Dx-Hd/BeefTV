import { afterEach, beforeEach, expect, test } from "bun:test";
import axios, { type InternalAxiosRequestConfig } from "axios";
import type LocalForage from "localforage";

import { IMAGE_FILES_STORE_NAME, installLocalForageStoreFactoryForTests, MEDIA_FILES_STORE_NAME, RESOURCE_BLOBS_STORE_NAME } from "@/lib/localforage-storage";
import { setActiveUserScope } from "@/lib/user-scope";
import { apiClient } from "@/services/api/request";
import { getResource, getResourceBlob, refreshResource, resourceFileUrl, ResourceUploadError, uploadResourceFile } from "@/services/api/resources";
import { uploadMediaFile } from "@/services/file-storage";
import { resolveImageUrl, uploadImage } from "@/services/image-storage";
import { cacheResourceObjectUrl, clearTeamResourceCache, getCachedResourceBlob, peekCachedResourceObjectUrl } from "@/services/resource-blob-cache";
import { resolveResourceVideoPlayback } from "@/services/resource-video-playback";
import { endTeamCanvasSession, getTeamCanvasSession, startTeamCanvasSession } from "@/services/team-canvas-session";
import type { TeamRole } from "@/services/api/team";

const adapter = apiClient.defaults.adapter;
const revoke = URL.revokeObjectURL;
let writes: string[];
let revoked: string[];

function session(teamId = "team-a", memberId = "member-a", role: TeamRole = "editor") {
    const current = startTeamCanvasSession({ session: `fixture-${teamId}-${memberId}`, member: { id: memberId, teamId, login: "fixture", displayName: "Fixture", role, active: true } }, "canvas-a");
    setActiveUserScope(current.scope, { persist: false });
    return current;
}

function fail(config: InternalAxiosRequestConfig, status: number, msg: string): never {
    throw new axios.AxiosError(msg, "ERR_BAD_REQUEST", config, undefined, { data: { code: status, msg }, status, statusText: "Error", headers: {}, config });
}

function installImageFixture() {
    const previous = globalThis.Image;
    globalThis.Image = class {
        naturalWidth = 2;
        naturalHeight = 2;
        onload: (() => void) | null = null;
        onerror: (() => void) | null = null;
        set src(_value: string) { queueMicrotask(() => this.onload?.()); }
    } as unknown as typeof Image;
    return () => { globalThis.Image = previous; };
}

beforeEach(() => {
    writes = [];
    revoked = [];
    URL.revokeObjectURL = (url) => { revoked.push(url); revoke(url); };
    installLocalForageStoreFactoryForTests((name) => ({
        ready: async () => undefined,
        getItem: async () => null,
        setItem: async (_key: string, value: unknown) => { writes.push(name); return value; },
        removeItem: async () => undefined,
        keys: async () => [], length: async () => 0, iterate: async () => undefined,
    }) as unknown as LocalForage);
});

afterEach(() => {
    const current = getTeamCanvasSession();
    if (current) { clearTeamResourceCache(current); endTeamCanvasSession(current); }
    else clearTeamResourceCache();
    setActiveUserScope("guest", { persist: false });
    apiClient.defaults.adapter = adapter;
    URL.revokeObjectURL = revoke;
    installLocalForageStoreFactoryForTests();
});

test("团队上传使用真实响应、成员令牌和稳定幂等键，不走个人分片接口", async () => {
    const current = session();
    const file = new File(["fixture-image"], "fixture.png", { type: "image/png" });
    const keys: string[] = [];
    const paths: string[] = [];
    let first = true;
    apiClient.defaults.adapter = async (config) => {
        paths.push(config.url || "");
        expect(config.headers.get("Authorization")).toBe(`Bearer ${current.auth.session}`);
        keys.push(String(config.headers.get("X-Idempotency-Key")));
        const form = config.data as FormData;
        expect(form.get("kind")).toBe("image");
        expect((form.get("file") as File).size).toBe(file.size);
        expect(form.get("width")).toBe("320");
        if (first) { first = false; throw new Error("fixture connection lost"); }
        return { config, status: 200, statusText: "OK", headers: {}, data: { code: 0, data: { id: "image-a", kind: "image", status: "ready", mimeType: "image/png", size: file.size, width: 320, height: 240, durationMs: 0, createdAt: "fixture" } } };
    };
    const meta = { fileName: file.name, width: 320, height: 240, idempotencyKey: "x".repeat(180) };
    const failure = await uploadResourceFile(file, "image", meta).catch((error) => error);
    expect(failure).toBeInstanceOf(ResourceUploadError);
    expect(failure.permanent).toBe(false);
    const saved = await uploadResourceFile(file, "image", meta);
    expect(saved).toMatchObject({ id: "image-a", kind: "image", status: "ready", size: file.size });
    expect(resourceFileUrl(saved.id)).toBe("/api/team/resources/image-a/file");
    expect(keys).toHaveLength(2);
    expect(keys[0]).toBe(keys[1]);
    expect(keys[0].length).toBeLessThanOrEqual(128);
    expect(paths).toEqual(["/team/resources", "/team/resources"]);
});

test("超限和无效回执均失败，团队不降级或调用个人接口", async () => {
    session();
    const huge = new Blob([new Uint8Array(51 * 1024 * 1024)], { type: "video/mp4" });
    const paths: string[] = [];
    apiClient.defaults.adapter = async (config) => { paths.push(config.url || ""); return fail(config, 413, "request body too large"); };
    const failure = await uploadResourceFile(huge, "video").catch((error) => error);
    expect(failure).toBeInstanceOf(ResourceUploadError);
    expect(failure.permanent).toBe(true);
    expect(failure.message).toContain("团队当前上传上限");
    expect(paths).toEqual(["/team/resources"]);
    apiClient.defaults.adapter = async (config) => ({ config, status: 200, statusText: "OK", headers: {}, data: { code: 0, data: { id: "unfinished", kind: "audio", status: "pending", size: 1 } } });
    await expect(uploadResourceFile(new Blob(["x"], { type: "audio/wav" }), "audio")).rejects.toThrow("尚未确认");
    expect(writes).not.toContain(RESOURCE_BLOBS_STORE_NAME);
});

test("上传的团队图片在缓存清理后重新鉴权恢复 Blob 地址", async () => {
    const current = session();
    const restoreImage = installImageFixture();
    const file = new Blob(["image-content"], { type: "image/png" });
    const paths: string[] = [];
    apiClient.defaults.adapter = async (config) => {
        paths.push(`${config.method} ${config.url}`);
        expect(config.headers.get("Authorization")).toBe(`Bearer ${current.auth.session}`);
        if (config.method === "post") return { config, status: 200, statusText: "OK", headers: {}, data: { code: 0, data: { id: "image-a", kind: "image", status: "ready", mimeType: "image/png", size: file.size, width: 2, height: 2, durationMs: 0, createdAt: "fixture" } } };
        return { config, status: 200, statusText: "OK", headers: {}, data: file };
    };
    try {
        const uploaded = await uploadImage(file);
        expect(uploaded.storageKey).toBe("resource:image-a");
        expect(uploaded.url).toBe("/api/team/resources/image-a/file");
        clearTeamResourceCache(current);
        const reopenedUrl = await resolveImageUrl(uploaded.storageKey, uploaded.url);
        expect(reopenedUrl.startsWith("blob:")).toBe(true);
        expect(await (await fetch(reopenedUrl)).text()).toBe("image-content");
        expect(paths).toEqual(["post /team/resources", "get /team/resources/image-a/file"]);
        expect(writes).not.toContain(IMAGE_FILES_STORE_NAME);
    } finally {
        restoreImage();
    }
});

test("图片、视频和音频上传失败都不会写入个人本地素材库", async () => {
    session();
    const restoreImage = installImageFixture();
    const previousWarn = console.warn;
    const paths: string[] = [];
    console.warn = () => {};
    apiClient.defaults.adapter = async (config) => { paths.push(config.url || ""); return fail(config, 503, "团队素材服务不可用"); };
    try {
        await expect(uploadImage(new Blob(["image"], { type: "image/png" }))).rejects.toThrow("团队素材服务不可用");
        await expect(uploadMediaFile(new Blob(["video"], { type: "video/mp4" }), "video")).rejects.toThrow("团队素材服务不可用");
        await expect(uploadMediaFile(new Blob(["audio"], { type: "audio/wav" }), "audio")).rejects.toThrow("团队素材服务不可用");
        expect(paths).toEqual(["/team/resources", "/team/resources", "/team/resources"]);
        expect(writes).not.toContain(IMAGE_FILES_STORE_NAME);
        expect(writes).not.toContain(MEDIA_FILES_STORE_NAME);
        expect(writes).not.toContain(RESOURCE_BLOBS_STORE_NAME);
    } finally {
        restoreImage();
        console.warn = previousWarn;
    }
});

test("查看成员可认证读取图片视频音频，但不能上传", async () => {
    const current = session("team-view", "viewer", "viewer");
    const paths: string[] = [];
    apiClient.defaults.adapter = async (config) => {
        paths.push(config.url || "");
        expect(config.headers.get("Authorization")).toBe(`Bearer ${current.auth.session}`);
        return { config, status: 200, statusText: "OK", headers: {}, data: new Blob([config.url || ""], { type: "application/octet-stream" }) };
    };
    for (const kind of ["image", "audio"]) {
        const url = await cacheResourceObjectUrl(`resource:${kind}`);
        expect(url.startsWith("blob:")).toBe(true);
        expect(await (await fetch(url)).text()).toBe(`/team/resources/${kind}/file`);
    }
    const video = await resolveResourceVideoPlayback("resource:video", "", new AbortController().signal);
    expect(typeof video).toBe("object");
    expect(await (video as { blob: Blob }).blob.text()).toBe("/team/resources/video/file");
    await expect(uploadResourceFile(new Blob(["x"]), "image")).rejects.toThrow("不能上传");
    expect(paths).toEqual(["/team/resources/image/file", "/team/resources/audio/file", "/team/resources/video/file"]);
    expect(writes).not.toContain(RESOURCE_BLOBS_STORE_NAME);
});

test("团队会话切换隔离相同资源 ID，退出清理 Object URL", async () => {
    const first = session("team-a", "member-a");
    apiClient.defaults.adapter = async (config) => ({ config, status: 200, statusText: "OK", headers: {}, data: new Blob([String(config.headers.get("Authorization"))]) });
    const oldUrl = await cacheResourceObjectUrl("resource:shared");
    expect(await (await fetch(oldUrl)).text()).toContain("team-a-member-a");
    endTeamCanvasSession(first);
    const second = session("team-b", "member-b");
    expect(peekCachedResourceObjectUrl("resource:shared")).toBe("");
    expect(revoked).toContain(oldUrl);
    const newUrl = await cacheResourceObjectUrl("resource:shared");
    expect(newUrl).not.toBe(oldUrl);
    expect(await (await fetch(newUrl)).text()).toContain("team-b-member-b");
    clearTeamResourceCache(second);
    expect(revoked).toContain(newUrl);
    expect(await getCachedResourceBlob("resource:shared")).not.toBeNull();
    expect(writes).not.toContain(RESOURCE_BLOBS_STORE_NAME);
});

test("切换会话时旧请求不能回写缓存，也不触发新成员的请求", async () => {
    const first = session();
    let release!: () => void;
    let started!: () => void;
    const began = new Promise<void>((resolve) => { started = resolve; });
    const gate = new Promise<void>((resolve) => { release = resolve; });
    const calls: string[] = [];
    apiClient.defaults.adapter = async (config) => {
        calls.push(String(config.headers.get("Authorization")));
        started();
        await gate;
        return { config, status: 200, statusText: "OK", headers: {}, data: new Blob(["old"]) };
    };
    const pending = cacheResourceObjectUrl("resource:shared");
    await began;
    clearTeamResourceCache(first);
    endTeamCanvasSession(first);
    session("team-b", "member-b");
    release();
    await expect(pending).rejects.toThrow();
    expect(peekCachedResourceObjectUrl("resource:shared")).toBe("");
    expect(calls).toEqual([`Bearer ${first.auth.session}`]);
});

test("团队资源元数据按 ID 鉴权读取，不依赖最近素材列表", async () => {
    const current = session("team-view", "viewer", "viewer");
    const paths: string[] = [];
    apiClient.defaults.adapter = async (config) => {
        paths.push(config.url || "");
        expect(config.headers.get("Authorization")).toBe(`Bearer ${current.auth.session}`);
        return { config, status: 200, statusText: "OK", headers: {}, data: { code: 0, data: { id: "old id", kind: "image", status: "ready", size: 8, mimeType: "image/png", width: 2, height: 2, durationMs: 0, createdAt: "fixture" } } };
    };
    expect(await getResource("old id")).toMatchObject({ id: "old id", userId: "team-view", kind: "image", status: "ready" });
    expect(await refreshResource("old id")).toMatchObject({ id: "old id", size: 8 });
    expect(paths).toEqual(["/team/resources/old%20id", "/team/resources/old%20id"]);
});

test("团队资源元数据回执错误及权限错误直接传播", async () => {
    session();
    apiClient.defaults.adapter = async (config) => ({ config, status: 200, statusText: "OK", headers: {}, data: { code: 0, data: { id: "other", kind: "image", status: "ready", size: 1 } } });
    await expect(getResource("expected")).rejects.toThrow("回执不匹配");
    apiClient.defaults.adapter = async (config) => ({ config, status: 200, statusText: "OK", headers: {}, data: { code: 0, data: { id: "expected", kind: "image", status: "ready", size: -1 } } });
    await expect(getResource("expected")).rejects.toThrow("回执无效");
    apiClient.defaults.adapter = async (config) => fail(config, 403, "没有团队资源访问权限");
    await expect(getResource("expected")).rejects.toThrow("没有团队资源访问权限");
});

test("团队资源元数据请求期间切换成员不返回旧数据", async () => {
    const first = session();
    let release!: () => void;
    let started!: () => void;
    const began = new Promise<void>((resolve) => { started = resolve; });
    const gate = new Promise<void>((resolve) => { release = resolve; });
    const authorizations: string[] = [];
    apiClient.defaults.adapter = async (config) => {
        authorizations.push(String(config.headers.get("Authorization")));
        started();
        await gate;
        return { config, status: 200, statusText: "OK", headers: {}, data: { code: 0, data: { id: "shared", kind: "image", status: "ready", size: 1 } } };
    };
    const pending = getResource("shared");
    await began;
    endTeamCanvasSession(first);
    session("team-b", "member-b");
    release();
    await expect(pending).rejects.toThrow("团队已切换");
    expect(authorizations).toEqual([`Bearer ${first.auth.session}`]);
});

test("读取鉴权失败向调用方传播，不落本地缓存", async () => {
    session();
    apiClient.defaults.adapter = async (config) => fail(config, 401, "登录已失效");
    await expect(getResourceBlob("resource:private")).rejects.toThrow("登录已失效");
    await expect(cacheResourceObjectUrl("resource:private")).rejects.toThrow("登录已失效");
    expect(writes).not.toContain(RESOURCE_BLOBS_STORE_NAME);
});
