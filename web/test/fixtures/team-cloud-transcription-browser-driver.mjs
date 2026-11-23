import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import path from "node:path";
import { chromium } from "playwright";
import { createServer } from "vite";

const backend = process.argv[2];
const cacheDir = process.argv[3];
assert.match(backend, /^http:\/\/127\.0\.0\.1:\d+$/);
assert.ok(cacheDir);
const fixtureModule = "\0transcription-local-state";
const dev = await createServer({
    configFile: false,
    envDir: false,
    envPrefix: "TRANSCRIPTION_FIXTURE_",
    root: process.cwd(),
    cacheDir,
    logLevel: "error",
    resolve: { alias: { "@": path.resolve("src") } },
    esbuild: { jsx: "automatic" },
    define: { "import.meta.env.VITE_CANVAS_BACKEND_URL": '"/api"', "import.meta.env.VITE_CANVAS_LOCAL_MODE": '"true"', "__APP_VERSION__": '"fixture"', "__BEEFTV_HEAVY_MEDIA_ENABLED__": "false" },
    optimizeDeps: { include: ["react", "react-dom/client", "antd", "zustand", "axios", "localforage"] },
    server: { host: "127.0.0.1", port: 0, proxy: { "/api": backend, "/__control": backend, "/__transcription_fixture": backend } },
    plugins: [{
        name: "isolated-cloud-transcription-fixture",
        enforce: "pre",
        resolveId(source, importer) {
            if ((source === "@/services/local-workspace-repository" || source.replaceAll("\\", "/").endsWith("/services/local-workspace-repository")) && importer?.replaceAll("\\", "/").endsWith("/services/team-canvas-transcription.ts")) return fixtureModule;
        },
        load(id) { if (id === fixtureModule) return "export const hasUnconfirmedCanvasEdits = () => false;"; },
        configureServer(server) {
            server.middlewares.use((request, response, next) => {
                const url = new URL(request.url || "/", "http://127.0.0.1");
                if (url.pathname === "/parent") {
                    response.setHeader("Content-Type", "text/html; charset=utf-8");
                    response.end('<!doctype html><meta charset="utf-8"><iframe title="团队画布" style="width:1200px;height:750px" src="/frame?editor=1"></iframe>');
                    return;
                }
                if (url.pathname === "/rates") {
                    response.setHeader("Content-Type", "text/html; charset=utf-8");
                    response.end('<!doctype html><meta charset="utf-8"><div id="root"></div><script type="module" src="/test/fixtures/team-transcription-rates-harness.tsx"></script>');
                    return;
                }
                if (url.pathname === "/frame") {
                    response.setHeader("Content-Type", "text/html; charset=utf-8");
                    response.end('<!doctype html><meta charset="utf-8"><div id="root"></div><script type="module" src="/test/fixtures/team-transcription-harness.tsx"></script>');
                    return;
                }
                next();
            });
        },
    }],
});
await dev.listen();
const address = dev.httpServer.address();
assert.ok(address && typeof address !== "string");
const origin = `http://127.0.0.1:${address.port}`;
const executablePath = ["C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe", "C:/Program Files/Google/Chrome/Application/chrome.exe"].find(existsSync);
const browser = await chromium.launch({ headless: true, executablePath });
const context = await browser.newContext({ viewport: { width: 1280, height: 800 } });
await context.route("**/*", route => new URL(route.request().url()).origin === origin ? route.continue() : route.abort());
const page = await context.newPage();
page.setDefaultTimeout(30_000);
const errors = [];
const unexpected = [];
let posts = 0;
page.on("pageerror", error => errors.push(error.message));
page.on("request", request => {
    const pathname = new URL(request.url()).pathname;
    if (pathname.startsWith("/api/") && !pathname.startsWith("/api/team/")) unexpected.push(pathname);
    if (pathname.endsWith("/cloud-transcriptions") && request.method() === "POST") posts++;
});
const control = async path => assert.equal((await page.request.post(origin + path)).status(), 204);
const state = async () => (await page.request.get(origin + "/__control/state")).json();
const waitSends = async count => {
    const deadline = Date.now() + 30_000;
    while ((await state()).sends < count) {
        if (Date.now() >= deadline) throw new Error(`fake cloud did not receive request ${count}`);
        await new Promise(resolve => setTimeout(resolve, 100));
    }
};
try {
    const baseline = (await state()).sends;
    await page.goto(origin + "/parent", { waitUntil: "domcontentloaded" });
    const frame = page.frameLocator('iframe[title="团队画布"]');
    const chooseCloud = async () => {
        await frame.getByRole("combobox", { name: "转写模型" }).click();
        await frame.getByText(/Fixture.*240.*积分\/分钟/).last().click();
    };
    await chooseCloud();
    let releaseQuote;
    let quoteStarted;
    const quoteReached = new Promise(resolve => { quoteStarted = resolve; });
    const quoteGate = new Promise(resolve => { releaseQuote = resolve; });
    let quoteContinued;
    const quoteFinished = new Promise(resolve => { quoteContinued = resolve; });
    const holdQuote = async route => { quoteStarted(); await quoteGate; await route.continue(); quoteContinued(); };
    await page.route("**/api/team/canvases/*/transcription-quotes", holdQuote);
    await frame.getByRole("button", { name: "核对云端积分" }).click();
    await quoteReached;
    await frame.getByRole("button", { name: "切换作用域再返回" }).click();
    releaseQuote();
    await quoteFinished;
    await page.unroute("**/api/team/canvases/*/transcription-quotes", holdQuote);
    await frame.getByRole("button", { name: "核对云端积分" }).waitFor({ state: "visible" });
    assert.equal(await frame.getByRole("button", { name: "确认并转写" }).count(), 0);
    assert.equal((await state()).sends, baseline);

    await frame.getByRole("button", { name: "核对云端积分" }).click();
    await frame.getByRole("button", { name: "确认并转写" }).waitFor();
    await frame.getByRole("button", { name: "修改画布" }).click();
    await frame.getByRole("button", { name: "确认并转写" }).click();
    await frame.getByRole("status").getByText(/画布或素材已变化/).waitFor();
    assert.equal(posts, 0);
    await frame.getByRole("button", { name: "恢复画布" }).click();

    await frame.getByRole("button", { name: "核对云端积分" }).click();
    await frame.getByRole("group", { name: "云端转写积分确认" }).getByText(/\d+ 积分/).waitFor();
    await frame.getByRole("button", { name: /^取\s*消$/ }).click();
    assert.equal((await state()).sends, baseline);
    await frame.getByRole("button", { name: "核对云端积分" }).click();
    await frame.getByRole("button", { name: "确认并转写" }).waitFor();
    let lost = false;
    const loseResponse = async route => {
        if (lost) return route.continue();
        lost = true;
        await route.fetch();
        await route.abort("failed");
    };
    await page.route("**/api/team/canvases/*/cloud-transcriptions", loseResponse);
    await frame.getByRole("button", { name: "确认并转写" }).click();
    await waitSends(baseline + 1);
    await frame.getByRole("button", { name: "继续核对转写" }).waitFor();
    await page.unroute("**/api/team/canvases/*/cloud-transcriptions", loseResponse);
    const afterLost = posts;
    await frame.getByRole("button", { name: "继续核对转写" }).click();
    await frame.getByTestId("entries").getByText(/测试/).waitFor();
    assert.equal(posts, afterLost);
    assert.equal((await state()).sends, baseline + 1);

    const runBlocked = async action => {
        await frame.getByRole("button", { name: "清空结果" }).click();
        await chooseCloud();
        await control("/__control/block");
        const target = (await state()).sends + 1;
        await frame.getByRole("button", { name: "重新转写字幕" }).click();
        await frame.getByRole("button", { name: "确认并转写" }).click();
        await waitSends(target);
        await frame.getByRole("button", { name: action }).click();
        await control("/__control/release");
        if (action === "切换成员") await frame.getByRole("button", { name: "恢复成员" }).click();
        await frame.getByTestId("running").getByText("false").waitFor();
        assert.equal(await frame.getByTestId("entries").textContent(), "[]");
        await frame.getByRole("button", { name: "关闭字幕" }).click();
        await frame.getByRole("button", { name: "打开字幕" }).click();
        await frame.getByRole("button", { name: "继续核对转写" }).click();
        await frame.getByTestId("entries").getByText(/测试/).waitFor();
        assert.equal((await state()).sends, target);
    };
    await runBlocked("切换作用域再返回");
    await runBlocked("同成员重登");
    await runBlocked("切换成员");

    await frame.getByRole("button", { name: "清空结果" }).click();
    await chooseCloud();
    await control("/__control/drop?on=1");
    const beforeUnknown = (await state()).sends;
    await frame.getByRole("button", { name: "重新转写字幕" }).click();
    await frame.getByRole("button", { name: "确认并转写" }).click();
    await waitSends(beforeUnknown + 1);
    await frame.getByRole("status").getByText(/尚未确认/).waitFor();
    await control("/__control/drop?on=0");
    const beforeRead = posts;
    await frame.getByRole("button", { name: "继续核对转写" }).click();
    await frame.getByRole("status").getByText(/尚未确认/).waitFor();
    assert.equal(posts, beforeRead);
    assert.equal((await state()).sends, beforeUnknown + 1);

    const viewer = await context.newPage();
    await viewer.goto(origin + "/frame?editor=1&role=viewer", { waitUntil: "domcontentloaded" });
    await viewer.getByText("当前成员没有字幕转写权限").waitFor();
    assert.equal(await viewer.getByRole("button", { name: "自动转写字幕" }).isDisabled(), true);
    await viewer.close();

    const missingContext = await browser.newContext({ viewport: { width: 1280, height: 800 } });
    await missingContext.route("**/*", route => new URL(route.request().url()).origin === origin ? route.continue() : route.abort());
    const missingPage = await missingContext.newPage();
    let missingPosts = 0;
    missingPage.on("request", request => { if (new URL(request.url()).pathname.endsWith("/cloud-transcriptions") && request.method() === "POST") missingPosts++; });
    await missingPage.goto(origin + "/parent", { waitUntil: "domcontentloaded" });
    const missingFrame = missingPage.frameLocator('iframe[title="团队画布"]');
    await missingFrame.getByRole("combobox", { name: "转写模型" }).click();
    await missingFrame.getByText(/Fixture.*240.*积分\/分钟/).last().click();
    await missingFrame.getByRole("button", { name: "核对云端积分" }).click();
    await missingPage.route("**/api/team/canvases/*/cloud-transcriptions", route => route.abort("failed"));
    await missingFrame.getByRole("button", { name: "确认并转写" }).click();
    await missingFrame.getByRole("button", { name: "继续核对转写" }).waitFor();
    const missingPostCount = missingPosts;
    await missingPage.reload({ waitUntil: "domcontentloaded" });
    await missingFrame.getByRole("button", { name: "继续核对转写" }).click();
    await missingFrame.getByRole("status").getByText(/尚未确认.*未再次提交/).waitFor();
    assert.equal(missingPosts, missingPostCount);
    await missingContext.close();

    const ownerPage = await context.newPage();
    let refreshes = 0;
    let rates = { revision: 0, items: [] };
    await ownerPage.route("**/api/settings/**", async route => {
        const request = route.request();
        const pathname = new URL(request.url()).pathname;
        if (pathname === "/api/settings/transcription-models/refresh") {
            refreshes++;
            return route.fulfill({ json: { code: 0, data: { models: [{ id: "fixture-whisper", displayName: "Fixture" }] }, msg: "ok" } });
        }
        if (pathname === "/api/settings/transcription-point-rates") {
            if (request.method() === "PUT") {
                const body = request.postDataJSON();
                if (body.revision !== rates.revision) return route.fulfill({ status: 409, json: { code: 409, msg: "定价版本已变化" } });
                rates = { revision: rates.revision + 1, items: body.items };
            }
            return route.fulfill({ json: { code: 0, data: rates, msg: "ok" } });
        }
        return route.fulfill({ status: 404, json: { code: 404, msg: "fixture route missing" } });
    });
    await ownerPage.goto(origin + "/rates", { waitUntil: "domcontentloaded" });
    await ownerPage.getByText("尚未设置字幕转写积分定价。").waitFor();
    assert.equal(refreshes, 0);
    await ownerPage.getByRole("button", { name: "读取云端转写模型" }).click();
    assert.equal(refreshes, 1);
    await ownerPage.getByRole("button", { name: "添加转写定价" }).click();
    await ownerPage.getByRole("combobox", { name: "第 1 条转写模型" }).click();
    await ownerPage.getByText("Fixture", { exact: true }).last().click();
    await ownerPage.getByRole("spinbutton", { name: "第 1 条转写积分" }).fill("120");
    await ownerPage.getByRole("button", { name: "保存转写定价" }).click();
    await ownerPage.getByText("字幕积分定价已保存").waitFor();
    assert.deepEqual(rates, { revision: 1, items: [{ modelId: "fixture-whisper", pointsPerMinute: 120 }] });
    rates = { ...rates, revision: 2 };
    await ownerPage.getByRole("spinbutton", { name: "第 1 条转写积分" }).fill("121");
    await ownerPage.getByRole("button", { name: "保存转写定价" }).click();
    await ownerPage.getByText(/定价版本已变化，当前草稿已保留/).waitFor();
    assert.equal(await ownerPage.getByRole("spinbutton", { name: "第 1 条转写积分" }).inputValue(), "121");
    assert.equal(refreshes, 1);
    await ownerPage.close();
    assert.deepEqual(errors, []);
    assert.deepEqual(unexpected, []);
} catch (error) {
    const child = page.frames().find(item => item.url().includes("/frame"));
    console.error({ errors, unexpected, state: await state(), body: await child?.locator("body").innerText().catch(() => "unavailable") });
    throw error;
} finally {
    await context.close();
    await browser.close();
    await dev.close();
}
