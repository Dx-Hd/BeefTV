import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { test } from "node:test";
import { chromium } from "playwright";

const origin = process.env.HOSTED_MANAGEMENT_QA_ORIGIN;
const secret = "local-navigation-fixture-only";
const rates = "/api/system-config/settings/text-point-rates";
const models = "/api/system-config/workspace/model-config";
const link = (page, name) => page.getByRole("link", { name, exact: true });

async function api(context, path, { method = "GET", body, userId, teamSession, status = 200 } = {}) {
    const headers = { Origin: origin };
    if (userId) Object.assign(headers, { "X-DXTV-Account": userId, "X-DXTV-Personal-Account": userId });
    if (teamSession) headers.Authorization = "Bearer " + teamSession;
    const response = await context.request.fetch(origin + path, { method, headers, data: body, maxRedirects: 0 });
    assert.equal(response.status(), status, method + " " + path + " " + (response.status() !== status ? (await response.json()).msg : ""));
    const result = await response.json();
    if (status === 200) assert.equal(result.code, 0);
    return result.data;
}

async function signIn(page, login) {
    await page.goto(origin + "/team");
    await page.getByLabel("账号", { exact: true }).fill(login);
    await page.getByLabel("密码", { exact: true }).fill(secret);
    await page.getByRole("button", { name: "登录", exact: true }).click();
    await link(page, "进入个人工作台").waitFor();
}

async function openWorkspace(page) {
    await link(page, "进入个人工作台").click();
    await page.locator('main[aria-label="DXTV 首页"]').waitFor({ timeout: 40000 });
    const later = page.getByRole("button", { name: /^稍\s*后$/ });
    await later.waitFor({ timeout: 2500 }).catch(() => {});
    if (await later.isVisible()) await later.click();
}

