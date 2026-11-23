import { after, before, test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const viteOrigin = process.env.POINT_RATES_VITE_URL;
let browser;
before(async () => { if (viteOrigin) browser = await chromium.launch({ headless: true }); });
after(async () => { await browser?.close(); });

for (const width of [1280, 375]) {
    test(`积分卡片和历史报价 ${width}px`, { skip: !viteOrigin, timeout: 30000 }, async () => {
        const page = await browser.newPage({ viewport: { width, height: 900 } });
        const errors = [];
        page.on("pageerror", error => errors.push(error.message));
        try {
            await page.route("**/point-display-isolated-test*", route => route.fulfill({
                contentType: "text/html",
                body: `<!doctype html><html><meta name="viewport" content="width=device-width"><link rel="stylesheet" href="/src/styles/globals.css"><link rel="stylesheet" href="/src/styles/workspace-product.css"><body class="app-product-overlays app-user-overlays"><div id="root"></div><script type="module">import RefreshRuntime from '/@react-refresh'; RefreshRuntime.injectIntoGlobalHook(window); window.$RefreshReg$ = () => {}; window.$RefreshSig$ = () => type => type; window.__vite_plugin_react_preamble_installed__ = true; import('/test/fixtures/point-display-harness.tsx');</script></body></html>`,
            }));
            await page.route(`${viteOrigin}/api/**`, route => route.fulfill({ json: { code: 0, data: {}, msg: "ok" } }));
            await page.goto(`${viteOrigin}/point-display-isolated-test`);
            await page.getByText("积分预览 405 积分").waitFor();
            assert.doesNotMatch(await page.locator("body").innerText(), /¥|￥|\$|CNY/);
            await page.getByRole("button", { name: "切换历史方案" }).click();
            await page.getByText("积分暂不可用").waitFor();
            assert.doesNotMatch(await page.locator("body").innerText(), /¥|￥|\$|CNY/);
            assert.deepEqual(errors, []);
        } finally {
            await page.close();
        }
    });
}
