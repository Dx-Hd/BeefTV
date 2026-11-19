import { test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.TEAM_WORKFLOW_MIXED_ORIGIN;
const team = process.env.TEAM_WORKFLOW_MIXED_TEAM;
const fixtureKey = process.env.TEAM_WORKFLOW_MIXED_FIXTURE_KEY;

test("文本多步工作流经真实团队路由和 worker 完成并恢复原回执", { skip: !origin || !team || !fixtureKey, timeout: 240_000 }, async () => {
    const url = new URL(origin);
    assert.equal(url.protocol, "http:");
    assert.equal(url.hostname, "127.0.0.1");
    assert.equal(url.username + url.password, "");
    const browser = await chromium.launch({ headless: true, args: ["--disable-background-networking", "--disable-component-update", "--no-first-run"] });
    const context = await browser.newContext({ viewport: { width: 1440, height: 1000 }, serviceWorkers: "block" });
    const page = await context.newPage();
    page.setDefaultTimeout(20000);
    const errors = [], calls = [], confirmations = [];
    let loseReceipt = false;
    page.on("pageerror", error => errors.push(error.message));
    await context.route("**/*", async route => {
        const request = route.request();
        const target = new URL(request.url());
        if (target.origin !== origin) return route.abort();
        if (target.pathname.startsWith("/api/")) calls.push(`${request.method()} ${target.pathname}`);
        if (request.method() === "POST" && /^\/api\/team\/canvas-workflow-runs\/[^/]+\/confirm$/.test(target.pathname)) {
            confirmations.push(request.postDataJSON());
            if (loseReceipt) {
                loseReceipt = false;
                const response = await route.fetch();
                assert.equal(response.status(), 200);
                return route.abort("connectionreset");
            }
        }
        return route.continue();
    });
    const fixture = async (action = "snapshot", method = "GET") => {
        const response = await page.request.fetch(`${origin}/__mixed_workflow_fixture__/${action}`, { method, headers: { "X-Mixed-Workflow-Fixture": fixtureKey } });
        assert.equal(response.status(), method === "GET" ? 200 : 204);
        return method === "GET" ? response.json() : undefined;
    };
    const until = async (read, matches, description) => {
        const deadline = Date.now() + 60000;
        let last;
        while (Date.now() < deadline) {
            last = await read();
            if (matches(last)) return last;
            await new Promise(resolve => setTimeout(resolve, 200));
        }
        throw new Error(`${description}: ${JSON.stringify(last)}`);
    };
    const observeQuote = () => {
        const response = page.waitForResponse(item => item.request().method() === "GET" && /^\/api\/team\/canvas-workflow-runs\/[^/]+\/quote$/.test(new URL(item.url()).pathname));
        void response.catch(() => {});
        return response;
    };
    let session;
    const api = async path => {
        const response = await page.request.get(`${origin}${path}`, { headers: { Authorization: `Bearer ${session}` } });
        assert.equal(response.status(), 200);
        return (await response.json()).data;
    };
    try {
        await page.goto(`${origin}/team`);
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill(team);
        await page.getByLabel("成员账号").fill("workflow-editor");
        await page.getByLabel("密码").fill("fixture-password");
        const login = page.waitForResponse(response => response.request().method() === "POST" && new URL(response.url()).pathname === "/api/team/login");
        void login.catch(() => {});
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        const loginResponse = await login;
        assert.equal(loginResponse.status(), 200);
        session = (await loginResponse.json()).data.session;
        await page.getByRole("listitem").filter({ hasText: "文本多步画布" }).getByRole("button", { name: "打开", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        const control = frame.locator('[data-node-id="instance"]');
        await control.locator(".canvas-node-shell").click({ position: { x: 10, y: 10 } });
        const quote0 = observeQuote();
        await control.getByRole("button", { name: "运行工作流" }).click();
        const initialQuote = (await (await quote0).json()).data;
        assert.equal(initialQuote.pricing.points, 8);
        const dialog = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
        await dialog.getByText(/第 1\/3 步.*提示词：描绘 灯下的红伞.*8 积分/).waitFor();
        await dialog.getByRole("button", { name: "取消", exact: true }).click();
        assert.equal((await fixture()).charges.length, 0);
        const again = observeQuote();
        await control.getByRole("button", { name: "确认积分" }).click();
        assert.equal((await (await again).json()).data.pricing.points, 8);
        loseReceipt = true;
        await dialog.getByRole("button", { name: "确认生成", exact: true }).click();
        await control.getByRole("button", { name: "核对原操作" }).waitFor();
        const pending = await until(fixture, state => state.charges.length === 1 && state.requests.length === 1, "原任务没有到达合成上游");
        assert.equal(pending.balance, 92);
        assert.equal(pending.charges[0].status, "reserved");
        assert.equal(pending.requests[0].prompt, "描绘 灯下的红伞");
        await page.locator('iframe[title="团队画布"]').evaluate(element => { element.src = element.src; });
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        await frame.locator('[data-node-id="instance"]').getByText("进行中").waitFor({ timeout: 30000 });
        assert.equal(confirmations.length, 1);
        await fixture("release", "POST");
        await control.getByText("等待确认下一步积分").waitFor({ timeout: 60000 });
        for (const [index, expected] of [{ points: 8, references: [] }, { points: 12, references: ["slot-independent", "slot-first"] }].entries()) {
            const nextQuote = observeQuote();
            await control.getByRole("button", { name: "确认积分" }).click();
            const quote = (await (await nextQuote).json()).data;
            assert.equal(quote.pricing.points, expected.points);
            assert.deepEqual(quote.referenceNodeIds || [], expected.references);
            await dialog.getByText(new RegExp(`第 ${index + 2}/3 步.*${expected.points} 积分`)).waitFor();
            await dialog.getByRole("button", { name: "确认生成", exact: true }).click();
            await control.getByText(index === 1 ? "已完成" : "等待确认下一步积分").waitFor({ timeout: 60000 });
        }
        const finished = await until(fixture, state => state.charges.length === 3 && state.charges.every(charge => charge.status === "settled"), "原任务未全部结算");
        assert.equal(finished.balance, 72);
        assert.deepEqual(finished.charges.map(charge => charge.points), [8, 8, 12]);
        assert.equal(finished.requests.length, 3);
        await page.locator('iframe[title="团队画布"]').evaluate(element => { element.src = element.src; });
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        await control.getByText("已完成").waitFor({ timeout: 30000 });
        const document = await api("/api/team/canvases/workflow-mixed");
        const run = (await api("/api/team/canvas-workflow-runs?canvasId=workflow-mixed&instanceId=instance")).run;
        assert.equal(run.status, "succeeded");
        assert.equal(run.outputs.length, 1);
        for (const step of run.steps) {
            const node = document.nodes.find(item => item.id === `slot-${step.nodeId}`);
            assert.equal(node?.metadata.taskId, step.taskId);
            assert.equal(node?.metadata.storageKey, `resource:${step.resourceId}`);
        }
        assert.equal(confirmations.length, 3);
        assert.deepEqual(confirmations.map(item => item.points), [8, 8, 12]);
        assert.ok(calls.every(call => call.includes(" /api/team/")));
        assert.deepEqual(errors, []);
    } catch (error) {
        const frame = page.locator('iframe[title="团队画布"]');
        console.error({ calls: calls.slice(-30), errors, confirmations, frame: await frame.count() ? (await page.frameLocator('iframe[title="团队画布"]').locator("body").innerText()).slice(0, 2500) : "" });
        throw error;
    } finally {
        await context.close();
        await browser.close();
    }
});
