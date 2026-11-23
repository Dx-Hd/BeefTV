import { test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.TEAM_TEXT_BROWSER_ORIGIN;
const teamId = process.env.TEAM_TEXT_BROWSER_TEAM_ID;
const fixtureKey = process.env.TEAM_TEXT_BROWSER_FIXTURE_KEY;

test("团队文本通过真实后端确认积分并回填结果", { skip: !origin || !teamId || !fixtureKey, timeout: 140000 }, async () => {
    const target = new URL(origin);
    assert.equal(target.protocol, "http:");
    assert.equal(target.hostname, "127.0.0.1");
    assert.equal(target.username, "");
    assert.equal(target.password, "");
    const browser = await chromium.launch({ headless: true, args: ["--disable-background-networking", "--disable-component-update", "--no-first-run"] });
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, serviceWorkers: "block" });
    const page = await context.newPage();
    page.setDefaultTimeout(20000);
    const requests = [];
    const errors = [];
    const blocked = [];
    page.on("pageerror", error => errors.push(error.message));
    page.on("request", request => {
        const url = new URL(request.url());
        if (url.origin === origin && url.pathname.startsWith("/api/")) requests.push(`${request.method()} ${url.pathname}`);
    });
    await context.route("**/*", route => {
        const url = new URL(route.request().url());
        if (url.origin !== origin) {
            blocked.push(url.origin);
            return route.abort();
        }
        return route.continue();
    });
    const snapshot = async () => {
        const response = await page.request.get(`${origin}/__fixture__/snapshot`, { headers: { "X-Team-Text-Fixture": fixtureKey } });
        assert.equal(response.status(), 200);
        return response.json();
    };
    try {
        assert.deepEqual(await snapshot(), { calls: 0, charges: 0, balance: 100 });
        await page.goto(`${origin}/team`);
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill(teamId);
        await page.getByLabel("成员账号").fill("text-editor");
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        await page.locator(".team-member-balance").filter({ hasText: "100" }).waitFor();
        const catalogResponse = page.waitForResponse(response => new URL(response.url()).pathname === "/api/team/text-models");
        await page.getByRole("listitem").filter({ hasText: "团队文本浏览器" }).getByRole("button", { name: "打开", exact: true }).click();
        const catalog = await catalogResponse;
        assert.equal(catalog.status(), 200);
        const models = (await catalog.json()).data.models;
        assert.deepEqual(models.map(model => model.modelKey).sort(), ["fixture::text-choice", "fixture::text-default"]);
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        await frame.locator('[data-node-id="text-node"]').click();
        await frame.getByRole("textbox", { name: "文本提示词" }).waitFor();
        await frame.getByRole("button", { name: "text-default", exact: true }).click();
        const picker = frame.getByRole("listbox", { name: "选择模型" });
        await picker.getByRole("button", { name: "团队模型", exact: true }).click();
        await picker.getByRole("option", { name: "text-choice", exact: true }).click();
        await frame.getByRole("button", { name: "text-choice", exact: true }).waitFor();
        await frame.getByText("积分待报价", { exact: true }).first().waitFor();

        const firstQuote = page.waitForResponse(response => response.request().method() === "POST" && new URL(response.url()).pathname === "/api/team/text-generation/quote");
        await frame.getByRole("button", { name: "生成", exact: true }).click();
        const quoteResponse = await firstQuote;
        assert.equal(quoteResponse.status(), 200);
        const quote = (await quoteResponse.json()).data;
        assert.equal(quote.pricing.modelKey, "fixture::text-choice");
        assert.equal(quote.pricing.points, 7);
        assert.equal(quote.pricing.maxOutputTokens, 100);
        const confirmation = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
        await confirmation.getByText(/预计使用 7 积分/).waitFor();
        await confirmation.getByRole("button", { name: "取消", exact: true }).click();
        await confirmation.waitFor({ state: "hidden" });
        assert.deepEqual(await snapshot(), { calls: 0, charges: 0, balance: 100 });
        assert.equal(requests.filter(request => request === "POST /api/team/text-generation/submit").length, 0);

        await frame.getByRole("button", { name: "生成", exact: true }).click();
        await confirmation.getByText(/预计使用 7 积分/).waitFor();
        const submitted = page.waitForResponse(response => response.request().method() === "POST" && new URL(response.url()).pathname === "/api/team/text-generation/submit");
        await confirmation.getByRole("button", { name: "确认生成", exact: true }).click();
        const submitResponse = await submitted;
        assert.equal(submitResponse.status(), 200);
        const result = (await submitResponse.json()).data;
        assert.equal(result.charge.modelKey, "fixture::text-choice");
        assert.equal(result.charge.points, 7);
        assert.equal(result.replayed, false);
        await frame.getByText("这是隔离模型返回的文本。", { exact: true }).first().waitFor({ timeout: 45000 });
        await frame.getByRole("button", { name: "打开画布菜单" }).click();
        await frame.getByRole("menuitem", { name: "返回团队" }).click();
        await page.locator(".team-member-balance").filter({ hasText: "93" }).waitFor();
        assert.deepEqual(await snapshot(), { calls: 1, charges: 1, balance: 93 });
        assert.equal(requests.filter(request => request === "POST /api/team/text-generation/submit").length, 1);
        assert.doesNotMatch(await page.locator("body").innerText(), /[¥￥]|API 成本/);
        assert.deepEqual(errors, []);
        assert.deepEqual(blocked, []);
    } catch (error) {
        let frameText = "";
        if (await page.locator('iframe[title="团队画布"]').count()) {
            frameText = (await page.frameLocator('iframe[title="团队画布"]').locator("body").innerText()).slice(0, 2500);
        }
        console.error({ requests, errors, blocked, frame: frameText });
        throw error;
    } finally {
        await context.close();
        await browser.close();
    }
});
