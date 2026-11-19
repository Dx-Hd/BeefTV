import { afterEach, beforeEach, expect, test } from "bun:test";
import axios, { type InternalAxiosRequestConfig } from "axios";

import { apiClient } from "@/services/api/request";
import { canvasProjectQueryKey, getProject, getProjectUnit, getTeamCanvasProject, updateTeamCanvasProjectStyle } from "@/services/api/projects";
import { endTeamCanvasSession, startTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";

const previousAdapter = apiClient.defaults.adapter;
const previousWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
let session: TeamCanvasSession | undefined;
let windowFixture: Record<string, unknown>;

function start(role: "editor" | "viewer" = "editor") {
    return startTeamCanvasSession({ session: "fixture-token", member: { id: "member", teamId: "team", login: "fixture", displayName: "成员", role, active: true } }, "canvas");
}

function reply(config: InternalAxiosRequestConfig, value: unknown) {
    return { config, status: 200, statusText: "OK", headers: {}, data: { code: 0, msg: "ok", data: value } };
}

const detail = { project: { id: "project", name: "团队项目", status: "active", revision: 4, stylePresetId: "", styleProfileJson: "" }, units: [{ id: "chapter", projectId: "project", kind: "chapter", title: "第一章", sourceText: "", position: 0 }], assets: [], assetFolders: [] };

beforeEach(() => {
    windowFixture = { location: { href: "http://127.0.0.1:4318/team.html", origin: "http://127.0.0.1:4318", search: "" } };
    windowFixture.parent = windowFixture;
    Object.defineProperty(globalThis, "window", { configurable: true, writable: true, value: windowFixture });
});

afterEach(() => {
    if (session) endTeamCanvasSession(session);
    session = undefined;
    apiClient.defaults.adapter = previousAdapter;
    if (previousWindow) Object.defineProperty(globalThis, "window", previousWindow);
    else Reflect.deleteProperty(globalThis, "window");
});

test("团队项目详情、章节与画风均使用成员鉴权和版本", async () => {
    session = start();
    const calls: string[] = [];
    apiClient.defaults.adapter = async (config) => {
        calls.push(`${config.method} ${config.url}`);
        expect(config.headers.get("Authorization")).toBe("Bearer fixture-token");
        if (config.url?.endsWith("/canvas-detail")) { expect(config.params.canvasId).toBe("canvas"); return reply(config, detail); }
        if (config.url?.endsWith("/units/chapter")) { expect(config.params.canvasId).toBe("canvas"); return reply(config, { unit: { ...detail.units[0], sourceText: "正文" } }); }
        if (config.url?.endsWith("/canvas-style")) {
            expect(JSON.parse(String(config.data))).toEqual({ canvasId: "canvas", revision: 4, stylePresetId: "preset", styleProfileJson: "profile" });
            return reply(config, { project: { ...detail.project, revision: 5, stylePresetId: "preset" } });
        }
        throw new Error(`unexpected ${config.url}`);
    };
    expect((await getProject("project")).project.name).toBe("团队项目");
    expect((await getProjectUnit("project", "chapter")).unit.sourceText).toBe("正文");
    expect((await updateTeamCanvasProjectStyle(session, "project", 4, "preset", "profile")).project.revision).toBe(5);
    expect(calls).toEqual(["get /team/projects/project/canvas-detail", "get /team/projects/project/units/chapter", "patch /team/projects/project/canvas-style"]);
});

test("查看者不能写画风，版本冲突向上传播", async () => {
    session = start("viewer");
    let requests = 0;
    apiClient.defaults.adapter = async (config) => { requests++; throw new axios.AxiosError("fixture conflict", "ERR_BAD_REQUEST", config, undefined, { config, status: 409, statusText: "Conflict", headers: {}, data: { code: 409, msg: "项目已更新", reason: "conflict" } }); };
    await expect(updateTeamCanvasProjectStyle(session, "project", 4, "preset", "profile")).rejects.toThrow("查看成员不能修改");
    expect(requests).toBe(0);
    endTeamCanvasSession(session);
    session = start();
    await expect(updateTeamCanvasProjectStyle(session, "project", 4, "preset", "profile")).rejects.toMatchObject({ status: 409, reason: "conflict" });
    expect(requests).toBe(1);
});

test("同作用域重新登录隔离缓存并拒绝旧请求回执", async () => {
    session = start();
    const previous = session;
    const previousKey = canvasProjectQueryKey("project", previous);
    let entered!: () => void;
    let release!: () => void;
    const requested = new Promise<void>((resolve) => { entered = resolve; });
    const gate = new Promise<void>((resolve) => { release = resolve; });
    apiClient.defaults.adapter = async (config) => { entered(); await gate; return reply(config, detail); };
    const pending = getTeamCanvasProject(previous, "project");
    await requested;
    endTeamCanvasSession(previous);
    session = start();
    expect(session.scope).toBe(previous.scope);
    expect(canvasProjectQueryKey("project", session)).not.toEqual(previousKey);
    release();
    await expect(pending).rejects.toThrow("团队已切换");
});

test("个人项目和章节响应在切入团队后不可返回", async () => {
    const releases: Array<() => void> = [];
    let requests = 0;
    let entered!: () => void;
    const bothRequested = new Promise<void>((resolve) => { entered = resolve; });
    apiClient.defaults.adapter = async (config) => {
        requests++;
        if (requests === 2) entered();
        await new Promise<void>((resolve) => { releases.push(resolve); });
        return reply(config, config.url?.includes("/units/") ? { unit: { ...detail.units[0], sourceText: "个人正文" } } : detail);
    };
    const project = getProject("project");
    const unit = getProjectUnit("project", "chapter");
    await bothRequested;
    session = start();
    const settled = Promise.allSettled([project, unit]);
    releases.forEach((release) => release());
    for (const result of await settled) {
        expect(result.status).toBe("rejected");
        if (result.status === "rejected") expect(result.reason.message).toContain("团队已切换");
    }
});

test("团队会话缺失时不回退个人接口，个人模式保持原接口", async () => {
    const paths: string[] = [];
    apiClient.defaults.adapter = async (config) => { paths.push(String(config.url)); return reply(config, config.url?.includes("/units/") ? { unit: { ...detail.units[0], sourceText: "个人正文" } } : detail); };
    windowFixture.parent = {};
    windowFixture.location = { href: "http://127.0.0.1:4318/canvas?editor=1", origin: "http://127.0.0.1:4318", search: "?editor=1" };
    await expect(getProject("project")).rejects.toThrow("团队画布会话不可用");
    await expect(getProjectUnit("project", "chapter")).rejects.toThrow("团队画布会话不可用");
    expect(paths).toEqual([]);
    windowFixture.parent = windowFixture;
    windowFixture.location = { href: "http://127.0.0.1:4318/canvas", origin: "http://127.0.0.1:4318", search: "" };
    expect((await getProject("project")).project.name).toBe("团队项目");
    expect((await getProjectUnit("project", "chapter")).unit.sourceText).toBe("个人正文");
    expect(paths).toEqual(["/projects/project", "/projects/project/units/chapter"]);
});
