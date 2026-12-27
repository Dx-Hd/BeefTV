import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { test } from "node:test";
import { chromium } from "playwright";
import { checkLedgerGeneration } from "./team-ledger-workflow.browser.mjs";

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
        const managedLink = (page, title) => link(page, title).and(page.locator('a[data-nav-id^="hosted:"]'));
        for (const title of ["团队管理", "模型配置", "积分定价"]) await managedLink(p, title).waitFor();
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

        await managedLink(q, "积分定价").click();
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

test("网站团队积分只允许最高权限账号发放和调整成员上限", { skip: !origin, timeout: 120000 }, async () => {
    assert.match(origin, /^https?:\/\/127\.0\.0\.1:\d+$/);
    const browser = await chromium.launch({ headless: true, executablePath: process.env.PERSONAL_BROWSER || undefined });
    const makeContext = () => browser.newContext({ ignoreHTTPSErrors: true, serviceWorkers: "block", viewport: { width: 1280, height: 900 } });
    const [a, b, manager, editor, guest] = await Promise.all(Array.from({ length: 5 }, makeContext));
    try {
        const owner = "nav-qa-owner";
        const bootstrap = await guest.request.post(origin + "/api/team/register", { headers: { Origin: origin }, data: { login: owner, displayName: "导航验收", password: secret } });
        assert.ok([200, 400, 403, 409].includes(bootstrap.status()));
        await guest.clearCookies();
        const [p, q, m, e] = await Promise.all([a.newPage(), b.newPage(), manager.newPage(), editor.newPage()]);
        await Promise.all([signIn(p, owner), signIn(q, owner)]);
        const { user: root } = await api(a, "/api/team/account/me");
        assert.equal(root.isSuperAdmin, true);
        const suffix = randomUUID().slice(0, 8);
        const managerLogin = "ledger-admin-" + suffix, editorLogin = "ledger-editor-" + suffix;
        for (const login of [managerLogin, editorLogin]) {
            await api(a, "/api/team/account/system-permissions/users", { method: "POST", userId: root.id, body: { login, displayName: login, password: secret } });
        }
        await Promise.all([signIn(m, managerLogin), signIn(e, editorLogin)]);
        const managerId = (await api(manager, "/api/team/account/me")).user.id;
        const editorId = (await api(editor, "/api/team/account/me")).user.id;
        await api(a, "/api/team/account/system-permissions/" + managerId, { method: "PUT", userId: root.id, body: { permissions: ["points"] } });
        const group = await api(manager, "/api/team/account/teams", { method: "POST", userId: managerId, body: { name: "拍摄组-" + suffix } });
        const invite = await api(manager, "/api/team/invitations", { method: "POST", teamSession: group.session, body: { role: "editor", hours: 1 } });
        const joined = await api(editor, "/api/team/account/join", { method: "POST", userId: editorId, body: { invitation: invite.code } });
        await api(a, "/api/team/account/teams", { method: "POST", userId: root.id, body: { name: "另一组-" + suffix } });
        assert.equal((await api(a, "/api/team/account/me")).teams.some(t => t.teamId === group.team.id), false);
        const route = "/api/team/account/point-admin/teams", detail = route + "/" + group.team.id;
        const grant = detail + "/points/grants", limit = detail + "/members/" + joined.member.id + "/point-limit";
        const target = origin + "/team?manage=points&team=" + encodeURIComponent(group.team.id);
        await api(guest, route, { status: 401 });
        for (const [ctx, page, userId] of [[manager, m, managerId], [editor, e, editorId]]) {
            await page.reload();
            await link(page, "进入个人工作台").waitFor();
            assert.equal(await link(page, "团队积分").count(), 0);
            await page.goto(target);
            await page.getByText("仅最高权限账号可以管理团队积分").waitFor();
            await api(ctx, detail, { userId, status: 403 });
            await api(ctx, grant, { method: "POST", userId, body: { operationId: randomUUID(), amount: 9 }, status: 403 });
            await api(ctx, limit, { method: "PUT", userId, body: { limit: 3, revision: 0 }, status: 403 });
        }
        await link(p, "团队积分").click();
        const picker = p.getByRole("combobox", { name: "选择团队" });
        await picker.click();
        const option = p.getByText(group.team.name, { exact: true });
        const available = await api(a, route, { userId: root.id });
        for (let row = 0; row < available.length && !(await option.isVisible()); row++) await picker.press("ArrowDown");
        await option.click();
        await q.goto(target);
        const balance = page => page.locator(".team-member-balance");
        await balance(q).waitFor();
        assert.match(await balance(q).innerText(), /^0\s*积分$/);
        let operationId;
        let confirmCommit;
        const firstGrantCommitted = new Promise(resolve => { confirmCommit = resolve; });
        await p.route("**/points/grants", async request => {
            if (operationId) {
                assert.equal(request.request().postDataJSON().operationId, operationId);
                return request.continue();
            }
            const response = await request.fetch();
            assert.equal(response.status(), 200);
            operationId = request.request().postDataJSON().operationId;
            confirmCommit();
            return request.abort("failed");
        });
        await p.getByLabel("发放数量").fill("120");
        await p.getByText(`向「${group.team.name}」发放 120 积分，团队余额从 0 变为 120。`).waitFor();
        await p.getByRole("button", { name: "发放积分", exact: true }).click();
        await firstGrantCommitted;
        await p.getByRole("button", { name: "核对并重试" }).waitFor();
        await p.reload();
        await p.getByRole("button", { name: "核对并重试" }).click();
        await p.getByText("积分已发放", { exact: true }).waitFor();
        await q.reload();
        await balance(q).waitFor();
        assert.match(await balance(q).innerText(), /^120\s*积分$/);
        const ledger = () => api(b, detail, { userId: root.id });
        const credited = await ledger();
        assert.equal(credited.events.filter(v => v.kind === "grant").length, 1);
        assert.equal(credited.events.find(v => v.kind === "grant").actorId, root.id);
        const editorPanel = page => page.locator("details").filter({ has: page.getByLabel(`管理${editorLogin}积分上限`, { exact: true }) });
        await editorPanel(p).locator("summary").click();
        await editorPanel(p).getByRole("spinbutton").fill("35");
        await editorPanel(p).getByRole("button", { name: "保存上限" }).click();
        await p.getByText("成员上限已保存").waitFor();
        await api(b, limit, { method: "PUT", userId: root.id, body: { limit: 999, revision: 0 }, status: 409 });
        await q.reload();
        await editorPanel(q).locator("summary").click();
        assert.equal(await editorPanel(q).getByRole("spinbutton").inputValue(), "35");
        await editorPanel(q).getByRole("spinbutton").fill("0");
        await editorPanel(q).getByRole("button", { name: "保存上限" }).click();
        await q.getByText("成员上限已保存").waitFor();
        assert.equal((await ledger()).usage.find(v => v.memberId === joined.member.id).limit, 0);
        await editorPanel(q).getByRole("button", { name: "取消上限" }).click();
        await q.getByText("成员上限已取消").waitFor();
        const final = await ledger();
        assert.equal(final.account.balance, 120);
        assert.equal(final.usage.find(v => v.memberId === joined.member.id).limit, null);
        assert.equal(final.events.filter(v => v.kind === "limit").length, 3);
        const visible = await api(editor, "/api/team/points", { teamSession: joined.session });
        assert.equal(visible.account.balance, 120);
        assert.equal(visible.events.some(v => v.actorId || v.operationId), false);
        const sourceId = credited.events.find(v => v.kind === "grant").id;
        const correction = detail + "/ledger/" + sourceId + "/corrections";
        await api(guest, detail + "/ledger", { status: 401 });
        for (const [ctx, userId] of [[manager, managerId], [editor, editorId]]) {
            await api(ctx, detail + "/ledger", { userId, status: 403 });
            await api(ctx, correction, { method: "POST", userId, body: { operationId: randomUUID(), expectedTotal: 120, correctedTotal: 80, reason: "权限测试" }, status: 403 });
        }
        await api(b, grant, { method: "POST", userId: root.id, body: { operationId: randomUUID(), expectedBalance: 0, amount: 10 }, status: 409 });
        await p.reload();
        const original = p.getByRole("listitem").filter({ hasText: "当前计入 120 积分" });
        await original.getByRole("button", { name: "更正发放" }).click();
        const adjust = p.getByRole("dialog", { name: "更正发放" });
        await adjust.getByLabel("正确发放数量").fill("80");
        await adjust.getByLabel("更正原因").fill("验收错发更正");
        await adjust.getByText("本次余额变动 -40 积分。").waitFor();
        let correctionId;
        await p.route("**/ledger/*/corrections", async route => {
            correctionId = route.request().postDataJSON().operationId;
            const response = await route.fetch();
            assert.equal(response.status(), 200);
            await route.abort("failed");
        });
        await adjust.getByRole("button", { name: "确认更正" }).click();
        await adjust.getByRole("button", { name: "核对并重试更正" }).waitFor();
        await q.reload();
        await q.getByText("当前计入 80 积分").waitFor();
        assert.match(await balance(q).innerText(), /^80\s*积分$/);
        await p.unroute("**/ledger/*/corrections");
        await p.reload();
        const receipt = p.waitForRequest(r => r.method() === "POST" && r.url().endsWith(correction));
        await p.getByRole("button", { name: "核对并重试更正" }).click();
        assert.equal((await receipt).postDataJSON().operationId, correctionId);
        await p.getByText("发放已更正，原流水与更正流水均已保留。").waitFor();
        const siteHistory = () => api(b, detail + "/ledger", { userId: root.id });
        const history = await siteHistory();
        assert.equal(history.items.filter(row => row.kind === "grant_correction").length, 1);
        assert.equal(history.items.find(row => row.kind === "grant_correction").actorName, "导航验收");
        await q.getByLabel("筛选成员").click();
        await q.locator(".ant-select-item-option").filter({ hasText: editorLogin }).click();
        await q.getByText("成员 " + editorLogin, { exact: true }).first().waitFor();
        assert.equal(await q.getByRole("button", { name: "更正发放" }).count(), 0);
        await q.getByRole("button", { name: "清除筛选" }).click();
        await q.getByLabel("筛选类型").click();
        await q.locator(".ant-select-item-option").filter({ hasText: "更正" }).click();
        await q.getByRole("button", { name: "查看原单" }).click();
        await q.getByText("当前计入 80 积分").waitFor();
        await q.getByRole("button", { name: "清除筛选" }).click();
        await q.getByLabel("结束日期").fill("2000-01-01");
        await q.getByText("没有符合条件的积分流水。").waitFor();
        await q.getByRole("button", { name: "清除筛选" }).click();
        if (process.env.LEDGER_TEST_LOCAL_MODEL) {
            await checkLedgerGeneration({ api, origin, a, b, editor, p, q, e, joined, manager, group, root, detail, limit, target, sourceId, editorId });
        }
    } finally { await browser.close(); }
});
