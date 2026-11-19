import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { createServer } from "vite";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

test("超分回执事务、跨标签锁与未决操作互斥", { timeout: 90000 }, async () => {
    const sandbox = await mkdtemp(path.join(tmpdir(), "team-upscale-guards-"));
    const vite = await createServer({ root, configFile: false, envDir: sandbox, envPrefix: "UPSCALE_TEST_", cacheDir: path.join(sandbox, "vite"), resolve: { alias: { "@": path.join(root, "src") } }, esbuild: { jsx: "automatic" }, server: { host: "127.0.0.1", port: 0, watch: { ignored: ["**/*"] } }, logLevel: "silent" });
    let browser;
    let releaseLookup;
    const lookupStarted = new Promise(resolve => { releaseLookup = resolve; });
    let releaseResponse;
    const responseGate = new Promise(resolve => { releaseResponse = resolve; });
    let releaseBatchLookup, releaseBatchResponse;
    const batchLookupStarted = new Promise(resolve => { releaseBatchLookup = resolve; });
    const batchResponseGate = new Promise(resolve => { releaseBatchResponse = resolve; });
    let delayBatch = false, submittedBatch;
    const calls = [], errors = [];
    try {
        await vite.listen();
        const origin = `http://127.0.0.1:${vite.httpServer.address().port}`;
        browser = await chromium.launch({ headless: true });
        const context = await browser.newContext({ serviceWorkers: "block" });
        await context.route("**/*", async route => {
            const url = new URL(route.request().url());
            if (url.origin !== origin) { errors.push(`external ${url.origin}`); return route.abort(); }
            if (!url.pathname.startsWith("/api/")) return route.continue();
            calls.push(`${route.request().method()} ${url.pathname}`);
            const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
            const charges = ["output", "output-2"].map((nodeId, index) => ({ id: index ? "charge-2" : "charge", teamId: "team", memberId: "member", canvasId: "canvas", nodeId, taskId: index ? "task-2" : "task", kind: "upscale", modelKey: "fixture::model", points: 8, status: "reserved", canvasRevision: 3 + index, rateRevision: 2 }));
            if (url.pathname === "/api/team/upscale/batch/quote") {
                const body = route.request().postDataJSON();
                return reply({ canvasId: "canvas", canvasRevision: 3, totalPoints: 16, items: body.items.map((item, index) => ({ ...item, canvasId: "canvas", canvasRevision: 3, modelKey: "fixture::model", quoteHash: (index ? "b" : "a").repeat(64), pricing: { rateRevision: 2, mediaType: "image", points: 8 } })) });
            }
            if (url.pathname === "/api/team/upscale/batch/submit") {
                submittedBatch = route.request().postDataJSON();
                return route.abort("failed");
            }
            if (url.pathname.startsWith("/api/team/upscale/batch/by-operation/")) {
                if (delayBatch) { releaseBatchLookup(); await batchResponseGate; }
                return reply({ charges, points: 16, replayed: true }).catch(() => {});
            }
            if (url.pathname === "/api/team/canvases/canvas") return reply({ id: "canvas", nodes: charges.map(charge => ({ id: charge.nodeId, type: "image", metadata: { taskId: charge.taskId } })) });
            if (url.pathname === "/api/team/upscale/by-operation/original-operation") {
                releaseLookup();
                await responseGate;
                return route.fulfill({ json: { code: 0, data: { charge: { id: "charge", teamId: "team", memberId: "member", canvasId: "canvas", nodeId: "output", taskId: "task", kind: "upscale", modelKey: "fixture::model", points: 8, status: "reserved", canvasRevision: 3, rateRevision: 2 } }, msg: "ok" } }).catch(() => {});
            }
            errors.push(`unexpected API ${url.pathname}`);
            return route.abort();
        });
        const first = await context.newPage();
        const second = await context.newPage();
        for (const page of [first, second]) {
            page.on("pageerror", error => errors.push(error.message));
            await page.goto(`${origin}/test/fixtures/team-upscale-browser.html`);
            await page.waitForFunction(() => Boolean(window.upscaleFixture));
        }
        await first.evaluate(() => window.upscaleFixture.clear());
        await first.evaluate(() => window.upscaleFixture.hold());
        await first.waitForFunction(() => window.upscaleFixture.held());
        assert.match(await second.evaluate(() => window.upscaleFixture.attemptLock()), /其他页面正在核对/);
        await first.evaluate(() => window.upscaleFixture.release());
        await first.waitForFunction(async () => !(await navigator.locks.query()).held.some(lock => lock.name.startsWith("beeftv:team-generation-intent:")));
        assert.equal(await second.evaluate(() => window.upscaleFixture.attemptLock()), "acquired");
        await first.evaluate(() => window.upscaleFixture.seedNormal());
        assert.match(await second.evaluate(() => window.upscaleFixture.attemptUpscale()), /未决生成操作/);
        await first.evaluate(() => window.upscaleFixture.clear());
        await first.evaluate(() => window.upscaleFixture.seedUpscale());
        assert.match(await second.evaluate(() => window.upscaleFixture.attemptNormal()), /原超分操作尚未确认/);
        assert.equal((await first.evaluate(() => window.upscaleFixture.removeWithSwitch(3))).removed, false);
        assert.ok(await first.evaluate(() => window.upscaleFixture.readUpscale()));
        assert.equal((await first.evaluate(() => window.upscaleFixture.removeWithSwitch(4))).removed, false);
        assert.ok(await first.evaluate(() => window.upscaleFixture.readUpscale()));
        assert.equal((await first.evaluate(() => window.upscaleFixture.removeWithSwitch(0))).removed, true);
        assert.equal(await first.evaluate(() => window.upscaleFixture.readUpscale()), null);
        await first.evaluate(() => window.upscaleFixture.seedUpscale());
        await first.evaluate(() => { window.pendingUpscaleRestore = window.upscaleFixture.restore(); });
        await lookupStarted;
        await first.evaluate(() => window.upscaleFixture.switchAwayAndBack());
        releaseResponse();
        assert.match(await first.evaluate(() => window.pendingUpscaleRestore), /尚未确认/);
        assert.ok(await first.evaluate(() => window.upscaleFixture.readUpscale()));
        assert.deepEqual(await first.evaluate(() => window.upscaleFixture.projection(false)), { before: "pendingProjection", called: true, after: "clean" });
        const dirtyProjection = await first.evaluate(() => window.upscaleFixture.projection(true));
        assert.equal(dirtyProjection.before, "pendingProjection");
        assert.equal(dirtyProjection.called, false);
        assert.equal(dirtyProjection.after, "pendingProjection");
        assert.match(dirtyProjection.error, /未保存改动/);
        assert.deepEqual(calls, ["GET /api/team/upscale/by-operation/original-operation"]);
        calls.length = 0;
        await first.evaluate(() => window.upscaleFixture.clear());
        await first.evaluate(() => window.upscaleFixture.seedNormal());
        assert.match(await second.evaluate(() => window.upscaleFixture.attemptBatch()), /未决生成操作/);
        await first.evaluate(() => window.upscaleFixture.clear());
        await first.evaluate(() => window.upscaleFixture.seedBatch());
        assert.match(await second.evaluate(() => window.upscaleFixture.attemptNormal()), /原超分操作尚未确认/);
        assert.match(await second.evaluate(() => window.upscaleFixture.attemptUpscale()), /原批量超分尚未确认/);
        assert.equal((await first.evaluate(() => window.upscaleFixture.removeWithSwitch(3, true))).removed, false);
        assert.equal((await first.evaluate(() => window.upscaleFixture.readUpscale())).kind, "batch");
        delayBatch = true;
        await first.evaluate(() => { window.pendingBatchRestore = window.upscaleFixture.restoreBatch(); });
        await batchLookupStarted;
        await first.evaluate(() => window.upscaleFixture.switchAwayAndBack());
        releaseBatchResponse();
        assert.match(await first.evaluate(() => window.pendingBatchRestore), /尚未确认/);
        assert.equal((await first.evaluate(() => window.upscaleFixture.readUpscale())).kind, "batch");
        delayBatch = false;
        assert.equal(await first.evaluate(() => window.upscaleFixture.restoreBatch()), "restored");
        assert.equal(await first.evaluate(() => window.upscaleFixture.readUpscale()), null);
        assert.deepEqual(await first.evaluate(() => window.upscaleFixture.projection(false, true)), { before: "pendingProjection", called: true, after: "clean" });
        const dirtyBatch = await first.evaluate(() => window.upscaleFixture.projection(true, true));
        assert.equal(dirtyBatch.called, false);
        assert.match(dirtyBatch.error, /未保存改动/);
        assert.deepEqual(await first.evaluate(() => window.upscaleFixture.projection(false, true, true)), { before: "pendingProjection", called: true, after: "clean" });
        const dirtyRestored = await first.evaluate(() => window.upscaleFixture.projection(true, true, true));
        assert.equal(dirtyRestored.called, false);
        assert.match(dirtyRestored.error, /未保存改动/);
        const editedNode = await first.evaluate(() => window.upscaleFixture.projection(false, true, true, true));
        assert.equal(editedNode.called, false);
        assert.match(editedNode.error, /未保存改动/);
        await first.evaluate(() => window.upscaleFixture.clear());
        calls.length = 0;
        assert.match(await first.evaluate(() => window.upscaleFixture.startBatch()), /尚未确认/);
        const pendingBatch = await first.evaluate(() => window.upscaleFixture.readUpscale());
        assert.equal(pendingBatch.kind, "batch");
        assert.equal(pendingBatch.request.operationId, submittedBatch.operationId);
        assert.equal(await first.evaluate(() => window.upscaleFixture.restoreBatch()), "restored");
        assert.equal(await first.evaluate(() => window.upscaleFixture.readUpscale()), null);
        assert.deepEqual(calls, ["POST /api/team/upscale/batch/quote", "POST /api/team/upscale/batch/submit", `GET /api/team/upscale/batch/by-operation/${submittedBatch.operationId}`, "GET /api/team/canvases/canvas"]);
        assert.deepEqual(errors, []);
        await context.close();
    } finally {
        releaseResponse?.();
        releaseBatchResponse?.();
        await browser?.close();
        await vite.close();
        await rm(sandbox, { recursive: true, force: true });
    }
});
