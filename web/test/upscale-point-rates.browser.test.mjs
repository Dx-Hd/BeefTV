import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { createServer } from "vite";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

test("所有者配置超分积分并处理版本冲突", { timeout: 90000 }, async () => {
    const sandbox = await mkdtemp(path.join(tmpdir(), "upscale-rates-"));
    const vite = await createServer({ root, configFile: false, envDir: sandbox, envPrefix: "UPSCALE_TEST_", cacheDir: path.join(sandbox, "vite"), resolve: { alias: { "@": path.join(root, "src") } }, esbuild: { jsx: "automatic" }, server: { host: "127.0.0.1", port: 0, watch: { ignored: ["**/*"] } }, logLevel: "silent" });
    let browser, closing = false;
    const errors = [], writes = [];
    let rates = { revision: 0, items: [] }, conflictNext = false;
    try {
        await vite.listen();
        const origin = `http://127.0.0.1:${vite.httpServer.address().port}`;
        browser = await chromium.launch({ headless: true });
        const context = await browser.newContext({ viewport: { width: 1280, height: 1000 }, serviceWorkers: "block" });
        const page = await context.newPage();
        page.on("pageerror", error => errors.push(error.message));
        await context.route("**/*", async route => {
            try {
                const request = route.request(), url = new URL(request.url());
                if (url.origin !== origin) { errors.push(`external ${url.origin}`); return route.abort(); }
                if (!url.pathname.startsWith("/api/")) return route.continue();
                const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
                if (url.pathname === "/api/media-upscale/capabilities") return reply({ modes: [{ mediaType: "image", mode: "precision", models: ["Standard V2"], scales: [1, 2, 3, 4], outputFormats: ["png", "jpeg"] }, { mediaType: "video", mode: "precision", models: ["Proteus"], scales: [1, 2, 3, 4], outputFormats: ["mp4"] }], cloudProcessing: true });
                if (url.pathname === "/api/settings/upscale-point-rates" && request.method() === "GET") return reply(rates);
                if (url.pathname === "/api/settings/upscale-point-rates" && request.method() === "PUT") {
                    const body = request.postDataJSON();
                    writes.push(body);
                    if (conflictNext) return route.fulfill({ status: 409, json: { code: 409, msg: "积分定价已被修改，请重新加载" } });
                    rates = { revision: body.revision + 1, items: body.items };
                    return reply(rates);
                }
                errors.push(`unexpected API ${request.method()} ${url.pathname}`);
                return route.fulfill({ status: 404, json: { code: 404, msg: "fixture missing" } });
            } catch (error) { if (!closing) { errors.push(String(error)); await route.abort().catch(() => {}); } }
        });
        await page.goto(`${origin}/test/fixtures/upscale-point-rates-harness.html`);
        await page.getByText("尚未设置超分积分定价。").waitFor();
        await page.getByRole("button", { name: "添加超分定价" }).click();
        await page.getByRole("button", { name: "保存超分定价" }).click();
        await page.getByText("请完整填写超分参数、像素上限、积分和 API 成本").waitFor();
        assert.equal(writes.length, 0);
        await page.getByLabel("第 1 条超分定价源像素上限").fill("1048576");
        await page.getByLabel("第 1 条超分定价积分").fill("8");
        await page.getByLabel("第 1 条超分定价API 成本").fill("0.4");
        await page.getByRole("button", { name: "保存超分定价" }).click();
        await page.getByText("超分积分定价已保存").waitFor();
        assert.equal(writes.length, 1);
        assert.equal(writes[0].revision, 0);
        assert.deepEqual(writes[0].items[0], { mediaType: "image", mode: "precision", model: "Standard V2", scale: 1, outputFormat: "png", maxSourcePixels: 1048576, pointsPerUnit: 8, apiCostMicros: 400000 });
        await page.getByLabel("第 1 条超分定价积分").fill("13");
        conflictNext = true;
        await page.getByRole("button", { name: "保存超分定价" }).click();
        await page.getByText("定价版本冲突，当前草稿已保留").waitFor();
        assert.equal(await page.getByLabel("第 1 条超分定价积分").inputValue(), "13");
        rates = { revision: 2, items: [{ ...rates.items[0], pointsPerUnit: 21 }] };
        await page.getByRole("button", { name: "重新读取服务器价格" }).click();
        await page.getByRole("button", { name: "替换草稿并重新读取" }).click();
        await page.getByLabel("第 1 条超分定价积分").waitFor();
        await page.waitForFunction(() => document.querySelector('[aria-label="第 1 条超分定价积分"]')?.value === "21");
        assert.equal(writes.length, 2);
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
