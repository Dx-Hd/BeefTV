import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { chromium } from "playwright";

const origin = process.argv[2];
const scope = process.argv[3];
assert.match(origin, /^http:\/\/127\.0\.0\.1:\d+\/$/);
const executablePath = [process.env.CHROME_PATH, "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe", "C:/Program Files/Google/Chrome/Application/chrome.exe", "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"].find(path => path && existsSync(path));
const browser = await chromium.launch({ headless: true, executablePath, timeout: 20_000 });
let page;
const errors = [];
try {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    await context.route("**/*", route => new URL(route.request().url()).origin === new URL(origin).origin ? route.continue() : route.abort());
    page = await context.newPage();
    page.setDefaultTimeout(15_000);
    page.on("pageerror", error => errors.push(error.message));
    await page.goto(scope ? `${origin}?scope=${scope}` : origin, { waitUntil: "domcontentloaded" });
    await page.getByRole("button", { name: "打开工作流" }).click();
    if (scope) {
        const more = page.getByRole("button", { name: "加载更多工作流" });
        const items = page.getByRole("article");
        if (scope === "team") {
            await more.click();
            await page.getByRole("article", { name: "模板500（新版）", exact: true }).waitFor();
        }
        for (const expected of [200, 300, 400, 500, 501]) {
            if (expected === 200) await more.dblclick();
            else await more.click();
            await items.nth(expected - 1).waitFor({ state: "attached" });
            assert.equal(await items.count(), expected);
        }
        assert.equal(await more.count(), 0);
        const names = await items.evaluateAll(rows => rows.map(row => row.getAttribute("aria-label")));
        assert.deepEqual(names, Array.from({ length: 501 }, (_, i) => `模板${500 - i}${!i && scope === "team" ? "（新版）" : ""}`));
        await page.getByRole("button", { name: "编辑工作流：模板0", exact: true }).click();
        const editor = page.getByRole("region", { name: "工作流设定" });
        assert.equal(await editor.getByRole("textbox", { name: "编辑工作流名称" }).inputValue(), "模板0");
        await editor.getByRole("button", { name: "关闭工作流设定" }).click();
        await page.getByRole("button", { name: "添加模板0到画布", exact: true }).click();
        await page.getByText(`${scope}-0`, { exact: true }).waitFor();
        await page.getByRole("button", { name: "打开工作流" }).click();
        const beforeSwitch = page.waitForRequest(request => new URL(request.url()).searchParams.has("cursor"));
        await more.click();
        const previous = await beforeSwitch;
        const cancelled = page.waitForEvent("requestfailed", request => request === previous);
        const deferred = Promise.withResolvers();
        await page.route(url => url.origin === new URL(origin).origin && url.pathname.endsWith("/canvas-workflows"), async route => {
            await deferred.promise;
            await route.continue();
        }, { times: 1 });
        await page.getByRole("button", { name: "切换工作区" }).evaluate(button => button.click());
        await cancelled;
        try {
            await items.first().waitFor({ state: "detached", timeout: 3000 });
        } finally {
            deferred.resolve();
        }
        await page.getByRole("article", { name: "新工作区模板" }).waitFor();
        assert.equal(await items.count(), 1);
        assert.equal(await more.count(), 0);
    } else {
        await page.getByRole("button", { name: "新建工作流" }).click();
        const editor = page.getByRole("region", { name: "工作流设定" });
        await editor.getByRole("textbox", { name: "编辑工作流名称" }).fill("合成工作流");
        await editor.getByRole("button", { name: "添加图片生成节点" }).click();
        await editor.getByRole("checkbox", { name: "作为工作流输出" }).check();
        await editor.getByRole("button", { name: "保存", exact: true }).click();
        await page.getByRole("button", { name: "编辑工作流：合成工作流" }).waitFor();
        await page.getByRole("button", { name: "编辑工作流：合成工作流" }).click();
        await editor.getByRole("textbox", { name: "编辑工作流名称" }).fill("已更新工作流");
        await editor.getByRole("button", { name: "保存", exact: true }).click();
        await page.getByRole("button", { name: "工作流操作：已更新工作流" }).click();
        await page.getByRole("menuitem", { name: "删除" }).click();
        await page.getByRole("button", { name: /^删\s*除$/ }).click();
        await page.getByText("暂无工作流").waitFor();
    }
    assert.deepEqual(errors, []);
} catch (error) {
    if (page) console.error({ errors, content: await page.locator("body").innerText() });
    throw error;
} finally {
    await browser.close();
}
