import { after, before, test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const viteOrigin = process.env.POINT_RATES_VITE_URL;
const liveBackend = process.env.POINT_RATES_LIVE_BACKEND;
const harnessHTML = `<!doctype html><html><meta name="viewport" content="width=device-width"><link rel="stylesheet" href="/src/styles/globals.css"><link rel="stylesheet" href="/src/styles/workspace-product.css"><body class="app-product-overlays app-user-overlays"><div id="root"></div><script type="module">import RefreshRuntime from '/@react-refresh'; RefreshRuntime.injectIntoGlobalHook(window); window.$RefreshReg$ = () => {}; window.$RefreshSig$ = () => type => type; window.__vite_plugin_react_preamble_installed__ = true; const { configureApiRuntime } = await import('/src/services/api/request.ts'); configureApiRuntime('/api'); await import('/test/fixtures/point-rates-harness.tsx');</script></body></html>`;
let browser;

before(async () => {
    if (viteOrigin) browser = await chromium.launch({ headless: true });
});

after(async () => {
    await browser?.close();
});

for (const [theme, width] of [["light", 1280], ["dark", 375]]) {
    test(`${theme} ${width}px：选择模型、保存参考定价并重新读取`, { skip: !viteOrigin, timeout: 30000 }, async () => {
        let stored = { revision: 0, referencePricingVersion: 1, items: [] };
        let imageStored = { revision: 0, referencePricingVersion: 1, advancedPricingVersion: 1, items: [] };
        let audioStored = { revision: 0, advancedPricingVersion: 1, items: [] };
        let textStored = { revision: 0, items: [] };
        let lastSaved = null;
        const calls = [];
        const page = await browser.newPage({ viewport: { width, height: 900 } });
        page.setDefaultTimeout(8000);
        const errors = [];
        page.on("pageerror", (error) => errors.push(error.message));
        page.on("response", (response) => { if (response.status() >= 400) errors.push(`${response.status()} ${new URL(response.url()).pathname}`); });
        try {
            await page.route("**/point-rates-isolated-test*", (route) => route.fulfill({
                contentType: "text/html",
                body: harnessHTML,
            }));
            await page.route(`${viteOrigin}/api/**`, async (route) => {
                const req = route.request();
                const path = new URL(req.url()).pathname;
                calls.push(`${req.method()} ${path}`);
                if (path === "/api/points/estimate") {
                    const target = req.postDataJSON().targets[0];
                    const rate = stored.items.find((item) => item.modelKey === target.modelKey && item.resolution === `${target.parameters.vquality}p`);
                    const amount = rate ? rate.pointsPerSecond * Number(target.parameters.seconds) : null;
                    const label = amount === null ? "积分未配置" : `预览 ${amount} 积分`;
                    const text = amount === null ? "积分未配置；积分扣减尚未启用" : `积分预览 ${amount} 积分；积分扣减尚未启用`;
                    await route.fulfill({ json: { code: 0, data: { items: [{ amount, label, text, basis: "" }], summary: { amount: amount || 0, priced: rate ? 1 : 0, unknown: rate ? 0 : 1, text } } } });
                    return;
                }
                if (path === "/api/settings/text-point-rates") {
                    if (req.method() === "PUT") {
                        const requested = req.postDataJSON();
                        if (requested.revision !== textStored.revision) return route.fulfill({ status: 409, json: { code: 409, msg: "文本积分定价已被修改" } });
                        textStored = { revision: textStored.revision + 1, items: requested.items };
                    }
                    return route.fulfill({ json: { code: 0, data: textStored, msg: "ok" } });
                }
                if (path === "/api/settings/audio-point-rates") {
                    if (req.method() === "PUT") {
                        const requested = req.postDataJSON();
                        if (requested.revision !== audioStored.revision) {
                            await route.fulfill({ status: 409, json: { code: 409, msg: "配音积分定价已被修改" } });
                            return;
                        }
                        audioStored = { revision: audioStored.revision + 1, advancedPricingVersion: 1, items: requested.items };
                    }
                    await route.fulfill({ json: { code: 0, data: audioStored, msg: "ok" } });
                    return;
                }
                if (path === "/api/settings/image-point-rates") {
                    if (req.method() === "PUT") {
                        const requested = req.postDataJSON();
                        if (requested.revision !== imageStored.revision) {
                            await route.fulfill({ status: 409, json: { code: 409, msg: "图片积分定价已被修改" } });
                            return;
                        }
                        imageStored = { revision: imageStored.revision + 1, referencePricingVersion: 1, advancedPricingVersion: 1, items: requested.items };
                    }
                    await route.fulfill({ json: { code: 0, data: imageStored, msg: "ok" } });
                    return;
                }
                if (path === "/api/settings/point-rates" && req.method() === "PUT") {
                    lastSaved = req.postDataJSON();
                    if (lastSaved.revision !== stored.revision) {
                        await route.fulfill({ status: 409, json: { code: 409, msg: "积分定价已被修改，请重新加载" } });
                        return;
                    }
                    stored = { revision: stored.revision + 1, referencePricingVersion: 1, items: lastSaved.items };
                }
                await route.fulfill({ json: { code: 0, data: stored, msg: "ok" } });
            });
            await page.goto(`${viteOrigin}/point-rates-isolated-test?theme=${theme}`);
            await page.getByText("尚未设置积分定价。").waitFor();
            await page.getByLabel("选择视频模型").click();
            await page.getByTitle("fixture-video（测试渠道）").last().click();
            await page.getByRole("button", { name: "添加 480P / 720P 参考方案" }).click();
            assert.equal(await page.getByLabel("第 1 条每秒积分").inputValue(), "13");
            assert.equal(await page.getByLabel("第 2 条每秒积分").inputValue(), "27");
            assert.equal(Number(await page.getByLabel("第 1 条 API 成本").inputValue()), 0.25);
            assert.equal(Number(await page.getByLabel("第 2 条 API 成本").inputValue()), 0.55);
            await page.getByRole("checkbox", { name: "9:16 竖屏视频使用相同积分及 API 成本" }).nth(1).check();
            assert.equal(await page.getByRole("checkbox", { name: "无参考素材的有声视频使用相同积分及 API 成本（含已启用比例）" }).nth(1).isChecked(), false);
            await page.getByRole("checkbox", { name: "无参考素材的有声视频使用相同积分及 API 成本（含已启用比例）" }).nth(1).check();
            await page.getByRole("checkbox", { name: "参考图视频使用相同积分及 API 成本" }).nth(1).check();
            await page.getByRole("checkbox", { name: "参考视频使用相同积分及 API 成本" }).nth(1).check();
            await page.getByRole("checkbox", { name: "参考音频使用相同积分及 API 成本" }).nth(1).check();
            const savedResponse = page.waitForResponse((response) => new URL(response.url()).pathname === "/api/settings/point-rates" && response.request().method() === "PUT");
            await page.getByRole("button", { name: "保存定价" }).click();
            assert.equal((await savedResponse).status(), 200);
            assert.deepEqual(lastSaved.items, [
                { modelKey: "fixture::fixture-video", resolution: "480p", pointsPerSecond: 13, apiCostMicros: 250000, allowPortrait: false, allowGenerateAudio: false, allowImageReferences: false, allowVideoReferences: false, allowAudioReferences: false },
                { modelKey: "fixture::fixture-video", resolution: "720p", pointsPerSecond: 27, apiCostMicros: 550000, allowPortrait: true, allowGenerateAudio: true, allowImageReferences: true, allowVideoReferences: true, allowAudioReferences: true },
            ]);
            await page.getByRole("button", { name: "添加视频参考组合定价", exact: true }).nth(1).click();
            await page.getByLabel("第 2 条视频定价的第 1 项参考图数量").fill("2");
            await page.getByLabel("第 2 条视频定价的第 1 项参考视频数量").fill("1");
            await page.getByLabel("第 2 条视频定价的第 1 项参考音频数量").fill("1");
            await page.getByLabel("第 2 条视频定价的第 1 项组合每秒积分").fill("41");
            await page.getByLabel("第 2 条视频定价的第 1 项组合 API 成本").fill("0.83");
            const [savedCombination] = await Promise.all([
                page.waitForResponse(response => new URL(response.url()).pathname === "/api/settings/point-rates" && response.request().method() === "PUT"),
                page.getByRole("button", { name: "保存定价", exact: true }).click(),
            ]);
            assert.equal(savedCombination.status(), 200);
            assert.deepEqual(stored.items[1].referenceRates, [{ referenceImages: 2, referenceVideos: 1, referenceAudios: 1, generateAudio: true, pointsPerSecond: 41, apiCostMicros: 830000 }]);
            await page.getByRole("button", { name: "添加图片定价" }).click();
            await page.getByLabel("第 1 条图片模型").click();
            await page.getByTitle("fixture-image（测试渠道）").last().click();
            await page.getByLabel("第 1 条图片尺寸").fill("1024x1024");
            await page.getByLabel("第 1 条图片质量").fill("standard");
            await page.getByLabel("第 1 条每张积分").fill("8");
            await page.getByLabel("第 1 条图片 API 成本").fill("0.4");
            assert.equal(await page.getByRole("checkbox", { name: "单张参考图生图使用相同积分及 API 成本" }).isChecked(), false);
            await page.getByRole("checkbox", { name: "单张参考图生图使用相同积分及 API 成本" }).check();
            await page.getByRole("button", { name: "添加多参考图定价", exact: true }).click();
            assert.equal(await page.getByLabel("第 1 条图片定价的第 1 项参考图数量").inputValue(), "2");
            await page.getByLabel("第 1 条图片定价的第 1 项多参考图积分").fill("12");
            await page.getByLabel("第 1 条图片定价的第 1 项多参考图 API 成本").fill("0.7");
            const savedImage = page.waitForResponse(response => new URL(response.url()).pathname === "/api/settings/image-point-rates" && response.request().method() === "PUT");
            await page.getByRole("button", { name: "保存图片定价" }).click();
            assert.equal((await savedImage).status(), 200);
            assert.deepEqual(imageStored.items, [{ modelKey: "fixture::fixture-image", size: "1024x1024", quality: "standard", pointsPerImage: 8, apiCostMicros: 400000, allowReferenceImage: true, referenceRates: [{ referenceImages: 2, pointsPerImage: 12, apiCostMicros: 700000 }] }]);
            await page.getByRole("button", { name: "添加蒙版或透明背景定价", exact: true }).click();
            await page.getByLabel("第 1 条图片定价的第 1 项高级参数积分").fill("20");
            await page.getByLabel("第 1 条图片定价的第 1 项高级参数API 成本").fill("1.1");
            await page.getByRole("checkbox", { name: "第 1 条图片定价的第 1 项高级参数透明背景", exact: true }).check();
            const [savedAdvanced] = await Promise.all([
                page.waitForResponse(response => new URL(response.url()).pathname === "/api/settings/image-point-rates" && response.request().method() === "PUT", { timeout: 12000 }),
                page.getByRole("button", { name: "保存图片定价", exact: true }).click(),
            ]);
            assert.equal(savedAdvanced.status(), 200);
            assert.deepEqual(imageStored.items[0].advancedRates, [{ referenceImages: 1, hasMask: true, transparentBackground: true, pointsPerImage: 20, apiCostMicros: 1100000 }]);
            await page.getByRole("button", { name: "添加配音定价" }).click();
            await page.getByLabel("第 1 条配音模型").click();
            await page.getByTitle("fixture-speech（测试渠道）").last().click();
            await page.getByLabel("第 1 条配音音色").fill("alloy");
            await page.getByLabel("第 1 条配音积分").fill("1000");
            await page.getByLabel("第 1 条配音 API 成本").fill("0.2");
            const savedAudio = page.waitForResponse(response => new URL(response.url()).pathname === "/api/settings/audio-point-rates" && response.request().method() === "PUT");
            await page.getByRole("button", { name: "保存配音定价" }).click();
            assert.equal((await savedAudio).status(), 200);
            assert.deepEqual(audioStored.items, [{ modelKey: "fixture::fixture-speech", voice: "alloy", format: "mp3", pointsPerThousand: 1000, apiCostMicrosPerThousand: 200000 }]);
            await page.getByRole("button", { name: "添加配音参数组合定价" }).click();
            await page.getByRole("button", { name: "保存配音定价" }).click();
            await page.getByText("请完整填写配音模型、音色、格式、积分和 API 成本").waitFor({ state: "attached" });
            assert.equal(audioStored.revision, 1);
            await page.getByLabel("第 1 条配音定价的第 1 项语速").fill("1.5");
            await page.getByLabel("第 1 条配音定价的第 1 项音高").fill("2");
            await page.getByLabel("第 1 条配音定价的第 1 项音量").fill("0.8");
            await page.getByLabel("第 1 条配音定价的第 1 项积分").fill("2000");
            await page.getByLabel("第 1 条配音定价的第 1 项API 成本").fill("0.5");
            await page.getByRole("button", { name: "添加配音参数组合定价" }).click();
            await page.getByLabel("第 1 条配音定价的第 2 项参考音频数量").fill("2");
            await page.getByRole("checkbox", { name: "第 1 条配音定价的第 2 项使用基础定价" }).check();
            const savedAdvancedAudio = page.waitForResponse(response => new URL(response.url()).pathname === "/api/settings/audio-point-rates" && response.request().method() === "PUT");
            await page.getByRole("button", { name: "保存配音定价" }).click();
            assert.equal((await savedAdvancedAudio).status(), 200);
            assert.deepEqual(audioStored.items[0].advancedRates, [
                { audioSpeed: "1.5", audioPitch: "2", audioVolume: "0.8", referenceAudios: 1, samePrice: false, pointsPerThousand: 2000, apiCostMicrosPerThousand: 500000 },
                { audioSpeed: "1", audioPitch: "0", audioVolume: "1", referenceAudios: 2, samePrice: true },
            ]);
            await page.getByRole("button", { name: "添加文本定价" }).click();
            await page.getByRole("button", { name: "保存文本定价" }).click();
            await page.getByText("请选择文本模型并填写每次积分和输出上限").waitFor({ state: "attached" });
            assert.equal(textStored.revision, 0);
            await page.getByLabel("第 1 条文本模型").click();
            assert.equal(await page.getByTitle("fixture-response（测试渠道）").count(), 0);
            await page.getByTitle("fixture-text（测试渠道）").last().click();
            await page.getByLabel("第 1 条文本积分").fill("0");
            await page.getByLabel("第 1 条文本输出上限").fill("2048");
            const savedText = page.waitForResponse(response => new URL(response.url()).pathname === "/api/settings/text-point-rates" && response.request().method() === "PUT");
            await page.getByRole("button", { name: "保存文本定价" }).click();
            assert.equal((await savedText).status(), 200);
            assert.deepEqual(textStored.items, [{ modelKey: "fixture::fixture-text", pointsPerCall: 0, maxOutputTokens: 2048 }]);
            await page.reload();
            await page.getByLabel("第 2 条每秒积分").waitFor();
            assert.equal(await page.getByLabel("第 2 条每秒积分").inputValue(), "27");
            assert.equal(await page.getByLabel("第 2 条视频定价的第 1 项参考图数量").inputValue(), "2");
            assert.equal(await page.getByLabel("第 2 条视频定价的第 1 项组合每秒积分").inputValue(), "41");
            assert.equal(Number(await page.getByLabel("第 2 条视频定价的第 1 项组合 API 成本").inputValue()), 0.83);
            assert.equal(await page.getByRole("checkbox", { name: "9:16 竖屏视频使用相同积分及 API 成本" }).nth(0).isChecked(), false);
            assert.equal(await page.getByRole("checkbox", { name: "9:16 竖屏视频使用相同积分及 API 成本" }).nth(1).isChecked(), true);
            assert.equal(await page.getByRole("checkbox", { name: "无参考素材的有声视频使用相同积分及 API 成本（含已启用比例）" }).nth(1).isChecked(), true);
            assert.equal(await page.getByRole("checkbox", { name: "参考图视频使用相同积分及 API 成本" }).nth(1).isChecked(), true);
            assert.equal(await page.getByRole("checkbox", { name: "参考视频使用相同积分及 API 成本" }).nth(1).isChecked(), true);
            assert.equal(await page.getByRole("checkbox", { name: "参考音频使用相同积分及 API 成本" }).nth(1).isChecked(), true);
            assert.equal(await page.getByLabel("第 1 条图片尺寸").inputValue(), "1024x1024");
            assert.equal(await page.getByLabel("第 1 条图片质量").inputValue(), "standard");
            assert.equal(await page.getByRole("checkbox", { name: "单张参考图生图使用相同积分及 API 成本" }).isChecked(), true);
            assert.equal(await page.getByLabel("第 1 条每张积分").inputValue(), "8");
            assert.equal(await page.getByLabel("第 1 条图片定价的第 1 项多参考图积分").inputValue(), "12");
            assert.equal(await page.getByLabel("第 1 条图片定价的第 1 项参考图数量").inputValue(), "2");
            assert.equal(await page.getByLabel("第 1 条图片定价的第 1 项高级参数积分").inputValue(), "20");
            assert.equal(await page.getByRole("checkbox", { name: "第 1 条图片定价的第 1 项高级参数局部重绘蒙版", exact: true }).isChecked(), true);
            assert.equal(await page.getByRole("checkbox", { name: "第 1 条图片定价的第 1 项高级参数透明背景", exact: true }).isChecked(), true);
            assert.equal(await page.getByLabel("第 1 条配音音色").inputValue(), "alloy");
            assert.equal(await page.getByLabel("第 1 条配音积分").inputValue(), "1000");
            assert.equal(await page.getByLabel("第 1 条配音定价的第 1 项语速").inputValue(), "1.5");
            assert.equal(await page.getByLabel("第 1 条配音定价的第 1 项积分").inputValue(), "2000");
            assert.equal(await page.getByRole("checkbox", { name: "第 1 条配音定价的第 2 项使用基础定价" }).isChecked(), true);
            assert.equal(await page.getByLabel("第 1 条文本积分").inputValue(), "0");
            assert.equal(await page.getByLabel("第 1 条文本输出上限").inputValue(), "2048");
            await page.getByTestId("generation-cost-badge").getByText("预览 195 积分").waitFor();
            await page.getByRole("button", { name: "切换 720P" }).click();
            await page.getByTestId("generation-cost-badge").getByText("预览 405 积分").waitFor();
            assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
        } catch (error) {
            throw new Error(`${error.message}; browser errors: ${errors.join(", ")}; requests: ${calls.join(", ")}`, { cause: error });
        } finally {
            await page.close();
        }
    });
}

const conflictCases = [
    { kind: "视频", path: "/api/settings/point-rates", save: "保存定价", field: "第 1 条每秒积分", detail: "第 1 条视频定价的第 1 项组合每秒积分", priceKey: "pointsPerSecond", item: { modelKey: "fixture::fixture-video", resolution: "480p", pointsPerSecond: 13, apiCostMicros: 250000, allowPortrait: false, allowGenerateAudio: false, allowImageReferences: false, allowVideoReferences: false, allowAudioReferences: false, referenceRates: [{ referenceImages: 2, referenceVideos: 1, referenceAudios: 0, generateAudio: false, pointsPerSecond: 27, apiCostMicros: 550000 }] } },
    { kind: "图片", path: "/api/settings/image-point-rates", save: "保存图片定价", field: "第 1 条每张积分", detail: "第 1 条图片定价的第 1 项高级参数积分", priceKey: "pointsPerImage", item: { modelKey: "fixture::fixture-image", size: "1024x1024", quality: "standard", pointsPerImage: 8, apiCostMicros: 400000, allowReferenceImage: false, referenceRates: [], advancedRates: [{ referenceImages: 1, hasMask: true, transparentBackground: false, pointsPerImage: 20, apiCostMicros: 1000000 }] } },
    { kind: "配音", path: "/api/settings/audio-point-rates", save: "保存配音定价", field: "第 1 条配音积分", detail: "第 1 条配音定价的第 1 项积分", priceKey: "pointsPerThousand", item: { modelKey: "fixture::fixture-speech", voice: "alloy", format: "mp3", pointsPerThousand: 1000, apiCostMicrosPerThousand: 200000, advancedRates: [{ audioSpeed: "1.5", audioPitch: "0", audioVolume: "1", referenceAudios: 0, samePrice: false, pointsPerThousand: 2000, apiCostMicrosPerThousand: 300000 }] } },
    { kind: "文本", path: "/api/settings/text-point-rates", save: "保存文本定价", field: "第 1 条文本积分", detail: "第 1 条文本输出上限", priceKey: "pointsPerCall", item: { modelKey: "fixture::fixture-text", pointsPerCall: 5, maxOutputTokens: 2048 } },
];

for (const [theme, width] of [["light", 1280], ["dark", 375]]) {
    for (const scenario of conflictCases) {
        test(`${theme} ${width}px：${scenario.kind}版本冲突保留草稿，确认重读后主动保存`, { skip: !viteOrigin, timeout: 30000 }, async () => {
            const stored = Object.fromEntries(conflictCases.map(value => [value.path, { revision: 10, referencePricingVersion: 1, advancedPricingVersion: 1, items: [structuredClone(value.item)] }]));
            const gets = Object.fromEntries(conflictCases.map(value => [value.path, 0]));
            const puts = [];
            const errors = [];
            let failReload = false;
            const context = await browser.newContext({ viewport: { width, height: 900 }, serviceWorkers: "block" });
            context.setDefaultTimeout(8000);
            try {
                await context.route("**/*", async route => {
                    const request = route.request();
                    const url = new URL(request.url());
                    if (url.origin !== new URL(viteOrigin).origin) {
                        errors.push(`Blocked external request: ${url.origin}`);
                        return route.abort();
                    }
                    if (url.pathname === "/point-rates-isolated-test") return route.fulfill({ contentType: "text/html", body: harnessHTML });
                    if (stored[url.pathname]) {
                        if (request.method() === "GET") {
                            gets[url.pathname]++;
                            if (url.pathname === scenario.path && failReload) {
                                failReload = false;
                                return route.fulfill({ status: 503, json: { code: 503, msg: "mock reload unavailable" } });
                            }
                        } else if (request.method() === "PUT") {
                            const payload = request.postDataJSON();
                            puts.push({ path: url.pathname, ...payload });
                            if (payload.revision !== stored[url.pathname].revision) {
                                return route.fulfill({ status: 409, json: { code: 409, msg: "mock concurrent write" } });
                            }
                            stored[url.pathname] = { ...stored[url.pathname], revision: payload.revision + 1, items: payload.items };
                        } else {
                            errors.push(`Unexpected method: ${request.method()}`);
                            return route.abort();
                        }
                        return route.fulfill({ json: { code: 0, data: stored[url.pathname], msg: "ok" } });
                    }
                    if (url.pathname === "/api/points/estimate") return route.fulfill({ json: { code: 0, data: { items: [], summary: { amount: 0, priced: 0, unknown: 1, text: "mock estimate" } }, msg: "ok" } });
                    if (url.pathname.startsWith("/api/")) {
                        errors.push(`Blocked unexpected API: ${url.pathname}`);
                        return route.abort();
                    }
                    return route.continue();
                });
                const [first, second] = await Promise.all([context.newPage(), context.newPage()]);
                for (const page of [first, second]) page.on("pageerror", error => errors.push(error.message));
                await Promise.all([first, second].map(async page => {
                    await page.goto(`${viteOrigin}/point-rates-isolated-test?theme=${theme}`);
                    // Wait for all three independent sections, not just the tested section.
                    for (const value of conflictCases) await page.getByLabel(value.detail, { exact: true }).waitFor();
                    await page.getByRole("button", { name: scenario.save, exact: true }).waitFor();
                }));
                const initialGets = { ...gets };
                const response = (page, method) => page.waitForResponse(value => new URL(value.url()).pathname === scenario.path && value.request().method() === method);
                const save = second.getByRole("button", { name: scenario.save, exact: true });
                await first.getByLabel(scenario.field, { exact: true }).fill("21");
                await first.getByLabel(scenario.detail, { exact: true }).fill("66");
                const savedFirst = response(first, "PUT");
                await first.getByRole("button", { name: scenario.save, exact: true }).click();
                assert.equal((await savedFirst).status(), 200);
                await second.getByLabel(scenario.field, { exact: true }).fill("39");
                await second.getByLabel(scenario.detail, { exact: true }).fill("77");
                const conflicted = response(second, "PUT");
                await save.click();
                assert.equal((await conflicted).status(), 409);
                await second.getByText("定价版本冲突，当前草稿已保留", { exact: true }).waitFor();
                assert.equal(await save.isDisabled(), true);
                const assertDraft = async () => {
                    assert.equal(await second.getByLabel(scenario.field, { exact: true }).inputValue(), "39");
                    assert.equal(await second.getByLabel(scenario.detail, { exact: true }).inputValue(), "77");
                };
                await assertDraft();
                assert.equal(gets[scenario.path], initialGets[scenario.path], "409 must not automatically reload");
                assert.equal(puts.length, 2, "409 must not automatically retry");
                const reload = second.getByRole("button", { name: "重新读取服务器价格", exact: true });
                await reload.click();
                const dialog = second.getByRole("dialog");
                await dialog.getByText(/确认后会用服务器最新价格替换当前草稿/).waitFor();
                assert.equal(gets[scenario.path], initialGets[scenario.path], "opening confirmation must not fetch");
                assert.equal(await second.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
                await dialog.getByRole("button", { name: "保留草稿", exact: true }).click();
                await dialog.waitFor({ state: "hidden" });
                await assertDraft();
                assert.equal(gets[scenario.path], initialGets[scenario.path], "cancel must not fetch");
                assert.equal(puts.length, 2, "cancel must not write");

                failReload = true;
                await reload.click();
                const failedRead = response(second, "GET");
                await dialog.getByRole("button", { name: "替换草稿并重新读取", exact: true }).click();
                assert.equal((await failedRead).status(), 503);
                await second.getByText("mock reload unavailable", { exact: true }).waitFor();
                await assertDraft();
                assert.equal(await save.isDisabled(), true);
                assert.equal(puts.length, 2, "failed reload must not write");
                // Even the load-error retry must still confirm replacement of the draft.
                await second.getByRole("button", { name: "重新加载", exact: true }).click();
                await dialog.waitFor();
                assert.equal(gets[scenario.path], initialGets[scenario.path] + 1);
                const reloaded = response(second, "GET");
                await dialog.getByRole("button", { name: "替换草稿并重新读取", exact: true }).click();
                assert.equal((await reloaded).status(), 200);
                await second.getByText("已读取服务器最新价格，请核对后主动保存", { exact: true }).waitFor();
                assert.equal(await second.getByLabel(scenario.field, { exact: true }).inputValue(), "21");
                assert.equal(await second.getByLabel(scenario.detail, { exact: true }).inputValue(), "66");
                assert.equal(await save.isEnabled(), true);
                assert.equal(puts.length, 2, "successful reload must not save automatically");
                assert.equal(gets[scenario.path], initialGets[scenario.path] + 2);
                for (const value of conflictCases.filter(value => value.path !== scenario.path)) assert.equal(gets[value.path], initialGets[value.path], "reload must stay in its own section");
                await second.getByLabel(scenario.field, { exact: true }).fill("31");
                const savedSecond = response(second, "PUT");
                await save.click();
                assert.equal((await savedSecond).status(), 200);
                await second.getByText("已读取服务器最新价格，请核对后主动保存", { exact: true }).waitFor({ state: "hidden" });
                assert.deepEqual(puts.map(value => value.revision), [10, 10, 11]);
                assert.equal(stored[scenario.path].revision, 12);
                assert.equal(stored[scenario.path].items[0][scenario.priceKey], 31);
                assert.equal(await second.getByText("定价版本冲突，当前草稿已保留", { exact: true }).count(), 0);
                assert.deepEqual(errors, []);
            } finally { await context.close(); }
        });
    }
}

test("旧服务隐藏配音高级组合定价", { skip: !viteOrigin, timeout: 30000 }, async () => {
    let saved;
    const page = await browser.newPage();
    page.setDefaultTimeout(8000);
    try {
        await page.route("**/point-rates-isolated-test*", route => route.fulfill({ contentType: "text/html", body: harnessHTML }));
        await page.route(`${viteOrigin}/api/**`, async route => {
            const request = route.request();
            const path = new URL(request.url()).pathname;
            if (path === "/api/settings/audio-point-rates") {
                if (request.method() === "PUT") saved = request.postDataJSON();
                return route.fulfill({ json: { code: 0, data: { revision: saved ? 2 : 1, items: saved?.items || [{ modelKey: "fixture::fixture-speech", voice: "alloy", format: "mp3", pointsPerThousand: 1000, apiCostMicrosPerThousand: 200000 }] }, msg: "ok" } });
            }
            return route.fulfill({ json: { code: 0, data: { revision: 0, items: [] }, msg: "ok" } });
        });
        await page.goto(`${viteOrigin}/point-rates-isolated-test?theme=light`);
        await page.getByLabel("第 1 条配音音色").waitFor();
        assert.equal(await page.getByRole("button", { name: "添加配音参数组合定价" }).count(), 0);
        const response = page.waitForResponse(value => new URL(value.url()).pathname === "/api/settings/audio-point-rates" && value.request().method() === "PUT");
        await page.getByRole("button", { name: "保存配音定价" }).click();
        assert.equal((await response).status(), 200);
        assert.equal(saved.items[0].advancedRates, undefined);
    } finally { await page.close(); }
});

test("真实本地接口保存并重新读取媒体定价", { skip: !viteOrigin || !liveBackend, timeout: 30000 }, async () => {
    const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
    page.setDefaultTimeout(8000);
    const errors = [];
    page.on("pageerror", error => errors.push(error.message));
    try {
        await page.route("**/point-rates-isolated-test*", route => route.fulfill({ contentType: "text/html", body: harnessHTML }));
        await page.route(`${viteOrigin}/api/**`, async route => {
            const request = route.request();
            const original = new URL(request.url());
            const headers = { ...request.headers() };
            delete headers.origin;
            delete headers.host;
            const response = await route.fetch({ url: `${liveBackend}${original.pathname}${original.search}`, headers });
            await route.fulfill({ response });
        });
        await page.goto(`${viteOrigin}/point-rates-isolated-test?theme=light`);
        await page.getByText("尚未设置积分定价。").waitFor();
        await page.getByLabel("选择视频模型").click();
        await page.getByTitle("fixture-video（测试渠道）").last().click();
        await page.getByRole("button", { name: "添加 480P / 720P 参考方案" }).click();
        for (const name of ["9:16 竖屏视频使用相同积分及 API 成本", "无参考素材的有声视频使用相同积分及 API 成本（含已启用比例）", "参考图视频使用相同积分及 API 成本", "参考视频使用相同积分及 API 成本", "参考音频使用相同积分及 API 成本"]) {
            await page.getByRole("checkbox", { name }).nth(1).check();
        }
        const saved = page.waitForResponse(response => new URL(response.url()).pathname === "/api/settings/point-rates" && response.request().method() === "PUT");
        await page.getByRole("button", { name: "保存定价" }).click();
        assert.equal((await saved).status(), 200);
        await page.getByRole("button", { name: "添加图片定价" }).click();
        await page.getByLabel("第 1 条图片模型").click();
        await page.getByTitle("fixture-image（测试渠道）").last().click();
        await page.getByLabel("第 1 条图片尺寸").fill("1024x1024");
        await page.getByLabel("第 1 条图片质量").fill("standard");
        await page.getByLabel("第 1 条每张积分").fill("8");
        await page.getByLabel("第 1 条图片 API 成本").fill("0.4");
        const savedImage = page.waitForResponse(response => new URL(response.url()).pathname === "/api/settings/image-point-rates" && response.request().method() === "PUT");
        await page.getByRole("button", { name: "保存图片定价" }).click();
        assert.equal((await savedImage).status(), 200);
        await page.getByRole("button", { name: "添加配音定价" }).click();
        await page.getByLabel("第 1 条配音模型").click();
        await page.getByTitle("fixture-speech（测试渠道）").last().click();
        await page.getByLabel("第 1 条配音音色").fill("alloy");
        await page.getByLabel("第 1 条配音积分").fill("1000");
        await page.getByLabel("第 1 条配音 API 成本").fill("0.2");
        const savedAudio = page.waitForResponse(response => new URL(response.url()).pathname === "/api/settings/audio-point-rates" && response.request().method() === "PUT");
        await page.getByRole("button", { name: "保存配音定价" }).click();
        assert.equal((await savedAudio).status(), 200);
        await page.reload();
        await page.getByLabel("第 2 条每秒积分").waitFor();
        for (const name of ["9:16 竖屏视频使用相同积分及 API 成本", "无参考素材的有声视频使用相同积分及 API 成本（含已启用比例）", "参考图视频使用相同积分及 API 成本", "参考视频使用相同积分及 API 成本", "参考音频使用相同积分及 API 成本"]) {
            assert.equal(await page.getByRole("checkbox", { name }).nth(0).isChecked(), false);
            assert.equal(await page.getByRole("checkbox", { name }).nth(1).isChecked(), true);
        }
        assert.equal(await page.getByLabel("第 1 条图片尺寸").inputValue(), "1024x1024");
        assert.equal(await page.getByLabel("第 1 条图片质量").inputValue(), "standard");
        assert.equal(await page.getByLabel("第 1 条每张积分").inputValue(), "8");
        assert.equal(await page.getByLabel("第 1 条配音音色").inputValue(), "alloy");
        assert.equal(await page.getByLabel("第 1 条配音积分").inputValue(), "1000");
        assert.deepEqual(errors, []);
    } finally {
        await page.close();
    }
});
