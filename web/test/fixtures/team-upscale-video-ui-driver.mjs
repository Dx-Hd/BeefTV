import assert from "node:assert/strict";
import { chromium } from "playwright";

const [vite, backend, teamId] = process.argv.slice(2);
for (const value of [vite, backend]) {
    const address = new URL(value);
    assert.equal(address.protocol, "http:");
    assert.equal(address.hostname, "127.0.0.1");
}
const browser = await chromium.launch({ headless: true });
const context = await browser.newContext({ viewport: { width: 1440, height: 960 }, serviceWorkers: "block" });
const page = await context.newPage();
const errors = [], submissions = [], quotes = [], failures = [];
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
    if (url.pathname === "/api/team/upscale/submit" && request.method() === "POST") submissions.push(request.postDataJSON());
    const response = await route.fetch({ url: `${backend}${url.pathname}${url.search}` });
    if (response.status() >= 400) failures.push(`${request.method()} ${url.pathname} ${response.status()} ${await response.text()}`);
    if (url.pathname === "/api/team/upscale/quote" && request.method() === "POST") quotes.push((await response.json()).data);
    return route.fulfill({ response });
});
try {
    await page.goto(`${vite}/team.html`, { waitUntil: "domcontentloaded", timeout: 60000 });
    await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
    await page.getByLabel("团队编号").fill(teamId);
    await page.getByLabel("成员账号").fill("upscale-editor");
    await page.getByLabel("密码").fill("synthetic-password");
    await page.getByRole("button", { name: /^登\s*录$/ }).click();
    await page.getByRole("listitem").filter({ hasText: "视频超分画布" }).getByRole("button", { name: "打开", exact: true }).click();
    const frame = page.frameLocator('iframe[title="团队画布"]');
    await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
    const processor = frame.locator('[data-node-id="processor"]');
    await processor.getByText("测试视频").waitFor();
    await processor.click({ position: { x: 250, y: 20 } });
    await processor.getByLabel("团队视频超分模式").waitFor();
    const start = processor.getByRole("button", { name: "超分", exact: true });
    await start.click();
    const confirmation = frame.getByRole("dialog").filter({ hasText: "确认团队超分" });
    await confirmation.getByText("视频时长 1 秒，本次超分预计使用 8 积分。").waitFor();
    assert.equal(quotes.at(-1).pricing.mediaType, "video");
    assert.equal(quotes.at(-1).pricing.durationMs, 1000);
    const cleanup = page.waitForResponse(response => response.request().method() === "PUT" && new URL(response.url()).pathname === "/api/team/canvases/video-browser" && response.request().postDataJSON().document.nodes.length === 2);
    await confirmation.getByRole("button", { name: "取消", exact: true }).click();
    await cleanup;
    assert.equal(submissions.length, 0);
    await start.click();
    await confirmation.getByText("视频时长 1 秒，本次超分预计使用 8 积分。").waitFor();
    const response = page.waitForResponse(response => response.request().method() === "POST" && new URL(response.url()).pathname === "/api/team/upscale/submit");
    const settled = page.waitForResponse(async response => {
        if (response.request().method() !== "GET" || !new URL(response.url()).pathname.startsWith("/api/team/upscale/task/") || !response.ok()) return false;
        try { const state = (await response.json()).data; return state?.charge?.status === "settled" && state?.outcome?.phase === "ready"; }
        catch { return false; }
    }, { timeout: 90000 });
    await confirmation.getByRole("button", { name: "确认超分", exact: true }).click();
    assert.ok((await response).ok());
    await frame.getByRole("dialog").filter({ hasText: "团队超分已提交" }).getByText("请在画布中查看任务状态和结果。").waitFor();
    await settled;
    assert.equal(submissions.length, 1);
    assert.equal(submissions[0].sourceNodeId, "source-node");
    assert.deepEqual(errors, []);
    console.log("team video upscale browser passed");
} catch (error) {
    throw new Error(`${error}\nfailures: ${JSON.stringify(failures)}\nquotes: ${JSON.stringify(quotes)}\npage errors: ${JSON.stringify(errors)}`);
} finally {
    await context.close();
    await browser.close();
}
