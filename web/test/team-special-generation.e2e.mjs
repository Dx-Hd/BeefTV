import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { createServer } from "vite";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const backend = process.env.TEAM_SPECIAL_BACKEND;
const token = process.env.TEAM_SPECIAL_TOKEN;

test("真实临时团队后端校验转换与绘图引用", { skip: !backend || !token, timeout: 150000 }, async () => {
    const backendUrl = new URL(backend);
    assert.equal(backendUrl.protocol, "http:"); assert.equal(backendUrl.hostname, "127.0.0.1");
    const sandbox = await mkdtemp(path.join(tmpdir(), "team-special-browser-"));
    const vite = await createServer({ root, configFile: false, envDir: sandbox, cacheDir: path.join(sandbox, "vite"), envPrefix: "SYNTHETIC_FIXTURE_", define: { __BEEFTV_HEAVY_MEDIA_ENABLED__: "false", __APP_VERSION__: '"fixture"' }, resolve: { alias: { "@": path.join(root, "src") } }, esbuild: { jsx: "automatic" }, server: { host: "127.0.0.1", port: 0, watch: { ignored: ["**/*"] } }, logLevel: "silent" });
    let browser, closing = false;
    const calls = [], errors = [], quotes = [], submissions = [];
    try {
        await vite.listen();
        const origin = `http://127.0.0.1:${vite.httpServer.address().port}`;
        browser = await chromium.launch({ headless: true });
        const context = await browser.newContext({ serviceWorkers: "block" });
        const page = await context.newPage();
        page.setDefaultTimeout(25000);
        page.on("pageerror", (error) => errors.push(error.message));
        await context.route("**/*", async (route) => {
            try {
                const request = route.request(), url = new URL(request.url());
                if (url.origin !== origin) { errors.push(`external ${url.origin}`); return route.abort(); }
                if (url.pathname === "/_fixture") return route.fulfill({ contentType: "text/html; charset=utf-8", body: '<!doctype html><html><body><script type="module" src="/test/fixtures/team-special-generation-harness.ts"></script></body></html>' });
                if (!url.pathname.startsWith("/api/")) return route.continue();
                calls.push(`${request.method()} ${url.pathname}`);
                if (!url.pathname.startsWith("/api/team/")) { errors.push(`personal ${url.pathname}`); return route.abort(); }
                const response = await route.fetch({ url: `${backend}${url.pathname}${url.search}` });
                if (url.pathname === "/api/team/generation/quote" && response.ok()) quotes.push((await response.json()).data);
                if (url.pathname === "/api/team/generation/submit" && response.ok()) submissions.push({ request: request.postDataJSON(), response: (await response.json()).data });
                return route.fulfill({ response });
            } catch (error) { if (!closing) { errors.push(String(error)); await route.abort().catch(() => {}); } }
        });
        await page.goto(`${origin}/_fixture`);
        await page.waitForFunction(() => Boolean(window.specialGeneration));
        await page.evaluate(({ token }) => window.specialGeneration.init(token, "fixture-canvas"), { token });
        await page.evaluate(async () => { await window.specialGeneration.holdDrawing(); window.specialGeneration.start(); });
        await page.waitForFunction(() => window.specialGeneration.receipt.done);
        assert.match((await page.evaluate(() => window.specialGeneration.receipt)).error, /绘图正在/);
        await page.evaluate(async () => { window.specialGeneration.releaseDrawing(); await window.specialGeneration.setDraft(true); window.specialGeneration.start(); });
        await page.waitForFunction(() => window.specialGeneration.receipt.done);
        assert.match((await page.evaluate(() => window.specialGeneration.receipt)).error, /未保存草稿/);
        assert.equal(quotes.length, 0); assert.equal(submissions.length, 0);
        await page.evaluate(async () => { await window.specialGeneration.setDraft(false); window.specialGeneration.start(); });
        await page.waitForFunction(() => window.specialGeneration.receipt.confirming || window.specialGeneration.receipt.done);
        const before = await page.evaluate(() => window.specialGeneration.receipt);
        assert.equal(before.error, ""); assert.equal(before.confirming, true);
        assert.equal(quotes.length, 1); assert.deepEqual(quotes[0].referenceNodeIds, ["conversion", "drawing"]); assert.equal(quotes[0].pricing.referenceImages, 2);
        const normalized = await page.evaluate(() => window.specialGeneration.sourceFingerprint());
        assert.match(normalized.source, /^\/api\/team\/resources\//); assert.match(normalized.fingerprint, /^v1-[0-9a-f]{8}$/);
        await page.evaluate(() => window.specialGeneration.tryDrawing());
        await page.waitForFunction(() => Boolean(window.specialGeneration.receipt.locked));
        assert.match((await page.evaluate(() => window.specialGeneration.receipt)).locked, /绘图正在/);
        await page.evaluate(async () => { await window.specialGeneration.setDraft(true); window.specialGeneration.confirm(true); });
        await page.waitForFunction(() => window.specialGeneration.receipt.done);
        assert.match((await page.evaluate(() => window.specialGeneration.receipt)).error, /未保存草稿/);
        assert.equal(submissions.length, 0);
        await page.evaluate(async () => { await window.specialGeneration.setDraft(false); window.specialGeneration.start(); });
        await page.waitForFunction(() => window.specialGeneration.receipt.confirming || window.specialGeneration.receipt.done);
        assert.equal((await page.evaluate(() => window.specialGeneration.receipt)).error, "");
        assert.equal(quotes.length, 2);
        await page.evaluate(() => window.specialGeneration.confirm(true));
        await page.waitForFunction(() => window.specialGeneration.receipt.done);
        const result = await page.evaluate(() => window.specialGeneration.receipt);
        assert.equal(result.error, ""); assert.equal(result.submitted, true);
        assert.equal(submissions.length, 1); assert.equal(submissions[0].request.canvasRevision, quotes[1].canvasRevision);
        assert.deepEqual(errors, []);
        closing = true;
        await context.close();
    } finally {
        closing = true;
        await browser?.close();
        await vite.close();
        await rm(sandbox, { recursive: true, force: true });
    }
});
