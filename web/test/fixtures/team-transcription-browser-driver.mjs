import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { chromium } from "playwright";

const origin = process.argv[2];
assert.match(origin, /^http:\/\/127\.0\.0\.1:\d+$/);
const executablePath = ["C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe", "C:/Program Files/Google/Chrome/Application/chrome.exe"].find(existsSync);
const browser = await chromium.launch({ headless: true, executablePath });
const context = await browser.newContext({ viewport: { width: 1280, height: 800 } });
await context.route("**/*", route => new URL(route.request().url()).origin === origin ? route.continue() : route.abort());
const page = await context.newPage();
page.setDefaultTimeout(20_000);
const unexpected = [];
const errors = [];
page.on("request", request => {
    const path = new URL(request.url()).pathname;
    if (path.startsWith("/api/") && !path.startsWith("/api/team/")) unexpected.push(path);
});
page.on("pageerror", error => errors.push(error.message));
const control = async (path) => {
    const response = await page.request.post(origin + path);
    assert.equal(response.status(), 204);
};
const state = async () => (await page.request.get(origin + "/__control/state")).json();
const waitState = async (field, count) => {
    const deadline = Date.now() + 30_000;
    while ((await state())[field] < count) {
        if (Date.now() >= deadline) throw new Error(`fixture ${field} did not reach ${count}`);
        await new Promise(resolve => setTimeout(resolve, 100));
    }
};
const waitCalls = count => waitState("calls", count);
const waitSucceeded = count => waitState("succeeded", count);
try {
    await page.goto(origin + "/parent", { waitUntil: "domcontentloaded" });
    const frame = page.frameLocator('iframe[title="团队画布"]');
    await frame.getByRole("button", { name: "自动转写字幕" }).waitFor();
    assert.equal(await frame.getByRole("button", { name: "刷新转写模型" }).count(), 0);
    assert.equal(await frame.getByText("本地 whisper.cpp").count() > 0, true);

    await control("/__control/config?off=1");
    await frame.getByRole("button", { name: "自动转写字幕" }).click();
    await frame.getByRole("status").getByText(/未配置本地转写服务/).waitFor();
    assert.equal((await state()).tasks, 0);
    await control("/__control/config");

    let dropped = false;
    const loseResponse = async (route) => {
        if (route.request().method() !== "POST" || dropped) return route.continue();
        dropped = true;
        await route.fetch();
        await route.abort("failed");
    };
    await page.route("**/api/team/canvases/*/transcriptions", loseResponse);
    await frame.getByRole("button", { name: "自动转写字幕" }).click();
    await waitCalls(1);
    await frame.getByRole("button", { name: "继续核对转写" }).waitFor();
    await page.unroute("**/api/team/canvases/*/transcriptions", loseResponse);
    await frame.getByRole("button", { name: "关闭字幕" }).click();
    await control("/__control/release");
    await frame.getByRole("button", { name: "打开字幕" }).click();
    await frame.getByRole("button", { name: "继续核对转写" }).click();
    await frame.getByTestId("entries").getByText(/测试字幕/).waitFor();
    await frame.getByRole("button", { name: "恢复上次转写" }).waitFor();
    await frame.getByRole("button", { name: "关闭字幕" }).click();
    await frame.getByRole("button", { name: "清空结果" }).click();
    await frame.getByRole("button", { name: "打开字幕" }).click();
    await frame.getByRole("button", { name: "恢复上次转写" }).click();
    await frame.getByTestId("entries").getByText(/测试字幕/).waitFor();
    assert.equal((await state()).tasks, 1);
    assert.equal((await state()).calls, 1);
    await control("/__control/config?off=1");
    await frame.getByRole("button", { name: "重新转写字幕" }).click();
    await frame.getByRole("status").getByText(/未配置本地转写服务/).waitFor();
    await frame.getByRole("button", { name: "恢复上次转写" }).waitFor();
    await frame.getByRole("button", { name: "清空结果" }).click();
    await frame.getByRole("button", { name: "恢复上次转写" }).click();
    await frame.getByTestId("entries").getByText(/测试字幕/).waitFor();
    await control("/__control/config");

    await frame.getByRole("button", { name: "清空结果" }).click();
    await frame.getByRole("button", { name: "重新转写字幕" }).click();
    await waitCalls(2);
    await frame.getByRole("button", { name: "切换成员" }).click();
    await control("/__control/release");
    await waitSucceeded(2);
    assert.equal(await frame.getByTestId("entries").textContent(), "[]");
    await frame.getByRole("button", { name: "恢复成员" }).click();
    await frame.getByRole("button", { name: "继续核对转写" }).click();
    await frame.getByTestId("entries").getByText(/测试字幕/).waitFor();
    assert.equal((await state()).tasks, 2);

    await frame.getByRole("button", { name: "清空结果" }).click();
    await frame.getByRole("button", { name: "重新转写字幕" }).click();
    await waitCalls(3);
    await frame.getByRole("button", { name: "修改画布" }).click();
    await control("/__control/release");
    await frame.getByRole("status").getByText(/画布或素材已变化/).waitFor();
    assert.equal(await frame.getByTestId("entries").textContent(), "[]");

    const viewerPage = await context.newPage();
    await viewerPage.goto(origin + "/frame?editor=1&role=viewer", { waitUntil: "domcontentloaded" });
    await viewerPage.getByText("当前成员没有字幕转写权限").waitFor();
    assert.equal(await viewerPage.getByRole("button", { name: "自动转写字幕" }).isDisabled(), true);
    await viewerPage.close();
    assert.deepEqual(unexpected, []);
    assert.deepEqual(errors, []);

    const dialogContext = await browser.newContext({ viewport: { width: 1280, height: 800 } });
    await dialogContext.route("**/*", route => new URL(route.request().url()).origin === origin ? route.continue() : route.abort());
    const dialogPage = await dialogContext.newPage();
    await dialogPage.goto(origin + "/parent?dialog=1", { waitUntil: "domcontentloaded" });
    const dialogFrame = dialogPage.frameLocator('iframe[title="团队画布"]');
    await dialogFrame.getByRole("button", { name: "自动转写字幕" }).click();
    await waitCalls(4);
    await control("/__control/release");
    await dialogFrame.getByPlaceholder("字幕文本").waitFor();
    assert.equal(await dialogFrame.getByPlaceholder("字幕文本").inputValue(), "测试字幕");
    await dialogFrame.getByRole("button", { name: /^保\s*存$/ }).click();
    await dialogFrame.getByTestId("entries").getByText(/测试字幕/).waitFor();
    await dialogContext.close();

    const foreignPage = await context.newPage();
    await foreignPage.goto(origin + "/frame?role=foreign", { waitUntil: "domcontentloaded" });
    await foreignPage.getByRole("button", { name: "自动转写字幕" }).click();
    await foreignPage.getByRole("status").getByText(/团队画布、成员权限或素材已变化/).waitFor();
    assert.equal(await foreignPage.getByTestId("entries").textContent(), "[]");
    await foreignPage.close();

    const revokedPage = await context.newPage();
    await revokedPage.goto(origin + "/frame?role=other", { waitUntil: "domcontentloaded" });
    await revokedPage.getByRole("button", { name: "自动转写字幕" }).click();
    await waitCalls(5);
    await control("/__control/revoke-other");
    await control("/__control/release");
    await revokedPage.getByRole("status").getByText(/登录信息无效或账号已停用/).waitFor();
    assert.equal(await revokedPage.getByTestId("entries").textContent(), "[]");
    await revokedPage.close();

    const personalPage = await context.newPage();
    await personalPage.goto(origin + "/frame?role=personal", { waitUntil: "domcontentloaded" });
    await personalPage.getByRole("button", { name: "刷新转写模型" }).click();
    await personalPage.getByRole("button", { name: "自动转写字幕" }).click();
    await personalPage.getByTestId("entries").getByText(/个人字幕/).waitFor();
    await personalPage.close();
} catch (error) {
    console.error({ errors, unexpected, state: await state(), body: await page.locator("body").innerText() });
    throw error;
} finally {
    await context.close();
    await browser.close();
}
