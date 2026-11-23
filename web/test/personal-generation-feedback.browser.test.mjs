import { test } from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { chromium } from "playwright";

test("个人画布通过临时后端恢复原生成任务", { timeout: 120000 }, async () => {
    const server = spawn(process.env.BUN_EXECUTABLE || "bun", ["--no-env-file", "run", "test/fixtures/customer-generation-server.ts"], {
        cwd: process.cwd(),
        env: { PATH: process.env.PATH || "", SystemRoot: process.env.SystemRoot || "", TEMP: process.env.TEMP || "", TMP: process.env.TMP || "", USERPROFILE: process.env.USERPROFILE || "", BEEFTV_SCENARIO_PORT: "0" },
        stdio: ["ignore", "pipe", "pipe"],
    });
    let browser;
    let closing = false;
    const errors = [];
    try {
        const lines = createInterface({ input: server.stdout });
        const first = await new Promise((resolve, reject) => {
            const timer = setTimeout(() => reject(new Error("临时个人测试后端启动超时")), 60000);
            lines.once("line", (line) => { clearTimeout(timer); resolve(line); });
            server.once("error", (error) => { clearTimeout(timer); reject(error); });
            server.once("exit", (code) => { clearTimeout(timer); reject(new Error(`临时个人测试后端退出: ${code}`)); });
        });
        const fixture = JSON.parse(first);
        assert.equal(fixture.scenario, "five-images");
        const origin = new URL(fixture.url).origin;
        assert.equal(new URL(origin).hostname, "127.0.0.1");
        assert.equal(new URL(fixture.mediaOrigin).hostname, "127.0.0.1");
        browser = await chromium.launch({ headless: true });
        const context = await browser.newContext({ serviceWorkers: "block" });
        const page = await context.newPage();
        page.on("pageerror", (error) => errors.push(error.message));
        let lostReceipt = false;
        let acknowledgeLoss;
        const receiptLost = new Promise((resolve) => { acknowledgeLoss = resolve; });
        await context.route("**/*", async (route) => {
            try {
                const request = route.request();
                const url = new URL(request.url());
                if (url.origin !== origin && url.origin !== fixture.mediaOrigin) return route.abort();
                if (!lostReceipt && request.method() === "POST" && url.pathname === "/api/tasks") {
                    await route.fetch();
                    lostReceipt = true;
                    await route.abort("connectionreset");
                    acknowledgeLoss();
                    return;
                }
                return route.continue();
            } catch (error) {
                if (!closing) {
                    errors.push(error instanceof Error ? error.message : String(error));
                    await route.abort().catch(() => {});
                }
            }
        });
        await page.goto(fixture.url);
        await page.getByRole("button", { name: "生成视频", exact: true }).click();
        await receiptLost;
        const before = await page.evaluate(async () => (await (await fetch("/_scenario/state")).json()).data);
        assert.equal(before.posts.length, 1);
        assert.ok(before.posts[0].input.metadata.clientOperationId);
        await page.goto(`${fixture.url}&recover`);
        await page.waitForFunction(() => window.__customer.nodes.find((node) => node.id === "target")?.metadata.taskId === "original-customer-task", null, { timeout: 20000 });
        const after = await page.evaluate(async () => (await (await fetch("/_scenario/state")).json()).data);
        assert.equal(after.posts.length, 1);
        assert.ok(after.lookups.length > 0);
        assert.deepEqual(errors, []);
        closing = true;
        await context.close();
    } finally {
        closing = true;
        await browser?.close();
        if (server.exitCode === null) server.kill();
    }
});
