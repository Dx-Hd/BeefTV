import { beforeEach, expect, mock, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { MemoryRouter } from "react-router";
import { App } from "antd";

mock.module("@/components/account-settings/account-settings-modal", () => ({ AccountSettingsModal: () => null }));
mock.module("@/services/api/team-member", () => ({
    changeTeamAccountPassword: async () => { throw new Error("unexpected password change in markup test"); },
    teamAccountMe: async () => { throw new Error("unexpected read in markup test"); },
    loginTeamAccount: async () => { throw new Error("unexpected login in markup test"); },
    registerTeamAccount: async () => { throw new Error("unexpected register in markup test"); },
    logoutTeamAccount: async () => { throw new Error("unexpected logout in markup test"); },
}));

const { WorkspaceTeamAccount } = await import("@/components/layout/workspace-team-account");
const { hasAccountSession, markAccountSession } = await import("@/services/team-account-session");

const store = new Map<string, string>();
globalThis.localStorage = {
    getItem: (key: string) => store.get(key) ?? null,
    setItem: (key: string, value: string) => { store.set(key, String(value)); },
    removeItem: (key: string) => { store.delete(key); },
    clear: () => store.clear(),
    key: (index: number) => [...store.keys()][index] ?? null,
    get length() { return store.size; },
} as Storage;

function markup(collapsed = false) {
    return renderToStaticMarkup(
        <MemoryRouter><App><WorkspaceTeamAccount collapsed={collapsed} /></App></MemoryRouter>,
    );
}

beforeEach(() => {
    localStorage.removeItem("dxtv-account-session");
});

test("未登录时左下角是独立的注册/登录入口，而不是 BeefTV 连接按钮", () => {
    const html = markup();
    expect(html).toContain("注册 / 登录");
    expect(html).not.toContain("登录 BeefTV");
});

test("折叠态保留可访问名称", () => {
    expect(markup(true)).toContain('aria-label="注册或登录账号"');
});

test("账号会话标记只记录小型状态，可往返清除", () => {
    expect(hasAccountSession()).toBe(false);
    markAccountSession(true);
    expect(hasAccountSession()).toBe(true);
    expect(localStorage.getItem("dxtv-account-session")).toBe("1");
    markAccountSession(false);
    expect(hasAccountSession()).toBe(false);
    expect(localStorage.getItem("dxtv-account-session")).toBeNull();
});
