import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { createServer } from "vite";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

test("团队超分原任务取回核对成员和生命周期", { timeout: 90000 }, async () => {
    const sandbox = await mkdtemp(path.join(tmpdir(), "team-upscale-hook-"));
    const vite = await createServer({ root, configFile: false, envDir: sandbox, envPrefix: "UPSCALE_TEST_", cacheDir: path.join(sandbox, "vite"), resolve: { alias: { "@": path.join(root, "src") } }, esbuild: { jsx: "automatic" }, server: { host: "127.0.0.1", port: 0, watch: { ignored: ["**/*"] } }, logLevel: "silent" });
    let browser;
    try {
        await vite.listen();
        const origin = `http://127.0.0.1:${vite.httpServer.address().port}`;
        browser = await chromium.launch({ headless: true });
        const context = await browser.newContext({ serviceWorkers: "block" });
        const page = await context.newPage();
        const calls = [], errors = [];
        let chargeMember = "member", delayStatus = false, started, release;
        page.on("pageerror", error => errors.push(error.message));
        await context.route("**/*", async route => {
            const request = route.request(), url = new URL(request.url());
            if (url.origin !== origin) { errors.push(`external ${url.origin}`); return route.abort(); }
            if (!url.pathname.startsWith("/api/")) return route.continue();
            calls.push(`${request.method()} ${url.pathname}`);
            if (delayStatus && url.pathname === "/api/team/generation/task/task") {
                started();
                await new Promise(resolve => { release = resolve; });
            }
            if (["/api/team/generation/task/task", "/api/team/upscale/task/task", "/api/team/upscale/task/task/recover"].includes(url.pathname)) {
                const charge = { id: "charge", teamId: "team", memberId: chargeMember, canvasId: "canvas", nodeId: "output", taskId: "task", kind: "upscale", modelKey: "fixture::model", points: 8, status: "reserved", canvasRevision: 3, rateRevision: 2 };
                return route.fulfill({ json: { code: 0, data: { charge, taskStatus: "failed", progress: 0, outcome: { phase: "retrievable", regenerate: "blocked", reason: "submission_unknown" } }, msg: "ok" } }).catch(() => {});
            }
            errors.push(`unexpected API ${request.method()} ${url.pathname}`);
            return route.abort();
        });
        await page.goto(`${origin}/test/fixtures/team-upscale-hook-harness.html`);
        await page.waitForFunction(() => Boolean(window.upscaleHookFixture));
        assert.match(await page.evaluate(() => window.upscaleHookFixture.run(true)), /找不到原超分任务/);
        assert.deepEqual(calls, []);
        chargeMember = "other-member";
        assert.match(await page.evaluate(() => window.upscaleHookFixture.run()), /没有处理此超分任务的权限/);
        assert.equal(calls.some(call => call.startsWith("POST ")), false);
        calls.length = 0;
        chargeMember = "member";
        assert.equal(await page.evaluate(() => window.upscaleHookFixture.run()), "retrieved");
        assert.deepEqual(calls, ["GET /api/team/generation/task/task", "GET /api/team/upscale/task/task", "GET /api/team/generation/task/task", "POST /api/team/upscale/task/task/recover"]);
        calls.length = 0;
        delayStatus = true;
        const entered = new Promise(resolve => { started = resolve; });
        await page.evaluate(() => { window.pendingRecover = window.upscaleHookFixture.run(); });
        await entered;
        await page.evaluate(() => window.upscaleHookFixture.switchAwayAndBack());
        release();
        assert.notEqual(await page.evaluate(() => window.pendingRecover), "retrieved");
        assert.deepEqual(calls, ["GET /api/team/generation/task/task"]);
        assert.deepEqual(errors, []);
        await context.close();
    } finally {
        await browser?.close();
        await vite.close();
        await rm(sandbox, { recursive: true, force: true });
    }
});
