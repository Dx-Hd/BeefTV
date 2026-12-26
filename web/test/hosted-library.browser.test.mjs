import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { test } from "node:test";
import { chromium } from "playwright";

// Only point this at a disposable, empty Rust workspace allowing two test registrations.
const origin = process.env.BEEFTV_LIBRARY_TEST_ORIGIN;

function button(scope, name) {
    return scope.getByRole("button", { name: new RegExp("^" + name.split("").join("\\s*") + "$", "u") });
}

async function openWorkspace(browser, displayName) {
    const context = await browser.newContext({ viewport: { width: 1450, height: 955 }, serviceWorkers: "block" });
    await context.route("**/*", route => new URL(route.request().url()).origin === origin ? route.continue() : route.abort());
    const response = await context.request.post(origin + "/api/team/register", {
        data: { login: "library-" + randomUUID().slice(0, 8), password: randomUUID(), displayName },
    });
    assert.equal(response.status(), 200);
    const { session, user } = (await response.json()).data;
    const page = await context.newPage();
    page.setDefaultTimeout(15000);
    const errors = [];
    page.on("pageerror", error => errors.push(error.name));
    return { page, errors, user, request: context.request, headers: { Authorization: "Bearer " + session } };
}

async function openPage(page, path, marker) {
    await page.goto(origin + path);
    await marker.waitFor();
    const later = button(page, "稍后");
    if (await later.isVisible()) await later.click();
}

async function perform(page, method, prefix, action) {
    const [response] = await Promise.all([
        page.waitForResponse(r => r.request().method() === method && new URL(r.url()).pathname.startsWith("/api/" + prefix)),
        action(),
    ]);
    assert.equal(response.status(), 200, prefix);
    const result = await response.json();
    assert.equal(result.code, 0, prefix);
    return result.data;
}

async function checkStyles({ page, headers, request }) {
    const canvas = await request.post(origin + "/api/canvas/projects", {
        headers, data: { id: "style-validation", title: "测试画布" },
    });
    assert.equal(canvas.status(), 200);
    await openPage(page, "/canvas/style-validation", page.getByLabel("画布工具", { exact: true }));
    await page.mouse.click(729, 432, { button: "right" });
    await page.getByText("添加节点", { exact: true }).first().click();
    await perform(page, "GET", "style-profiles", () => page.getByText("项目画风", { exact: true }).first().click());
    const picker = page.locator(".canvas-style-center-shell");
    await button(picker, "复制并编辑").first().click();
    await page.getByPlaceholder(/东方志怪/).fill("账户画风检查");
    const { profile } = await perform(page, "POST", "style-profiles", () => button(page, "保存到我的风格").click());
    assert.equal(profile.name, "账户画风检查");
    await picker.getByText(profile.name, { exact: true }).waitFor();
    await perform(page, "PATCH", "style-profiles/" + profile.id, () => picker.locator(".style-center-favorite-action").first().click());
    const result = await request.get(origin + "/api/style-profiles", { headers });
    assert.equal((await result.json()).data.profiles.find(item => item.id === profile.id)?.favorite, true);
}

async function checkPreferences({ page }) {
    const hide = button(page, "隐藏模板");
    await openPage(page, "/settings?section=prompts", hide);
    await perform(page, "PATCH", "settings/prompt-templates/", () => hide.click());
    await page.reload();
    await button(page, "显示已隐藏").waitFor();
    const limit = page.getByLabel("单画布容量上限（MB）");
    await openPage(page, "/settings?section=storage", limit);
    await limit.fill("18");
    const saved = await perform(page, "PATCH", "resources/storage-usage", () => button(page, "保存容量设置").click());
    assert.equal(saved.canvasDocumentMB, 18);
    await page.reload();
    await page.getByText(/当前上限为18 MB/).first().waitFor();
    await page.getByRole("link", { name: /账号容量，/ }).first().waitFor();
}

async function checkClient({ page }) {
    await page.getByRole("button", { name: "账号：浏览器验证" }).click();
    await page.getByText("BeefTV 账户", { exact: true }).last().click();
    await button(page, "通用设置").click();
    await page.getByLabel("管理 MCP 客户端").click();
    const codex = page.locator('[data-agent-client-kind="codex"]');
    await button(codex, "连接").click();
    const { client, token } = await perform(page, "POST", "agent-clients", () => button(codex, "生成连接配置").click());
    assert.equal(client.mode, "read-only");
    assert.ok((await codex.locator("pre").innerText()).includes("[mcp_servers.beefTV.env]"));
    const headers = { Authorization: "Bearer " + token, "X-BeefTV-Client": client.id };
    const discover = async () => {
        const raw = await fetch(origin + "/api/business/tools", { headers, redirect: "error" });
        await raw.arrayBuffer();
        return raw.status;
    };
    assert.equal(await discover(), 200);
    await codex.getByRole("status").filter({ hasText: "连接验证成功" }).waitFor();
    await button(codex.locator(".agent-connect-panel"), "收起").click();
    await button(codex, "管理").click();
    await button(codex, "断开").click();
    await perform(page, "DELETE", "agent-clients/" + client.id, () => button(page.locator(".ant-popconfirm"), "断开").click());
    assert.equal(await discover(), 403);
    assert.equal(await page.evaluate(t => [localStorage, sessionStorage].some(s => JSON.stringify(s).includes(t)), token), false);
}

test("托管工作区的画风、模板、容量与外部客户端遵循当前账号权限", { skip: !origin, timeout: 120000 }, async () => {
    assert.match(origin, /^http:\/\/127\.0\.0\.1:\d+$/);
    const browser = await chromium.launch({ headless: true });
    try {
        const admin = await openWorkspace(browser, "浏览器验证");
        assert.ok(admin.user.isSuperAdmin);
        await checkPreferences(admin);
        await checkClient(admin);
        await checkStyles(admin);

        const member = await openWorkspace(browser, "普通成员");
        const { page } = member;
        await openPage(page, "/settings?section=prompts", button(page, "隐藏模板"));
        await page.getByRole("link", { name: /账号容量，/ }).first().waitFor();
        await page.getByText("个人存储", { exact: true }).first().waitFor();
        await page.getByText("提示词偏好", { exact: true }).first().waitFor();
        assert.equal(await page.getByText("MCP 连接", { exact: true }).count(), 0);
        assert.equal(await button(page, "显示已隐藏").count(), 0);
        await openPage(page, "/settings?section=diagnostics", page.getByText("仅最高管理员可查看站点诊断。"));
        assert.equal(await button(page, "导出诊断包").count(), 0);
        const grant = await admin.request.put(origin + "/api/team/account/system-permissions/" + member.user.id, {
            headers: admin.headers, data: { permissions: ["agents"] },
        });
        assert.equal(grant.status(), 200);
        const link = page.getByText("MCP 连接", { exact: true }).first();
        await openPage(page, "/settings?section=storage", link);
        await link.click();
        await button(page.locator('[data-agent-client-kind="codex"]'), "连接").waitFor();
        assert.deepEqual([...admin.errors, ...member.errors], []);
    } finally {
        await browser.close();
    }
});
