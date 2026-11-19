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
const stages = ["analyze_art_scene", "review_art_composition", "review_art_color", "review_art_lighting", "review_art_structure"];

test("合成团队批改阶段在浏览器中确认、取消及恢复", { timeout: 180000 }, async () => {
    const sandbox = await mkdtemp(path.join(tmpdir(), "team-art-critique-stages-"));
    const port = await new Promise((resolve, reject) => {
        const server = createNetServer();
        server.once("error", reject);
        server.listen(0, "127.0.0.1", () => { const selected = server.address().port; server.close(error => error ? reject(error) : resolve(selected)); });
    });
    const vite = await createServer({ root, configFile: false, envDir: sandbox, cacheDir: path.join(sandbox, "vite-cache"), envPrefix: "SYNTHETIC_FIXTURE_", resolve: { alias: { "@": path.join(root, "src") } }, esbuild: { jsx: "automatic" }, server: { host: "127.0.0.1", port, strictPort: true, watch: { ignored: ["**/*"] } }, logLevel: "silent" });
    let browser;
    try {
        await vite.listen();
        const origin = `http://127.0.0.1:${vite.httpServer.address().port}`;
        browser = await chromium.launch({ headless: true });
        for (const scenario of ["normal", "cancel", "disconnect", "switch"]) {
            const context = await browser.newContext({ serviceWorkers: "block" });
            const page = await context.newPage();
            const errors = [], unexpected = [];
            page.setDefaultTimeout(30000);
            page.on("pageerror", (error) => errors.push(error.message));
            await context.route("**/*", async (route) => {
                const url = new URL(route.request().url());
                if (url.origin !== origin || url.pathname.startsWith("/api/")) {
                    unexpected.push(`${route.request().method()} ${url.pathname}`);
                    return route.abort();
                }
                if (url.pathname === "/_fixture") return route.fulfill({ contentType: "text/html", body: '<!doctype html><html><head><meta charset="utf-8"></head><body><div id="root"></div><script type="module" src="/test/fixtures/team-art-critique-coordinator-harness.tsx"></script></body></html>' });
                return route.continue();
            });
            try {
                await page.goto(`${origin}/_fixture?scenario=${scenario}`);
                await page.getByRole("button", { name: "开始或恢复" }).click();
                const approve = async (stage) => {
                    await page.waitForFunction((expected) => document.querySelector('[data-testid="stage"]')?.textContent === expected, stage);
                    await page.getByRole("button", { name: "确认 5 积分" }).click();
                };
                if (scenario === "cancel") {
                    await page.getByRole("button", { name: "取消", exact: true }).click();
                    await page.getByText("已取消批改阶段积分确认").waitFor();
                    assert.deepEqual(await page.evaluate(() => window.__teamArtCritiqueCalls), []);
                } else if (scenario === "switch") {
                    await page.getByRole("button", { name: "确认 5 积分" }).waitFor();
                    await page.getByRole("button", { name: "切换登录" }).click();
                    await page.getByRole("button", { name: "确认 5 积分" }).click();
                    await page.getByText("批改已停止或团队会话已切换").waitFor();
                    assert.deepEqual(await page.evaluate(() => window.__teamArtCritiqueCalls), []);
                } else {
                    await approve(stages[0]);
                    if (scenario === "disconnect") {
                        await page.getByText("模拟断线").waitFor();
                        assert.deepEqual(await page.evaluate(() => window.__teamArtCritiqueCalls), [stages[0]]);
                        await page.getByRole("button", { name: "开始或恢复" }).click();
                    }
                    for (const stage of stages.slice(1)) await approve(stage);
                    await page.getByText("已完成", { exact: true }).waitFor();
                    assert.deepEqual(await page.evaluate(() => window.__teamArtCritiqueCalls), stages);
                }
                assert.deepEqual(unexpected, []);
                assert.deepEqual(errors, []);
            } finally {
                await context.close();
            }
        }
    } finally {
        await browser?.close();
        await vite.close();
        await rm(sandbox, { recursive: true, force: true });
    }
});
