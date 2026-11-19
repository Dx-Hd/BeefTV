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

test("concurrent windows recover the original points grant", { timeout: 120000 }, async () => {
    const sandbox = await mkdtemp(path.join(tmpdir(), "team-points-journal-"));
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
        const context = await browser.newContext();
        let balance = 0;
        const operations = new Map();
        const calls = [];
        let receivedFirst;
        const firstSeen = new Promise((resolve) => { receivedFirst = resolve; });
        let releaseFirst;
        const firstGate = new Promise((resolve) => { releaseFirst = resolve; });
        const errors = [];
        await context.route("**/*", async (route) => {
            const request = route.request();
            const url = new URL(request.url());
            if (url.origin !== origin) return route.abort();
            if (url.pathname === "/fixture") return route.fulfill({ contentType: "text/html", body: '<!doctype html><html><head><meta charset="utf-8"></head><body><div id="root"></div><script type="module" src="/test/fixtures/team-pane-harness.tsx"></script></body></html>' });
            if (!url.pathname.startsWith("/api/")) return route.continue();
            let result;
            if (url.pathname === "/api/team-entry") result = { enabled: true, pageAvailable: true, secure: false };
            else if (url.pathname === "/api/teams") result = [{ id: "team-fixture", name: "测试团队", createdAt: "2026-01-01T00:00:00Z" }];
            else if (url.pathname.endsWith("/members") || url.pathname.endsWith("/invitations") || url.pathname.endsWith("/points/usage") || url.pathname.endsWith("/generation-costs")) result = [];
            else if (url.pathname.endsWith("/groups")) result = { groups: [], members: [] };
            else if (url.pathname.endsWith("/points/grants") && request.method() === "POST") {
                const input = request.postDataJSON();
                calls.push(input);
                if (!operations.has(input.operationId)) { operations.set(input.operationId, input.amount); balance += input.amount; }
                if (calls.length === 1) {
                    receivedFirst();
                    await firstGate;
                    return route.abort("connectionreset");
                }
                result = { account: { teamId: "team-fixture", balance } };
            } else if (url.pathname.endsWith("/points")) result = { account: { teamId: "team-fixture", balance }, events: [] };
            else { errors.push(`unexpected API ${request.method()} ${url.pathname}`); return route.fulfill({ status: 404, json: { code: 404, msg: "unknown" } }); }
            return route.fulfill({ json: { code: 0, data: result, msg: "ok" } });
        });
        const first = await context.newPage();
        const second = await context.newPage();
        first.on("pageerror", (error) => errors.push(error.message));
        second.on("pageerror", (error) => errors.push(error.message));
        await Promise.all([first.goto(`${origin}/fixture`), second.goto(`${origin}/fixture`)]);
        for (const page of [first, second]) {
            await page.getByText("当前余额：0 积分").waitFor();
            await page.getByLabel("发放积分").waitFor({ state: "visible" });
        }
        await first.getByLabel("发放积分").fill("500");
        await second.getByLabel("发放积分").fill("700");
        await first.getByRole("button", { name: "发放积分" }).click();
        await firstSeen;
        await second.getByRole("button", { name: "发放积分" }).click();
        releaseFirst();
        await first.getByText(/上次发放结果待确认/).waitFor();
        await second.getByText(/另一个窗口有未确认的积分发放/).waitFor();
        assert.equal(calls.length, 1);
        assert.equal(await second.getByLabel("发放积分").inputValue(), "500");
        await second.getByRole("button", { name: "核对并重试" }).click();
        await second.getByText("当前余额：500 积分").waitFor();
        assert.equal(calls.length, 2);
        assert.equal(calls[0].operationId, calls[1].operationId);
        await first.getByRole("button", { name: "核对并重试" }).click();
        await first.getByText("当前余额：500 积分").waitFor();
        assert.equal(calls.length, 3);
        assert.equal(calls[0].operationId, calls[2].operationId);
        assert.equal(operations.size, 1);
        assert.equal(balance, 500);
        assert.deepEqual(errors, []);
        await context.close();
    } finally {
        if (browser) await browser.close();
        await vite.close();
        await rm(sandbox, { recursive: true, force: true });
    }
});
