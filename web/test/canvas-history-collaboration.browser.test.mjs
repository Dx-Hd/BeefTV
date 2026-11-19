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

test("shared canvas history preserves external changes and pending edits", { timeout: 120000 }, async () => {
    const sandbox = await mkdtemp(path.join(tmpdir(), "canvas-history-collaboration-"));
    const port = await new Promise((resolve, reject) => {
        const probe = createNetServer();
        probe.once("error", reject);
        probe.listen(0, "127.0.0.1", () => { const selected = probe.address().port; probe.close((error) => error ? reject(error) : resolve(selected)); });
    });
    const vite = await createServer({ root, configFile: false, envDir: sandbox, cacheDir: path.join(sandbox, "vite-cache"), envPrefix: "SYNTHETIC_FIXTURE_", resolve: { alias: { "@": path.join(root, "src") } }, esbuild: { jsx: "automatic" }, server: { host: "127.0.0.1", port, strictPort: true, watch: { ignored: ["**/*"] } }, logLevel: "silent" });
    let browser;
    try {
        await vite.listen();
        const origin = `http://127.0.0.1:${vite.httpServer.address().port}`;
        browser = await chromium.launch({ headless: true });
        const page = await browser.newPage();
        const errors = [];
        page.on("pageerror", (error) => errors.push(error.message));
        await page.route("**/*", async (route) => {
            const url = new URL(route.request().url());
            if (url.origin !== origin) return route.abort();
            if (url.pathname === "/fixture") return route.fulfill({ contentType: "text/html", body: '<!doctype html><html><head><meta charset="utf-8"></head><body><div id="root"></div><script type="module" src="/test/fixtures/canvas-history-collaboration-harness.tsx"></script></body></html>' });
            return route.continue();
        });
        const state = async () => JSON.parse(await page.locator("#state").innerText());
        const addLocal = async () => {
            await page.goto(`${origin}/fixture`);
            await page.getByRole("button", { name: "本地添加" }).click();
            await page.waitForFunction(() => JSON.parse(document.querySelector("#state").textContent).history.canUndo);
        };
        await addLocal();
        await page.getByRole("button", { name: "远程添加" }).click();
        await page.getByRole("button", { name: "后续编辑" }).click();
        await page.getByRole("button", { name: "撤销" }).click();
        await page.waitForFunction(() => JSON.parse(document.querySelector("#state").textContent).nodes[0].title !== "后续编辑");
        assert.deepEqual((await state()).nodes.map(({ id }) => id), ["base", "local", "remote"]);
        await page.getByRole("button", { name: "撤销" }).click();
        await page.waitForFunction(() => JSON.parse(document.querySelector("#state").textContent).nodes.length === 2);
        assert.deepEqual((await state()).nodes.map(({ id }) => id), ["base", "remote"]);
        await page.getByRole("button", { name: "重做" }).click();
        await page.waitForFunction(() => JSON.parse(document.querySelector("#state").textContent).nodes.length === 3);
        assert.deepEqual(new Set((await state()).nodes.map(({ id }) => id)), new Set(["base", "local", "remote"]));

        await addLocal();
        await page.getByRole("button", { name: "远程修改" }).click();
        await page.getByRole("button", { name: "撤销" }).click();
        await page.getByText("画布已被其他操作修改，无法安全撤销这一步").waitFor();
        assert.equal((await state()).nodes.find(({ id }) => id === "local").title, "远程修改");

        await addLocal();
        await page.getByRole("button", { name: "远程连接" }).click();
        await page.getByRole("button", { name: "撤销" }).click();
        await page.getByText("画布已被其他操作修改，无法安全撤销这一步").waitFor();
        assert.deepEqual((await state()).connections, ["remote-edge"]);
        assert.deepEqual(errors, []);
    } finally {
        if (browser) await browser.close();
        await vite.close();
        await rm(sandbox, { recursive: true, force: true });
    }
});
