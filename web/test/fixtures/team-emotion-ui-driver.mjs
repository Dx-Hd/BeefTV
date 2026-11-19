import assert from "node:assert/strict";
import { chromium } from "playwright";

const [vite, backend, teamId] = process.argv.slice(2);
for (const value of [vite, backend]) {
    const url = new URL(value);
    assert.equal(url.protocol, "http:");
    assert.equal(url.hostname, "127.0.0.1");
}
const browser = await chromium.launch({ headless: true });
const errors = [], submissions = [], quotes = [], failures = [], statuses = [];
async function open(title, failSource = false) {
    let blockSource = false;
    const context = await browser.newContext({ viewport: { width: 1440, height: 960 }, serviceWorkers: "block" });
    const page = await context.newPage();
    page.setDefaultTimeout(30000);
    page.on("pageerror", error => errors.push(error.message));
    await context.route("**/*", async route => {
        const request = route.request(), url = new URL(request.url());
        if (url.origin !== vite) return route.abort();
        if (!url.pathname.startsWith("/api/")) return route.continue();
        if (!url.pathname.startsWith("/api/team/")) { errors.push(`unexpected personal request ${url.pathname}`); return route.abort(); }
        if (blockSource && url.pathname === "/api/team/resources/source/file") return route.fulfill({ status: 503, body: "synthetic resource failure" });
        if (url.pathname === "/api/team/generation/submit" && request.method() === "POST") submissions.push(request.postDataJSON());
        const response = await route.fetch({ url: `${backend}${url.pathname}${url.search}` });
        if (response.status() >= 400) failures.push(`${request.method()} ${url.pathname} ${response.status()} ${await response.text()}`);
        if (url.pathname === "/api/team/generation/quote" && request.method() === "POST") quotes.push((await response.json()).data);
        if (url.pathname.startsWith("/api/team/generation/task/") && request.method() === "GET") {
            try { const value = (await response.json()).data; statuses.push({ charge: value?.charge?.status, task: value?.taskStatus, phase: value?.outcome?.phase, error: value?.errorDetails }); } catch { /* response can be non-JSON on failure */ }
        }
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
    return { context, page, frame, blockSource: failSource ? () => { blockSource = true; } : undefined, unblockSource: () => { blockSource = false; } };
}
async function prepare(current) {
    try {
        const source = current.frame.locator('[data-node-id="source"]');
        await source.waitFor();
        await source.click();
        await current.frame.getByRole("button", { name: "人像调整", exact: true }).click();
        if (current.blockSource) {
            current.blockSource();
            await source.evaluate(async () => { const cache = await import("/src/services/resource-blob-cache.ts"); cache.clearTeamResourceCache(); });
        }
        await current.frame.getByText("表情调整", { exact: true }).click();
        if (current.blockSource) {
            await current.frame.getByText("图片读取失败", { exact: true }).waitFor();
            current.unblockSource();
            await current.frame.locator("section").filter({ hasText: "图片读取失败" }).getByRole("button", { name: "重新读取", exact: true }).click();
        }
        await current.frame.getByRole("button", { name: "手动框选", exact: true }).click();
        const overlay = current.frame.locator("div.cursor-crosshair.touch-none[data-canvas-no-zoom]");
        const bounds = await overlay.boundingBox();
        assert.ok(bounds);
        await current.page.mouse.move(bounds.x + bounds.width * .35, bounds.y + bounds.height * .35);
        await current.page.mouse.down();
        await current.page.mouse.move(bounds.x + bounds.width * .65, bounds.y + bounds.height * .65, { steps: 8 });
        await current.page.mouse.up();
        await current.frame.getByRole("button", { name: "生成", exact: true }).click();
        const dialog = current.frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
        await dialog.getByText(/预计使用 (15|16) 积分/).waitFor();
        assert.match(quotes.at(-1).emotionSourceSha256, /^[a-f0-9]{64}$/);
        assert.equal(quotes.at(-1).referenceNodeIds.length, 2);
        return dialog;
    } catch (error) {
        throw new Error(`${error}\ncanvas: ${await current.frame.locator("body").innerText()}\nfailures: ${JSON.stringify(failures)}\nquotes: ${JSON.stringify(quotes)}\npage errors: ${JSON.stringify(errors)}`);
    }
}
try {
    const cancelled = await open("表情取消画布", true);
    const cancelDialog = await prepare(cancelled);
    await cancelDialog.getByRole("button", { name: /^取\s*消$/ }).click();
    await cancelDialog.waitFor({ state: "hidden" });
    assert.equal(submissions.length, 0);
    await cancelled.context.close();
    const accepted = await open("表情确认画布");
    const confirmDialog = await prepare(accepted);
    const priced = quotes.at(-1);
    const settled = accepted.page.waitForResponse(async response => {
        const path = new URL(response.url()).pathname;
        if (!path.startsWith("/api/team/generation/task/") || response.request().method() !== "GET" || !response.ok()) return false;
        try { const value = (await response.json()).data; return value?.charge?.status === "settled" && value.taskStatus === "succeeded" && value.outcome?.phase === "ready"; } catch { return false; }
    }, { timeout: 60000 });
    await confirmDialog.getByRole("button", { name: "确认生成", exact: true }).click();
    try { await settled; } catch (error) {
        throw new Error(`${error}\ncanvas: ${await accepted.frame.locator("body").innerText()}\nfailures: ${JSON.stringify(failures)}\nsubmissions: ${JSON.stringify(submissions)}\nstatuses: ${JSON.stringify(statuses)}\npage errors: ${JSON.stringify(errors)}`);
    }
    assert.equal(submissions.length, 1);
    assert.equal(submissions[0].nodeId, priced.nodeId);
    assert.equal(submissions[0].emotionSourceSha256, priced.emotionSourceSha256);
    const outputSelector = `[data-node-id="${priced.nodeId}"] img`;
    await accepted.frame.locator(outputSelector).first().waitFor({ timeout: 30000 });
    const reloaded = accepted.page.waitForEvent("framenavigated", frame => frame.parentFrame() !== null && new URL(frame.url()).pathname === "/team.html");
    await accepted.frame.locator("[data-canvas-editor]").evaluate(() => window.location.reload());
    await reloaded;
    await accepted.frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
    const restoredImage = accepted.frame.locator(outputSelector).first();
    await restoredImage.waitFor({ timeout: 30000 });
    await restoredImage.evaluate(image => new Promise((resolve, reject) => {
        if (image.complete) return image.naturalWidth > 0 ? resolve() : reject(new Error("restored emotion image failed to load"));
        image.addEventListener("load", () => resolve(), { once: true });
        image.addEventListener("error", () => reject(new Error("restored emotion image failed to load")), { once: true });
    }));
    assert.deepEqual(errors, []);
    await accepted.context.close();
    console.log("team emotion canvas passed");
} finally { await browser.close(); }
