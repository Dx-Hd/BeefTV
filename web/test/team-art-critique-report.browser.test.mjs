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

test("团队报告只显示同一画布版本的已核验内容", { timeout: 120000 }, async () => {
    const sandbox = await mkdtemp(path.join(tmpdir(), "team-art-critique-report-"));
    const port = await new Promise((resolve, reject) => { const server = createNetServer(); server.once("error", reject); server.listen(0, "127.0.0.1", () => { const selected = server.address().port; server.close(error => error ? reject(error) : resolve(selected)); }); });
    const vite = await createServer({ root, configFile: false, envDir: sandbox, cacheDir: path.join(sandbox, "vite"), envPrefix: "SYNTHETIC_FIXTURE_", resolve: { alias: { "@": path.join(root, "src") } }, esbuild: { jsx: "automatic" }, server: { host: "127.0.0.1", port, strictPort: true, watch: { ignored: ["**/*"] } }, logLevel: "silent" });
    let browser, mode = "unverified", release, started;
    const errors = [];
    const state = { schemaVersion: 1, status: "completed", lastRunId: "run", sourceFingerprint: "fixture", report: { schemaVersion: 1, sourceFingerprint: "fixture", summary: "可信模型报告", strengths: [], issues: [], createdAt: "2026-01-01T00:00:00Z" } };
    try {
        await vite.listen();
        const origin = `http://127.0.0.1:${vite.httpServer.address().port}`;
        browser = await chromium.launch({ headless: true });
        const context = await browser.newContext({ serviceWorkers: "block" });
        await context.route("**/*", async route => {
            const request = route.request(), url = new URL(request.url());
            if (url.origin !== origin) { errors.push("external request"); return route.abort(); }
            if (url.pathname === "/_fixture") return route.fulfill({ contentType: "text/html", body: '<!doctype html><html><meta charset="utf-8"><body><div id="root"></div><script type="module" src="/test/fixtures/team-art-critique-report-harness.tsx"></script></body></html>' });
            if (!url.pathname.startsWith("/api/")) return route.continue();
            if (url.pathname !== "/api/team/art-critique/report" || request.headers().authorization !== "Bearer fixture-token" || url.searchParams.get("canvasId") !== "canvas" || url.searchParams.get("nodeId") !== "critique") { errors.push(`unexpected API ${url.pathname}`); return route.abort(); }
            if (mode === "deferred") { started(); await new Promise(resolve => { release = resolve; }); }
            const trusted = mode === "verified" || mode === "stale" || mode === "deferred";
            const data = { status: mode === "deferred" ? "verified" : mode, canvasId: "canvas", nodeId: "critique", canvasRevision: 2, ...(trusted ? { runId: "run", deliveredRevision: 2, stateSha256: "a".repeat(64), verifiedState: state } : {}) };
            await route.fulfill({ json: { code: 0, data, msg: "ok" } }).catch(() => {});
        });
        const page = await context.newPage();
        page.on("pageerror", error => errors.push(error.message));
        await page.goto(`${origin}/_fixture`);
        await page.getByTestId("status").getByText("unverified").waitFor();
        assert.equal(await page.getByTestId("summary").count(), 0);
        mode = "verified";
        await page.reload();
        await page.getByTestId("status").getByText("verified").waitFor();
        assert.equal(await page.getByTestId("summary").innerText(), "可信模型报告");
        await page.getByRole("button", { name: "产生未保存编辑" }).click();
        await page.getByTestId("status").getByText("changed").waitFor();
        assert.equal(await page.getByTestId("summary").count(), 0);
        mode = "stale";
        await page.reload();
        await page.getByTestId("status").getByText("stale").waitFor();
        assert.equal(await page.getByTestId("summary").innerText(), "可信模型报告");
        await page.getByRole("button", { name: "修改本地版本" }).click();
        await page.getByTestId("status").getByText("changed").waitFor();
        assert.equal(await page.getByTestId("summary").count(), 0);
        mode = "deferred";
        const waiting = new Promise(resolve => { started = resolve; });
        const reload = page.reload();
        await waiting;
        await reload;
        await page.getByRole("button", { name: "切换作用域" }).click();
        await page.getByTestId("status").getByText("changed").waitFor();
        release();
        assert.equal(await page.getByTestId("summary").count(), 0);
        assert.deepEqual(errors, []);
        await context.close();
    } finally {
        release?.();
        await browser?.close();
        await vite.close();
        await rm(sandbox, { recursive: true, force: true });
    }
});
