import { test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.TEAM_UNIFIED_FIXTURE_URL;

test("同一浏览器不同成员的绘图编辑与导出互斥", { skip: origin !== "http://127.0.0.1:4318", timeout: 120000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext();
    await context.routeWebSocket("**/*", socket => socket.close());
    await context.route("**/*", async route => {
        const url = new URL(route.request().url());
        if (url.origin !== origin) return route.abort();
        if (url.pathname.startsWith("/api/")) return route.fulfill({ status: 404, json: { code: 404, data: null, msg: "模拟接口不存在" } });
        return route.continue();
    });
    const first = await context.newPage();
    const second = await context.newPage();
    const run = (page, action, value) => page.evaluate(async ({ action, value }) => {
        try {
            await window.__drawingGuardTest[action](value);
            return "ok";
        } catch (error) {
            return error instanceof Error ? error.message : String(error);
        }
    }, { action, value });
    const waitUnlocked = page => page.waitForFunction(async () => {
        const state = await navigator.locks.query();
        return !state.held.some(lock => lock.name?.includes("team-drawing:") && lock.name.includes("shared-canvas"));
    });
    try {
        for (const [page, member] of [[first, "first"], [second, "second"]]) {
            await page.goto(`${origin}/team.html`);
            await page.evaluate(async memberId => {
                const harness = await import("/test/fixtures/team-canvas-drawing-guard-harness.ts");
                harness.initialize(memberId);
                window.__drawingGuardTest = harness;
            }, member);
        }
        assert.equal(await run(first, "startEditor"), "ok");
        assert.match(await run(second, "startExport"), /绘图正在编辑或保存/);
        assert.equal(await run(first, "endEditor"), "ok");
        await waitUnlocked(first);
        assert.equal(await run(second, "startExport"), "ok");
        assert.equal(await run(second, "assertExport"), "ok");
        assert.match(await run(first, "startEditor"), /绘图正在导出/);
        assert.equal(await run(second, "startExportRead"), "ok");
        assert.equal(await run(second, "endExport"), "ok");
        assert.match(await run(second, "assertExport"), /导出锁无效或已释放/);
        assert.match(await run(first, "startEditor"), /绘图正在导出/);
        assert.equal(await run(second, "endExportRead"), "ok");
        await waitUnlocked(first);
        assert.equal(await run(first, "startEditor"), "ok");
        assert.equal(await run(first, "endEditor"), "ok");
        await waitUnlocked(first);
        assert.match(await run(second, "startExport", "other-canvas"), /画布已切换/);
        assert.equal(await run(second, "startExport"), "ok");
        assert.equal(await run(second, "endSession"), "ok");
        assert.match(await run(second, "assertExport"), /团队已切换/);
        assert.equal(await run(second, "endExport"), "ok");
        await first.evaluate(() => Object.defineProperty(navigator, "locks", { configurable: true, value: undefined }));
        assert.match(await run(first, "startEditor"), /不支持安全绘图锁/);
        assert.match(await run(first, "startExport"), /不支持安全绘图锁/);
    } finally {
        await context.close();
        await browser.close();
    }
});
