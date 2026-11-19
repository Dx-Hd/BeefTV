import { test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.TEAM_CHARACTER_ORIGIN;
const team = process.env.TEAM_CHARACTER_TEAM;
const fixtureKey = process.env.TEAM_CHARACTER_FIXTURE_KEY;

test("团队画布角色图片真实报价、预扣、发送、恢复与结算", { skip: !origin || !team || !fixtureKey, timeout: 240_000 }, async () => {
    const url = new URL(origin);
    assert.equal(url.protocol, "http:");
    assert.equal(url.hostname, "127.0.0.1");
    assert.equal(url.username + url.password, "");
    const browser = await chromium.launch({ headless: true, args: ["--disable-background-networking", "--disable-component-update", "--no-first-run"] });
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, serviceWorkers: "block" });
    const page = await context.newPage();
    page.setDefaultTimeout(20000);
    const errors = [];
    const calls = [];
    const submissions = [];
    const estimateReads = [];
    const priceEvidence = [];
    let loseReceipt = false;
    page.on("pageerror", (error) => errors.push(error.message));
    page.on("response", (response) => {
        const request = response.request();
        if (request.method() !== "POST" || new URL(response.url()).pathname !== "/api/team/points/estimate") return;
        estimateReads.push(response.json().then((data) => ({ request: request.postDataJSON(), status: response.status(), data })).catch(() => ({ status: response.status(), data: "unavailable" })));
    });
    await context.route("**/*", async (route) => {
        const request = route.request();
        const target = new URL(request.url());
        if (target.origin !== origin) return route.abort();
        if (target.pathname.startsWith("/api/")) calls.push(`${request.method()} ${target.pathname}`);
        if (request.method() === "POST" && ["/api/team/generation/submit", "/api/team/generation/batch/submit"].includes(target.pathname)) {
            submissions.push({ path: target.pathname, body: request.postDataJSON() });
            if (loseReceipt) {
                loseReceipt = false;
                const response = await route.fetch();
                assert.equal(response.status(), 200);
                return route.abort("connectionreset");
            }
        }
        return route.continue();
    });
    const observeResponse = (predicate) => {
        const response = page.waitForResponse(predicate);
        void response.catch(() => {});
        return response;
    };
    const fixture = async (action = "snapshot", method = "GET") => {
        const response = await page.request.fetch(`${origin}/__character_image_fixture__/${action}`, { method, headers: { "X-Character-Image-Fixture": fixtureKey } });
        assert.equal(response.status(), method === "GET" ? 200 : 204);
        return method === "GET" ? response.json() : undefined;
    };
    const until = async (read, matches, description) => {
        const deadline = Date.now() + 60000;
        let last;
        while (Date.now() < deadline) {
            last = await read();
            if (matches(last)) return last;
            await new Promise((resolve) => setTimeout(resolve, 200));
        }
        throw new Error(`${description}: ${JSON.stringify(last)}`);
    };
    let session;
    const api = async (path) => {
        const response = await page.request.get(`${origin}${path}`, { headers: { Authorization: `Bearer ${session}` } });
        assert.equal(response.status(), 200);
        return (await response.json()).data;
    };
    const open = async (title) => {
        await page.getByRole("listitem").filter({ hasText: title }).getByRole("button", { name: "打开", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        await frame.locator('[data-node-id="target"]').click();
        await frame.getByRole("textbox", { name: "图片提示词" }).waitFor();
        return frame;
    };
    const leave = async (frame) => {
        await frame.getByRole("button", { name: "打开画布菜单" }).click();
        await frame.getByRole("menuitem", { name: "返回团队" }).click();
        await page.locator('iframe[title="团队画布"]').waitFor({ state: "detached" });
    };
    try {
        await page.goto(`${origin}/team`);
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill(team);
        await page.getByLabel("成员账号").fill("character-editor");
        await page.getByLabel("密码").fill("fixture-password");
        const login = observeResponse((response) => response.request().method() === "POST" && new URL(response.url()).pathname === "/api/team/login");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        const loginResponse = await login;
        assert.equal(loginResponse.status(), 200);
        session = (await loginResponse.json()).data.session;
        assert(session);

        for (const scenario of [
            { id: "character-single", title: "单次角色图片", count: 1, before: 0, balance: 92, prompt: "单次 @角色1 在 @图片1", definition: "旧版角色设定", endpoint: "/api/team/generation/submit", release: "release-single" },
            { id: "character-batch", title: "批量角色图片", count: 2, before: 1, balance: 76, prompt: "批量 @[node:character-node] 在 @图片1", definition: "当前角色设定", endpoint: "/api/team/generation/batch/submit", release: "release-batch" },
        ]) {
            const frame = await open(scenario.title);
            const quotePath = scenario.count === 1 ? "/api/team/generation/quote" : "/api/team/generation/batch/quote";
            const getQuote = async () => {
                const pending = observeResponse((response) => response.request().method() === "POST" && new URL(response.url()).pathname === quotePath);
                await frame.getByRole("button", { name: "生成", exact: true }).click();
                const response = await pending;
                assert.equal(response.status(), 200);
                const data = (await response.json()).data;
                const quote = scenario.count === 1 ? data : data.items[0].quote;
                assert.equal(quote.pricing.points, 8);
                assert.equal(quote.pricing.referenceImages, 2);
                assert.deepEqual(quote.referenceNodeIds, ["plain", "character-node"]);
                assert.match(quote.promptFingerprint, /^[a-f0-9]{64}$/);
                assert.match(quote.effectivePrompt, /@图片2 在 @图片1/);
                assert.match(quote.effectivePrompt, new RegExp(scenario.definition));
                if (scenario.count > 1) {
                    assert.equal(data.totalPoints, 16);
                    assert.equal(data.totalTasks, 2);
                }
                const dialog = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
                await dialog.getByText(new RegExp(`预计使用 ${8 * scenario.count} 积分`)).waitFor();
                await dialog.getByText(quote.effectivePrompt, { exact: true }).waitFor();
                return { quote, dialog };
            };
            const first = await getQuote();
            const priceDuringQuote = await frame.getByTestId("generation-cost-badge").allTextContents();
            await first.dialog.getByRole("button", { name: "取消", exact: true }).click();
            const priceAfterQuote = await frame.getByTestId("generation-cost-badge").allTextContents();
            assert.deepEqual(priceDuringQuote, ["积分待报价"]);
            assert.deepEqual(priceAfterQuote, ["积分待报价"]);
            priceEvidence.push({ canvas: scenario.id, priceDuringQuote, priceAfterQuote });
            const afterCancel = await fixture();
            assert.equal(afterCancel.charges.length, scenario.before);
            assert.equal(afterCancel.requests.length, scenario.before);
            const confirmed = await getQuote();
            assert.equal(confirmed.quote.nodeId, first.quote.nodeId);
            const saved = await api(`/api/team/canvases/${scenario.id}`);
            const generated = saved.nodes.find((node) => node.id === confirmed.quote.nodeId);
            assert(generated && generated.id !== "target");
            assert.equal(generated.metadata.composerContent, scenario.prompt);
            assert.equal(generated.metadata.size, "1024x1024");
            assert.equal(generated.metadata.quality, "standard");
            assert.deepEqual(saved.connections.filter((edge) => edge.toNodeId === generated.id).map((edge) => edge.fromNodeId), ["character-node", "plain"]);
            const start = submissions.length;
            loseReceipt = true;
            await confirmed.dialog.getByRole("button", { name: "确认生成", exact: true }).click();
            const uncertain = frame.getByRole("dialog").filter({ hasText: "团队生成提示" });
            await uncertain.getByText(/生成结果尚未确认.*暂勿重新生成/).waitFor();
            const pending = await until(fixture, (state) => state.charges.length === scenario.before + scenario.count && state.requests.length >= scenario.before + 1, "合成上游未收到原任务");
            assert.equal(pending.balance, scenario.balance);
            assert.equal(pending.reserves, scenario.before + scenario.count);
            assert(pending.charges.filter((charge) => charge.canvasId === scenario.id).every((charge) => charge.status === "reserved" && charge.points === 8));
            assert.equal(pending.requests[scenario.before].prompt, confirmed.quote.effectivePrompt);
            const replay = observeResponse((response) => response.request().method() === "POST" && new URL(response.url()).pathname === scenario.endpoint && response.ok());
            await uncertain.getByRole("button", { name: "核对原操作" }).click();
            const replayed = (await (await replay).json()).data;
            assert.equal(replayed.replayed, true);
            const recovery = frame.getByRole("dialog").filter({ hasText: "已核对原生成操作" });
            await recovery.getByText(/本次没有重新生成/).waitFor();
            await recovery.getByRole("button", { name: "知道了" }).click();
            assert.equal(submissions.length, start + 2);
            assert.deepEqual(submissions[start], submissions[start + 1]);
            const submitted = submissions[start].body;
            assert.equal(scenario.count === 1 ? submitted.promptFingerprint : submitted.items[0].promptFingerprint, confirmed.quote.promptFingerprint);
            const charges = scenario.count === 1 ? [replayed.charge] : replayed.charges;
            assert.equal(charges.length, scenario.count);
            await fixture(scenario.release, "POST");
            const completed = await until(async () => {
                await Promise.all(charges.map((charge) => api(`/api/team/generation/task/${charge.taskId}`)));
                return fixture();
            }, (state) => state.charges.filter((charge) => charge.canvasId === scenario.id).every((charge) => charge.status === "settled") && state.requests.length === scenario.before + scenario.count, "角色任务未完成结算");
            assert(completed.requests.slice(scenario.before).every((request) => request.prompt === confirmed.quote.effectivePrompt));
            await page.locator('iframe[title="团队画布"]').evaluate((element) => element.contentWindow.location.reload());
            await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
            await frame.getByRole("button", { name: "适合屏幕", exact: true }).click();
            const refreshed = await api(`/api/team/canvases/${scenario.id}`);
            for (const charge of charges) {
                const node = refreshed.nodes.find((item) => item.id === charge.nodeId);
                assert(node);
                assert.equal(node.metadata.taskId, charge.taskId);
                assert.match(node.metadata.storageKey, /^resource:/);
                await frame.locator(`[data-node-id="${charge.nodeId}"] img`).first().waitFor({ timeout: 60000 });
            }
            const finished = await fixture();
            assert.equal(finished.balance, scenario.balance);
            assert.equal(finished.reserves, scenario.before + scenario.count);
            assert.equal(finished.requests.length, scenario.before + scenario.count);
            if (scenario.count === 1) await leave(frame);
        }
        console.log("synthetic inline price evidence", JSON.stringify({ priceEvidence, estimates: await Promise.all(estimateReads) }));
        assert.ok(calls.every((call) => call.includes(" /api/team/")));
        assert.deepEqual(errors, []);
    } catch (error) {
        const frame = page.locator('iframe[title="团队画布"]');
        console.error({ calls, errors, submissions: submissions.length, frame: await frame.count() ? (await page.frameLocator('iframe[title="团队画布"]').locator("body").innerText()).slice(0, 2500) : "" });
        throw error;
    } finally {
        await context.close();
        await browser.close();
    }
});
