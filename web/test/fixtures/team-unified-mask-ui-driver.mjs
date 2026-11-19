import assert from "node:assert/strict";
import { chromium } from "playwright";

const [vite, backend, teamId] = process.argv.slice(2);
for (const value of [vite, backend]) {
    const address = new URL(value);
    assert.equal(address.protocol, "http:");
    assert.equal(address.hostname, "127.0.0.1");
}
const browser = await chromium.launch({ headless: true });
const errors = [], submissions = [], quoteResponses = [], failures = [];

async function open(title) {
    const context = await browser.newContext({ viewport: { width: 1440, height: 960 }, serviceWorkers: "block" });
    const page = await context.newPage();
    page.setDefaultTimeout(30000);
    page.on("pageerror", error => errors.push(error.message));
    await context.route("**/*", async route => {
        const request = route.request(), url = new URL(request.url());
        if (url.origin !== vite) return route.abort();
        if (!url.pathname.startsWith("/api/")) return route.continue();
        if (!url.pathname.startsWith("/api/team/")) {
            errors.push(`unexpected personal request ${url.pathname}`);
            return route.abort();
        }
        if (url.pathname === "/api/team/generation/submit" && request.method() === "POST") submissions.push(request.postDataJSON());
        const response = await route.fetch({ url: `${backend}${url.pathname}${url.search}` });
        if (response.status() >= 400) failures.push(`${request.method()} ${url.pathname} ${response.status()} ${await response.text()}`);
        if (url.pathname === "/api/team/generation/quote" && request.method() === "POST") quoteResponses.push((await response.json()).data);
        return route.fulfill({ response });
    });
    await page.goto(`${vite}/team.html`, { waitUntil: "domcontentloaded", timeout: 60000 });
    await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
    await page.getByLabel("团队编号").fill(teamId);
    await page.getByLabel("成员账号").fill("editor");
    await page.getByLabel("密码").fill("fixture-password");
    await page.getByRole("button", { name: /^登\s*录$/ }).click();
    await page.getByRole("listitem").filter({ hasText: title }).getByRole("button", { name: "打开", exact: true }).click();
    const frame = page.frameLocator('iframe[title="团队画布"]');
    await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
    return { context, page, frame };
}

async function prepareMask(page, frame) {
    const source = frame.locator('[data-node-id="source"]');
    await source.waitFor();
    await source.click();
    await frame.getByRole("button", { name: "局部重绘", exact: true }).click();
    const mask = frame.getByLabel("局部重绘蒙版");
    const bounds = await mask.boundingBox();
    assert.ok(bounds);
    await page.mouse.move(bounds.x + bounds.width / 2, bounds.y + bounds.height / 2);
    await page.mouse.down();
    await page.mouse.up();
    await frame.getByLabel("局部重绘要求").fill("替换选中区域");
    await frame.getByRole("button", { name: "AI 修改", exact: true }).click();
    const dialog = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
    try {
        await dialog.getByText(/预计使用 16 积分/).waitFor();
    } catch (error) {
        throw new Error(`${error}\ncanvas: ${await frame.locator("body").innerText()}\nfailures: ${JSON.stringify(failures)}\nquotes: ${JSON.stringify(quoteResponses)}\npage errors: ${JSON.stringify(errors)}`);
    }
    return dialog;
}

try {
    const cancelled = await open("蒙版取消画布");
    const cancelDialog = await prepareMask(cancelled.page, cancelled.frame);
    assert.equal(quoteResponses.at(-1).pricing.hasMask, true);
    assert.equal(quoteResponses.at(-1).pricing.points, 16);
    await cancelDialog.getByRole("button", { name: /^取\s*消$/ }).click();
    await cancelDialog.waitFor({ state: "hidden" });
    assert.equal(submissions.length, 0);
    await cancelled.context.close();

    const accepted = await open("蒙版确认画布");
    const confirmDialog = await prepareMask(accepted.page, accepted.frame);
    const quote = quoteResponses.at(-1);
    assert.equal(quote.pricing.hasMask, true);
    assert.equal(quote.pricing.points, 16);
    assert.equal(quote.referenceNodeIds[0], "source");
    assert.ok(quote.maskNodeId);
    const settled = accepted.page.waitForResponse(async response => {
        const path = new URL(response.url()).pathname;
        if (!path.startsWith("/api/team/generation/task/") || response.request().method() !== "GET" || !response.ok()) return false;
        try {
            const result = (await response.json()).data;
            return result?.charge?.status === "settled" && result.taskStatus === "succeeded" && result.outcome?.phase === "ready";
        } catch { return false; }
    }, { timeout: 60000 });
    await confirmDialog.getByRole("button", { name: "确认生成", exact: true }).click();
    await settled;
    assert.equal(submissions.length, 1);
    assert.equal(submissions[0].nodeId, quote.nodeId);
    assert.deepEqual(errors, []);
    await accepted.context.close();
    console.log("unified mask canvas passed");
} finally {
    await browser.close();
}
