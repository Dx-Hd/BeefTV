import assert from "node:assert/strict";
import { resolve } from "node:path";
import { test } from "node:test";
import { chromium } from "playwright";
import react from "@vitejs/plugin-react";
import { build } from "vite";

// Compile this page in memory and intercept every request. No development server,
// account, user clipboard, external client, or real model is involved.
test("hosted MCP manual grants require a ticket and a real use receipt", { timeout: 90000 }, async () => {
    const root = resolve(import.meta.dirname, "..");
    const bundle = await build({
        root, configFile: false, logLevel: "error", envFile: false, plugins: [react()],
        resolve: { alias: { "@": resolve(root, "src") } },
        define: { "import.meta.env.VITE_CANVAS_BACKEND_URL": JSON.stringify("/api") },
        build: { write: false, minify: false, rolldownOptions: { input: resolve(root, "test/agent-clients-harness.tsx") } },
    });
    const assets = new Map<string, string | Uint8Array>();
    let html = '<meta charset="utf-8"><div id="root"></div>';
    for (const result of Array.isArray(bundle) ? bundle : [bundle]) {
        if (!("output" in result)) continue;
        for (const entry of result.output) {
            const path = "/" + entry.fileName;
            assets.set(path, entry.type === "chunk" ? entry.code : entry.source);
            if (entry.type === "chunk" && entry.isEntry) html += '<script type="module" src="' + path + '"></script>';
            if (path.endsWith(".css")) html += '<link rel="stylesheet" href="' + path + '">';
        }
    }
    const browser = await chromium.launch({ executablePath: process.env.CHROME_PATH || chromium.executablePath(), headless: true });
    const page = await browser.newPage({ viewport: { width: 1200, height: 850 } });
    page.setDefaultTimeout(6000);
    await page.addInitScript(() => {
        Object.defineProperty(navigator, "clipboard", { value: { writeText: async (text: string) => { (window as any).copiedConfig = text; } } });
        document.execCommand = () => false;
    });
    const origin = "https://workspace.invalid";
    const secret = "temporary-mcp-test-token";
    const calls: string[] = [];
    const logs: string[] = [];
    const submitted: unknown[] = [];
    const clients: Array<{ id: string; kind: string; mode: string; lastUsedAt: string | null; createdAt: string }> = [];
    page.on("console", message => logs.push(message.text()));
    page.on("pageerror", error => logs.push(error.message));
    await page.route("**/*", async route => {
        const req = route.request();
        const url = new URL(req.url());
        if (url.origin !== origin) return route.abort();
        if (url.pathname === "/agents") return route.fulfill({ contentType: "text/html", body: html });
        const asset = assets.get(url.pathname);
        if (asset !== undefined) return route.fulfill({ contentType: url.pathname.endsWith(".css") ? "text/css" : "application/javascript", body: typeof asset === "string" ? asset : Buffer.from(asset) });
        const ok = (data: unknown) => route.fulfill({ json: { code: 0, msg: "ok", data } });
        calls.push(url.href);
        if (url.pathname === "/api/assistant/ui-session") return ok({ token: "ui-grant", expiresAt: new Date(Date.now() + 300000).toISOString() });
        assert.equal(req.headers()["x-beeftv-ui-session"], "ui-grant");
        if (url.pathname === "/api/agent-clients" && req.method() === "GET") {
            return ok({ clients, cli: { path: "beeftv-mcp", available: true, installCommand: "", requiresLocalInstall: true } });
        }
        if (url.pathname === "/api/agent-clients" && req.method() === "POST") {
            const body = req.postDataJSON();
            submitted.push(body);
            const client = { id: "r" + submitted.length, kind: body.kind, mode: body.mode, lastUsedAt: null, createdAt: new Date().toISOString() };
            clients.push(client);
            const config = { command: "beeftv-mcp", args: ["--api-base", origin + "/api", "--client-id", client.id], env: { BEEFTV_CLIENT_TOKEN: secret } };
            return ok({ client, token: secret, setup: { kind: body.kind, title: "接入", json: JSON.stringify({ mcpServers: { beefTV: config } }) } });
        }
        if (url.pathname === "/api/agent-clients/r1" && req.method() === "DELETE") {
            clients.splice(0, 1);
            return ok({ revoked: true });
        }
        return route.abort();
    });
    try {
        await page.goto(origin + "/agents");
        await page.getByText("暂无访问权限").waitFor();
        assert.equal(calls.length, 0);
        await page.evaluate(() => (window as any).changeAccount("owner", true));
        await page.getByText(/单独下载/u).waitFor();
        assert.equal(await page.getByText("复制安装命令").count(), 0);
        const codex = page.locator('[data-agent-client-kind="codex"]');
        const radio = (name: string) => page.getByRole("radio", { name });
        const button = (name: string) => codex.getByRole("button", { name: new RegExp("^" + name.split("").join("\\s*") + "$", "u") });
        await button("连接").click();
        assert.equal(await radio("只读").getAttribute("aria-checked"), "true");
        await button("生成连接配置").click();
        await codex.getByRole("status").filter({ hasText: "等待工具连接" }).waitFor();
        assert.deepEqual(submitted, [{ kind: "codex", mode: "read-only" }]);
        assert.match(await codex.locator("pre").innerText(), /\[mcp_servers\.beefTV\.env\]/u);
        await button("复制").click();
        assert.equal(await page.evaluate(() => (window as any).copiedConfig === document.querySelector("pre")?.textContent), true);
        assert.equal(await codex.getByRole("status").filter({ hasText: "连接验证成功" }).count(), 0);
        clients[0].lastUsedAt = new Date().toISOString();
        await page.evaluate(() => (window as any).checkClients());
        await codex.getByRole("status").filter({ hasText: "连接验证成功" }).waitFor();
        await codex.locator(".agent-connect-panel").getByRole("button", { name: /收\s*起/u }).click();
        assert.equal(await page.getByText(secret, { exact: false }).count(), 0);
        await button("管理").click();
        await button("断开").click();
        await page.locator(".ant-popconfirm").getByRole("button", { name: /断\s*开/u }).click();
        await codex.getByText("未连接", { exact: true }).waitFor();
        await page.setViewportSize({ width: 390, height: 844 });
        await page.evaluate(() => document.documentElement.classList.add("dark"));
        await button("新增连接").click();
        await radio("读写").click();
        await codex.getByText(/按所选渠道计费/u).waitFor();
        await button("生成连接配置").click();
        await codex.locator("pre").waitFor();
        assert.deepEqual(submitted.at(-1), { kind: "codex", mode: "read-write" });
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), true);
        await page.evaluate(() => (window as any).changeAccount("viewer", false));
        await page.getByText("暂无访问权限").waitFor();
        assert.equal(await page.locator("pre").count(), 0);
        assert.equal(await page.evaluate(secret => JSON.stringify([localStorage,sessionStorage]).includes(secret), secret), false);
        assert.ok(![...calls,...logs].some(line => line.includes(secret)));
    } finally {
        await browser.close();
    }
});
