import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { chromium } from "playwright";

const origin = process.argv[2];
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
    await page.goto(origin, { waitUntil: "domcontentloaded" });
    await page.getByRole("button", { name: "打开工作流" }).click();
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
    assert.deepEqual(errors, []);
} catch (error) {
    if (page) console.error({ errors, content: await page.locator("body").innerText() });
    throw error;
} finally {
    await browser.close();
}
