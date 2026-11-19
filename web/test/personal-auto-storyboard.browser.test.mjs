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

const liveOrigin = process.env.PERSONAL_STORYBOARD_ORIGIN;

test("个人画布通过临时 SQLite 和合成模型自动生成并保存分镜", { skip: !liveOrigin, timeout: 110_000 }, async () => {
    assert.match(liveOrigin, /^http:\/\/127\.0\.0\.1:\d+$/);
    const browser = await chromium.launch({ headless: true, executablePath: process.env.PERSONAL_BROWSER || undefined,
        args: ["--disable-background-networking", "--proxy-server=http://127.0.0.1:1"] });
    const launchToken = process.env.PERSONAL_STORYBOARD_LAUNCH_TOKEN;
    const newContext = async () => {
        const context = await browser.newContext({ viewport: { width: 1440, height: 960 }, serviceWorkers: "block" });
        await context.addInitScript(config => {
            window.go = { main: { DesktopApp: { RuntimeConfig: async () => config } } };
        }, { baseURL: `${liveOrigin}/api`, launchToken, uiBootstrapToken: process.env.PERSONAL_STORYBOARD_UI_TOKEN });
        await context.route("**/*", route => {
            const url = new URL(route.request().url());
            return url.origin === liveOrigin && !["/api/plugins/updates", "/api/diagnostics/environment"].includes(url.pathname) ? route.continue() : route.abort();
        });
        return context;
    };
    const context = await newContext();
    const page = await context.newPage();
    page.setDefaultTimeout(12_000);
    const errors = [], calls = [], textStreams = [];
    await page.route(`${liveOrigin}/api/tasks/*/text-events*`, route => {
        textStreams.push(new URL(route.request().url()).pathname);
        return textStreams.length === 1 ? route.abort("connectionreset") : route.fallback();
    });
    page.on("pageerror", error => errors.push(error.message));
    page.on("response", response => {
        const path = new URL(response.url()).pathname;
        if (path.startsWith("/api/")) calls.push(`${response.request().method()} ${path} ${response.status()}`);
    });
    const api = async (path, options) => {
        const response = await context.request.fetch(liveOrigin + path, { ...options, maxRedirects: 0, headers: { "X-Desktop-Token": launchToken } });
        const body = await response.json();
        assert.ok(response.ok() && body.code === 0, `${path}: ${response.status()} ${body.msg}`);
        return body.data;
    };
    const canvasId = "personal-storyboard-fixture";
    const canvasApi = `/api/canvas-projects/${canvasId}`;
    const plot = "合成剧情：女孩在雨夜车站找到一封信。";
    const rowText = "女孩打开长椅上的信。";
    const scriptMetadata = async () => (await api(canvasApi)).project.nodes.find(node => node.id === "script").metadata;
    try {
        await api(canvasApi, { method: "PUT", data: { project: {
            id: canvasId, title: "个人分镜回归", revision: 0,
            nodes: [
                { id: "script", type: "script", title: "分镜脚本", position: { x: 80, y: 60 }, width: 1000, height: 620,
                    metadata: { model: "fixture::story-text", storyboardShotCount: "1", storyboardShotDuration: "5",
                        storyboard: { rows: [], visibleColumns: ["shotNumber", "durationSeconds", "plotDescription"], referenceNodeIds: [] } } },
                { id: "style", type: "text", title: "项目画风", position: { x: 1200, y: 60 }, width: 300, height: 240,
                    metadata: { workflowKind: "styleboard", stylePresetId: "animation", content: "合成动画风格" } },
            ], connections: [],
        } } });
        await page.goto(`${liveOrigin}/canvas/${canvasId}`);
        await page.locator("[data-canvas-editor]").waitFor({ timeout: 45_000 });
        const later = page.getByRole("button", { name: /^稍\s*后$/ });
        if (await later.isVisible()) await later.click();
        const composer = page.getByRole("textbox", { name: "分镜剧情与项目设定" });
        await composer.fill(plot);
        const script = page.locator('[data-node-id="script"]');
        await script.locator("button.ant-btn-circle").last().click();
        const confirmation = page.getByRole("dialog").filter({ hasText: "确认提交 1 个专业拆镜任务" });
        const [receipt] = await Promise.all([
            page.waitForResponse(response => response.request().method() === "POST" && new URL(response.url()).pathname === "/api/tasks"),
            confirmation.getByRole("button", { name: "确认生成", exact: true }).click(),
        ]);
        const payload = await receipt.json();
        assert.ok(receipt.ok() && payload.code === 0, `create task: ${receipt.status()} ${payload.msg}`);
        const taskId = payload.data.id;
        assert.ok(taskId);
        const shot = '[data-node-id="script"]';
        await page.locator(shot).getByText("1 镜 · 5s", { exact: true }).waitFor();
        const deadline = Date.now() + 8_000;
        let persisted = await scriptMetadata();
        while (!persisted.storyboard.rows.length && Date.now() < deadline) {
            await new Promise(resolve => setTimeout(resolve, 200));
            persisted = await scriptMetadata();
        }
        assert.equal(persisted.taskId, taskId);
        assert.equal(persisted.status, "success");
        assert.deepEqual(persisted.storyboard.rows.map(row => [row.shotNumber, row.durationSeconds, row.plotDescription]), [[1, 5, rowText]],
            `persisted status=${persisted.status} raw text=${Boolean(persisted.content)}`);
        const original = await api(`/api/tasks/${encodeURIComponent(taskId)}`);
        assert.equal(original.id, taskId);
        assert.equal(original.status, "succeeded");

        const reopened = await newContext();
        try {
            const reopenedPage = await reopened.newPage();
            const rebound = [];
            reopenedPage.on("request", request => {
                if (new URL(request.url()).pathname === "/api/ops/canvas.task.bind") rebound.push(request.method());
            });
            const initialTaskList = reopenedPage.waitForResponse(response => {
                const url = new URL(response.url());
                return url.pathname === "/api/tasks" && url.searchParams.get("projectId") === canvasId && response.ok();
            });
            await reopenedPage.goto(`${liveOrigin}/canvas/${canvasId}`);
            await reopenedPage.locator(shot).getByText("1 镜 · 5s", { exact: true }).waitFor({ timeout: 12_000 });
            await initialTaskList;
            assert.equal((await scriptMetadata()).status, "success");
            assert.deepEqual(rebound, []);
        } finally { await reopened.close(); }
        assert.equal(calls.filter(call => call.startsWith("POST /api/tasks ")).length, 1);
        const streamPath = `/api/tasks/${taskId}/text-events`;
        assert.ok(textStreams.length >= 2 && textStreams.every(path => path === streamPath), textStreams.join("\n"));
        assert.ok(calls.includes(`GET ${streamPath} 200`), calls.join("\n"));
        assert.ok(calls.every(call => !call.includes(" /api/team/")), calls.join("\n"));
        assert.deepEqual(errors, []);
    } catch (error) {
        console.error({ calls, errors, page: (await page.locator("body").innerText()).slice(0, 2000) });
        throw error;
    } finally { await context.close(); await browser.close(); }
});