test("个人工作台及个人、团队画布按账号和团队角色提供管理入口", { skip: !origin, timeout: 150000 }, async () => {
    assert.match(origin, /^https?:\/\/127\.0\.0\.1:\d+$/);
    const browser = await chromium.launch({ headless: true, executablePath: process.env.PERSONAL_BROWSER || undefined });
    const context = () => browser.newContext({ ignoreHTTPSErrors: true, serviceWorkers: "block", viewport: { width: 1440, height: 960 } });
    const [a, b, ordinary, teamAdmin] = await Promise.all([context(), context(), context(), context()]);
    const unique = randomUUID().slice(0, 8);
    const owner = "nav-qa-owner";
    try {
        // The fixture accepts the first account as owner, including when public registration is closed.
        const init = await context();
        const bootstrap = await init.request.post(origin + "/api/team/register", { headers: { Origin: origin }, data: { login: owner, displayName: "导航验收", password: secret } });
        assert.ok([200, 400, 403, 409].includes(bootstrap.status()));
        await init.close();
        const [p, q, member, admin] = await Promise.all([a.newPage(), b.newPage(), ordinary.newPage(), teamAdmin.newPage()]);
        await Promise.all([signIn(p, owner), signIn(q, owner)]);
        const { user } = await api(a, "/api/team/account/me");
        assert.equal(user.isSuperAdmin, true);
        assert.equal((await api(b, "/api/team/account/me")).user.id, user.id);
        const ownerCall = (path, options) => api(a, path, { userId: user.id, ...options });
        const editorLogin = "nav-editor-" + unique;
        const adminLogin = "nav-team-" + unique;
        for (const login of [editorLogin, adminLogin]) {
            await ownerCall("/api/team/account/system-permissions/users", { method: "POST", body: { login, displayName: login, password: secret } });
        }
        await Promise.all([signIn(member, editorLogin), signIn(admin, adminLogin)]);
        const editorId = (await api(ordinary, "/api/team/account/me")).user.id;
        const adminId = (await api(teamAdmin, "/api/team/account/me")).user.id;
        const group = await api(teamAdmin, "/api/team/account/teams", { method: "POST", userId: adminId, body: { name: "导航验收团队" + unique } });
        const invite = await api(teamAdmin, "/api/team/invitations", { method: "POST", teamSession: group.session, body: { role: "editor", hours: 1 } });
        await api(ordinary, "/api/team/account/join", { method: "POST", userId: editorId, body: { invitation: invite.code } });
        const ownerTeam = await ownerCall("/api/team/account/teams", { method: "POST", body: { name: "画布导航" + unique } });
        await api(a, "/api/team/canvases", { method: "POST", teamSession: ownerTeam.session, body: { document: { id: "qa-" + unique, title: "菜单验收", revision: 0, nodes: [], connections: [] } } });
        const canvasId = "personal-" + unique;
        await ownerCall("/api/canvas-projects/" + canvasId, { method: "PUT", body: { project: { id: canvasId, title: "个人菜单验收", nodes: [], connections: [], revision: 0 } } });

        const config = await ownerCall(models);
        await ownerCall(models, { method: "PUT", body: { expectedRevision: config.revision, config: { channels: [{ id: "nav-test", name: "导航验收", baseUrl: "https://fixture.invalid/v1", apiFormat: "openai", models: ["nav-text"] }] } } });
        const table = await ownerCall(rates);
        const item = { modelKey: "nav-test::nav-text", pointsPerCall: 3, maxOutputTokens: 2048 };
        await ownerCall(rates, { method: "PUT", body: { revision: table.revision, items: [item] } });

        await Promise.all([openWorkspace(p), openWorkspace(q), openWorkspace(admin), openWorkspace(member)]);
        for (const title of ["团队管理", "模型配置", "积分定价"]) await link(p, title).waitFor();
        await link(admin, "团队管理").waitFor();
        await link(member, "个人模型服务").waitFor();
        for (const actor of [member, admin]) {
            for (const title of ["模型配置", "积分定价"]) assert.equal(await link(actor, title).count(), 0);
        }
        assert.equal(await link(member, "团队管理").count(), 0);
        await link(admin, "团队管理").click();
        await admin.getByText("团队管理", { exact: true }).waitFor();
        await admin.getByRole("button", { name: "进入团队", exact: true }).click();
        await admin.getByRole("heading", { name: "团队管理" }).waitFor();

        await link(q, "积分定价").click();
        const amount = page => page.getByLabel("第 1 条文本积分", { exact: true });
        await amount(q).waitFor();
        assert.equal(await amount(q).inputValue(), "3");
        await p.goto(origin + "/canvas/" + canvasId);
        await p.locator("[data-canvas-editor]").waitFor();
        await p.getByRole("button", { name: "打开画布菜单" }).click();
        await link(p, "团队管理").waitFor();
        await link(p, "模型配置").waitFor();
        const [pricing] = await Promise.all([p.waitForEvent("popup"), link(p, "积分定价").click()]);
        await amount(pricing).fill("17");
        const [saved] = await Promise.all([pricing.waitForResponse(r => r.request().method() === "PUT" && r.url().endsWith(rates)), pricing.getByRole("button", { name: "保存文本定价" }).click()]);
        assert.equal(saved.status(), 200);
        await q.reload();
        await amount(q).waitFor();
        assert.equal(await amount(q).inputValue(), "17");

        await p.goto(origin + "/team");
        await p.getByText(ownerTeam.team.name, { exact: false }).locator("..").getByRole("button", { name: "进入团队" }).click();
        await p.getByRole("button", { name: "打开", exact: true }).click();
        const canvas = p.frameLocator('iframe[title="团队画布"]');
        await canvas.getByRole("button", { name: "打开画布菜单" }).click();
        await link(canvas, "积分定价").waitFor();
        const [settings] = await Promise.all([p.waitForEvent("popup"), link(canvas, "模型配置").click()]);
        assert.equal(new URL(settings.url()).pathname, "/system-settings");
        await settings.getByRole("navigation", { name: "系统配置" }).waitFor();
        await canvas.getByRole("button", { name: "打开画布菜单" }).click();
        await link(canvas, "团队管理").click();
        await p.getByRole("heading", { name: "团队管理" }).waitFor();

        for (const [ctx, id] of [[ordinary, editorId], [teamAdmin, adminId]]) {
            for (const path of [rates, models]) await api(ctx, path, { method: "PUT", body: {}, userId: id, status: 403 });
        }
        assert.equal((await ownerCall(rates)).items[0].pointsPerCall, 17);
    } finally {
        await browser.close();
    }
});
