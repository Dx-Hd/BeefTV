import { test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.TEAM_UNIFIED_FIXTURE_URL;

test("个人分镜确认和请求接管保持原行为", { skip: !origin, timeout: 90_000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1200, height: 900 } });
    const page = await context.newPage();
    const requests = [], errors = [];
    page.on("pageerror", (error) => errors.push(error.message));
    await context.route("**/*", async (route) => {
        const request = route.request(), url = new URL(request.url());
        if (url.origin !== origin) return route.abort();
        if (url.pathname === "/fixture-personal-storyboard") return route.fulfill({ contentType: "text/html", body: '<!doctype html><html><body><div id="root"></div><script type="module">import RefreshRuntime from "/@react-refresh"; RefreshRuntime.injectIntoGlobalHook(window); window.$RefreshReg$ = () => {}; window.$RefreshSig$ = () => type => type; window.__vite_plugin_react_preamble_installed__ = true; await import("/test/fixtures/canvas-storyboard-live-request-harness.tsx");</script></body></html>' });
        if (!url.pathname.startsWith("/api/")) return route.continue();
        requests.push(`${request.method()} ${url.pathname}`);
        if (request.method() === "POST" && (url.pathname === "/api/tasks" || url.pathname.startsWith("/api/creation-runs"))) return route.fulfill({ status: 500, json: { code: 500, msg: "测试服务不接受提交" } });
        return route.fulfill({ json: { code: 0, data: [] } });
    });
    try {
        await page.goto(`${origin}/fixture-personal-storyboard`);
        await page.waitForFunction(() => Boolean(window.storyboardHarness));
        await page.evaluate(() => window.storyboardHarness.generate());
        await page.getByRole("dialog").waitFor();
        await page.waitForFunction(() => window.storyboardHarness.snapshot().nodes.find((node) => node.id === "script")?.metadata?.taskStage === "正在创建任务");
        await page.evaluate(() => window.storyboardHarness.takeOver());
        await page.getByRole("dialog").getByRole("button", { name: "确认生成", exact: true }).click();
        await page.waitForFunction(() => window.storyboardHarness.snapshot().settled !== "pending");
        const result = await page.evaluate(() => window.storyboardHarness.snapshot());
        assert.equal(result.nodes.find((node) => node.id === "script").metadata.taskStage, "接管");
        assert.equal(requests.some((item) => item.startsWith("POST ")), false);
        assert.equal(requests.some((item) => item.includes("/api/team/")), false);
        assert.deepEqual(errors, []);
    } finally { await context.close(); await browser.close(); }
});
