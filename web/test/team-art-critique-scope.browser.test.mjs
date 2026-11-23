import { test } from "node:test";
import assert from "node:assert/strict";
import { createServer as createNetServer } from "node:net";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { createServer } from "vite";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

test("IndexedDB 交付意图在作用域切换和同成员重登时保留", { timeout: 120000 }, async () => {
    const sandbox = await mkdtemp(path.join(tmpdir(), "team-art-critique-scope-"));
    const port = await new Promise((resolve, reject) => { const server = createNetServer(); server.once("error", reject); server.listen(0, "127.0.0.1", () => { const selected = server.address().port; server.close(error => error ? reject(error) : resolve(selected)); }); });
    const vite = await createServer({ root, configFile: false, envDir: sandbox, cacheDir: path.join(sandbox, "vite"), envPrefix: "SYNTHETIC_FIXTURE_", resolve: { alias: { "@": path.join(root, "src") } }, esbuild: { jsx: "automatic" }, server: { host: "127.0.0.1", port, strictPort: true, watch: { ignored: ["**/*"] } }, logLevel: "silent" });
    let browser;
    const errors = [];
    try {
        await vite.listen();
        const origin = `http://127.0.0.1:${vite.httpServer.address().port}`;
        browser = await chromium.launch({ headless: true });
        const context = await browser.newContext({ serviceWorkers: "block" });
        const page = await context.newPage();
        page.on("pageerror", error => errors.push(error.message));
        await context.route("**/*", route => {
            const url = new URL(route.request().url());
            if (url.origin !== origin || url.pathname.startsWith("/api/")) { errors.push(`unexpected request ${url.pathname}`); return route.abort(); }
            if (url.pathname === "/_fixture") return route.fulfill({ contentType: "text/html", body: '<!doctype html><html><meta charset="utf-8"><body><div id="root"></div><script type="module" src="/test/fixtures/team-art-critique-scope-harness.tsx"></script></body></html>' });
            return route.continue();
        });
        await page.goto(`${origin}/_fixture`);
        await page.getByText("作用域测试已就绪").waitFor();
        await page.evaluate(() => window.__artCritiqueScopeHarness.beginWrite());
        await page.evaluate(() => window.__artCritiqueScopeHarness.switchAwayBack());
        await page.evaluate(() => window.__artCritiqueScopeHarness.beginCompetingWrite());
        await page.evaluate(() => window.__artCritiqueScopeHarness.releaseWrite());
        const results = await page.evaluate(() => window.__artCritiqueScopeHarness.writeResults());
        assert.match(results[0], /^AbortError:/);
        assert.match(results[1], /已有未核对的批改交付/);
        assert.equal((await page.evaluate(() => window.__artCritiqueScopeHarness.load())).runId, "run");
        const stored = await page.evaluate(() => window.__artCritiqueScopeHarness.stored());
        assert.equal(stored.keys.filter(key => key.startsWith("team-art-critique-delivery:")).length, 1);
        assert.ok(stored.keys.some(key => key.includes("team-workspace-v1:team:member:editor")));
        assert.ok(!stored.keys.some(key => key.includes("other-scope")));
        assert.ok(!stored.localStorage.includes("浏览器合成报告"));
        await page.evaluate(() => window.__artCritiqueScopeHarness.beginAck());
        await page.evaluate(() => window.__artCritiqueScopeHarness.relogin());
        await page.evaluate(() => window.__artCritiqueScopeHarness.releaseRead());
        assert.match(await page.evaluate(() => window.__artCritiqueScopeHarness.ackResult()), /^AbortError:/);
        assert.equal((await page.evaluate(() => window.__artCritiqueScopeHarness.load())).runId, "run");
        await page.evaluate(() => window.__artCritiqueScopeHarness.acknowledge());
        assert.equal(await page.evaluate(() => window.__artCritiqueScopeHarness.load()), null);
        await page.evaluate(() => window.__artCritiqueScopeHarness.switchAwayBack());
        assert.equal((await page.evaluate(() => window.__artCritiqueScopeHarness.load())).runId, "run");
        assert.deepEqual(errors, []);
        await context.close();
    } finally {
        await browser?.close();
        await vite.close();
        await rm(sandbox, { recursive: true, force: true });
    }
});
