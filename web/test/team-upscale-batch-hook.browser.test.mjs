import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { createServer } from "vite";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

test("批量超分确认只展示积分，取消不显示成功", { timeout: 90000 }, async () => {
    const sandbox = await mkdtemp(path.join(tmpdir(), "team-upscale-batch-hook-"));
    const vite = await createServer({ root, configFile: false, envDir: sandbox, envPrefix: "UPSCALE_TEST_", cacheDir: path.join(sandbox, "vite"), resolve: { alias: { "@": path.join(root, "src") } }, esbuild: { jsx: "automatic" }, server: { host: "127.0.0.1", port: 0, watch: { ignored: ["**/*"] } }, logLevel: "silent" });
    let browser;
    try {
        await vite.listen();
        const origin = `http://127.0.0.1:${vite.httpServer.address().port}`;
        browser = await chromium.launch({ headless: true });
        const context = await browser.newContext({ serviceWorkers: "block" });
        const page = await context.newPage();
        const errors = [];
        page.on("pageerror", error => errors.push(error.message));
        await context.route("**/*", async route => {
            const url = new URL(route.request().url());
            if (url.origin !== origin) { errors.push(`external ${url.origin}`); return route.abort(); }
            if (url.pathname === "/api/team/points/availability") {
                assert.equal(url.searchParams.get("required"), "16");
                return route.fulfill({ json: { code: 0, data: { available: 22, required: 16, memberRemaining: 22, teamBalance: 30 }, msg: "" } });
            }
            if (url.pathname.startsWith("/api/")) { errors.push(`unexpected API ${url.pathname}`); return route.abort(); }
            if (url.pathname === "/src/pages/canvas/team-upscale-executor.ts") return route.fulfill({ contentType: "application/javascript", body: `export async function executeTeamUpscale() { throw new Error("unexpected single operation"); }
export async function executeTeamUpscaleBatch(input) {
  if (!input.sourceNodeIds.length) throw new Error("请选择图片素材");
  const items = input.sourceNodeIds.map(() => ({ pricing: { mediaType: "image", points: 8 } }));
  const confirmed = await input.confirm({ items, totalPoints: 16 }, input.signal);
  return { recovered: false, submitted: confirmed };
}` });
            return route.continue();
        });
        await page.goto(`${origin}/test/fixtures/team-upscale-hook-harness.html`);
        await page.waitForFunction(() => Boolean(window.upscaleHookFixture));
        await page.evaluate(() => { window.pendingBatchHook = window.upscaleHookFixture.runBatch(); });
        const confirmation = page.getByRole("dialog").filter({ hasText: "确认团队批量超分" });
        await confirmation.getByText("我当前可用 22 积分。团队余额 30 积分，个人剩余额度 22 积分。", { exact: true }).waitFor();
        assert.ok((await confirmation.innerText()).split("\n").includes("source-1：8 积分；source-2：8 积分。本次共预留 16 积分。"));
        assert.doesNotMatch(await confirmation.innerText(), /[¥￥]|人民币|API 成本/);
        await confirmation.getByRole("button", { name: /取\s*消/ }).click();
        await confirmation.waitFor({ state: "hidden" });
        assert.equal(await page.evaluate(() => window.pendingBatchHook), "done");
        assert.equal(await page.getByText("团队批量超分已提交").count(), 0);
        await page.evaluate(() => { window.pendingBatchHook = window.upscaleHookFixture.runBatch(); });
        await confirmation.getByRole("button", { name: "确认超分", exact: true }).click();
        assert.equal(await page.evaluate(() => window.pendingBatchHook), "done");
        const submitted = page.getByRole("dialog").filter({ hasText: "团队批量超分已提交" });
        await submitted.getByText("请在画布中查看各任务状态和结果。").waitFor();
        await submitted.getByRole("button", { name: "知道了" }).click();
        await submitted.waitFor({ state: "hidden" });
        await page.evaluate(() => { window.pendingBatchHook = window.upscaleHookFixture.runBatch(true); });
        const warning = page.getByRole("dialog").filter({ hasText: "团队批量超分提示" });
        await warning.getByText("请选择图片素材").waitFor();
        await warning.getByRole("button", { name: "知道了" }).click();
        assert.match(await page.evaluate(() => window.pendingBatchHook), /请选择图片素材/);
        assert.deepEqual(errors, []);
        await context.close();
    } finally {
        await browser?.close();
        await vite.close();
        await rm(sandbox, { recursive: true, force: true });
    }
});
