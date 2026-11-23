import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { createServer } from "vite";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

test("管理员配置多模态阶段价格并保留版本冲突草稿", { timeout: 120000 }, async () => {
    const sandbox = await mkdtemp(path.join(tmpdir(), "art-critique-rates-"));
    const vite = await createServer({ root, configFile: false, envDir: sandbox, envPrefix: "SYNTHETIC_FIXTURE_", cacheDir: path.join(sandbox, "vite"), resolve: { alias: { "@": path.join(root, "src") } }, esbuild: { jsx: "automatic" }, server: { host: "127.0.0.1", port: 0, watch: { ignored: ["**/*"] } }, logLevel: "silent" });
    let browser, closing = false;
    let rates = { revision: 0, items: [] }, conflict = false;
    const errors = [], writes = [];
    try {
        await vite.listen();
        const origin = `http://127.0.0.1:${vite.httpServer.address().port}`;
        browser = await chromium.launch({ headless: true });
        const context = await browser.newContext({ viewport: { width: 1280, height: 1000 }, serviceWorkers: "block" });
        const page = await context.newPage();
        page.setDefaultTimeout(30000);
        page.on("pageerror", error => errors.push(error.message));
        await context.route("**/*", async route => {
            try {
                const request = route.request(), url = new URL(request.url());
                if (url.origin !== origin) { errors.push(`external ${url.origin}`); return route.abort(); }
                if (url.pathname === "/_fixture") return route.fulfill({ contentType: "text/html", body: '<!doctype html><html><meta charset="utf-8"><body><div id="root"></div><script type="module" src="/test/fixtures/art-critique-rates-harness.tsx"></script></body></html>' });
                if (!url.pathname.startsWith("/api/")) return route.continue();
                if (url.pathname === "/api/settings/art-critique-point-rates" && request.method() === "GET") return route.fulfill({ json: { code: 0, data: rates, msg: "ok" } });
                if (url.pathname === "/api/settings/art-critique-point-rates" && request.method() === "PUT") {
                    const body = request.postDataJSON();
                    writes.push(body);
                    if (conflict || body.revision !== rates.revision) return route.fulfill({ status: 409, json: { code: 409, msg: "价格已变化" } });
                    rates = { revision: body.revision + 1, items: body.items };
                    return route.fulfill({ json: { code: 0, data: rates, msg: "ok" } });
                }
                errors.push(`unexpected API ${request.method()} ${url.pathname}`);
                return route.abort();
            } catch (error) { if (!closing) { errors.push(String(error)); await route.abort().catch(() => {}); } }
        });
        await page.goto(`${origin}/_fixture`);
        await page.getByText("尚未设置审美批改积分定价。").waitFor();
        await page.getByRole("button", { name: "添加审美批改定价" }).click();
        await page.getByRole("button", { name: "保存审美批改定价" }).click();
        await page.getByText("请完整填写不同模型和阶段的积分、成本及请求上限").waitFor();
        assert.equal(writes.length, 0);
        await page.getByLabel("第 1 条审美批改定价模型").locator("xpath=ancestor::div[contains(concat(' ',normalize-space(@class),' '),' ant-select ')][1]").click();
        await page.getByTitle("vision（测试渠道）").last().click();
        await page.getByLabel("第 1 条审美批改定价阶段").locator("xpath=ancestor::div[contains(concat(' ',normalize-space(@class),' '),' ant-select ')][1]").click();
        await page.getByTitle("场景理解").last().click();
        await page.getByLabel("第 1 条审美批改定价积分").fill("0");
        await page.getByLabel("第 1 条审美批改定价成本").fill("0.45");
        await page.getByLabel("第 1 条审美批改定价输出上限").fill("1000");
        await page.getByLabel("第 1 条审美批改定价请求上限").fill("40000");
        await page.getByLabel("第 1 条审美批改定价图片字节上限").fill("1000000");
        await page.getByLabel("第 1 条审美批改定价图片像素上限").fill("4000000");
        await page.getByRole("button", { name: "保存审美批改定价" }).click();
        await page.getByText("审美批改积分定价已保存").waitFor();
        assert.equal(writes.length, 1);
        assert.deepEqual(writes[0], { revision: 0, items: [{ modelKey: "fixture::vision", stage: "analyze_art_scene", pointsPerCall: 0, apiCostMicros: 450000, maxOutputTokens: 1000, maxRequestBytes: 40000, maxImageBytes: 1000000, maxImagePixels: 4000000 }] });
        await page.reload();
        await page.getByLabel("第 1 条审美批改定价积分").waitFor();
        assert.equal(await page.getByLabel("第 1 条审美批改定价积分").inputValue(), "0");
        await page.getByLabel("第 1 条审美批改定价积分").fill("13");
        conflict = true;
        await page.getByRole("button", { name: "保存审美批改定价" }).click();
        await page.getByText("定价版本冲突，当前草稿已保留").waitFor();
        assert.equal(await page.getByLabel("第 1 条审美批改定价积分").inputValue(), "13");
        rates = { revision: 2, items: [{ ...rates.items[0], pointsPerCall: 21 }] };
        await page.getByRole("button", { name: "重新读取服务器价格" }).click();
        await page.getByRole("button", { name: "替换草稿并重新读取" }).click();
        await page.waitForFunction(() => document.querySelector('[aria-label="第 1 条审美批改定价积分"]')?.value === "21");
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
