import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { createServer } from "vite";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

test("nested frame controls and drops follow the hierarchy after node reordering", { timeout: 120000 }, async () => {
    const sandbox = await mkdtemp(path.join(tmpdir(), "beeftv-nested-order-"));
    const vite = await createServer({ root, configFile: false, envDir: sandbox, cacheDir: path.join(sandbox, "vite-cache"), envPrefix: "SYNTHETIC_FIXTURE_", resolve: { alias: { "@": path.join(root, "src") } }, server: { host: "127.0.0.1", port: 0, watch: { ignored: ["**/*"] } }, logLevel: "silent" });
    let browser;
    try {
        await vite.listen();
        const origin = `http://127.0.0.1:${vite.httpServer.address().port}`;
        browser = await chromium.launch({ headless: true });
        const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
        const errors = [];
        page.on("pageerror", (error) => errors.push(error.message));
        await page.route("**/*", (route) => {
            const url = new URL(route.request().url());
            if (url.origin !== origin) return route.abort();
            if (url.pathname === "/fixture") return route.fulfill({ contentType: "text/html", body: '<!doctype html><html><head><meta charset="utf-8"></head><body><div id="root"></div><script type="module" src="/test/fixtures/canvas-nested-order-harness.tsx"></script></body></html>' });
            return route.continue();
        });
        await page.goto(`${origin}/fixture`);
        await page.locator('[data-node-id="text"]').waitFor();
        const outer = page.locator('[data-node-id="outer"]');
        const inner = page.locator('[data-node-id="group"]');
        assert.equal(await page.evaluate(() => Boolean(document.querySelector('[data-node-id="outer"]').compareDocumentPosition(document.querySelector('[data-node-id="group"]')) & Node.DOCUMENT_POSITION_FOLLOWING)), true);

        await inner.getByRole("button", { name: "折叠背板" }).click();
        await page.waitForFunction(() => !window.nestedState().visible.includes("text"));
        assert.deepEqual((await page.evaluate(() => window.nestedState())).connections, [{ from: "group", to: "external" }]);
        await inner.getByRole("button", { name: "展开背板" }).click();
        await page.waitForFunction(() => window.nestedState().visible.includes("text"));

        async function dragText(dx, dy, expectedParent) {
            const box = await page.locator('[data-node-id="text"]').boundingBox();
            assert(box);
            const x = box.x + box.width / 2;
            const y = box.y + 20;
            await page.mouse.move(x, y);
            await page.mouse.down();
            await page.mouse.move(x + dx, y + dy, { steps: 5 });
            await page.mouse.up();
            await page.waitForFunction((expected) => window.nestedState().nodes.find((node) => node.id === "text").parentId === expected, expectedParent);
        }
        await dragText(300, 200, "outer");
        await dragText(-300, -200, "group");
        await outer.getByRole("button", { name: "折叠背板" }).click();
        await page.waitForFunction(() => !window.nestedState().visible.includes("group"));
        assert.deepEqual((await page.evaluate(() => window.nestedState())).connections, [{ from: "outer", to: "external" }]);
        assert.deepEqual(errors, []);
    } finally {
        if (browser) await browser.close();
        await vite.close();
        await rm(sandbox, { recursive: true, force: true });
    }
});
