import { after, before, test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const viteOrigin = process.env.POINT_RATES_VITE_URL;
let browser;
before(async () => { if (viteOrigin) browser = await chromium.launch({ headless: true }); });
after(async () => { await browser?.close(); });

for (const [theme, width] of [["light", 1280], ["dark", 375]]) {
    test(`团队管理和积分幂等重试 ${theme}`, { skip: !viteOrigin, timeout: 30000 }, async () => {
        const page = await browser.newPage({ viewport: { width, height: 900 } });
        let teams = [], invitations = [], groups = [], balance = 0, events = [];
        const operations = new Set();
        let lostReceipt = false;
        let pointLimit = null, limitRevision = 0, lostLimitReceipt = false;
        let reviewStatus = "reserved", reviewNote = "", reviewRequests = 0;
        const errors = [];
        page.on("pageerror", error => errors.push(error.message));
        try {
            await page.route("**/team-pane-isolated-test*", route => route.fulfill({
                contentType: "text/html",
                body: `<!doctype html><html><meta name="viewport" content="width=device-width"><link rel="stylesheet" href="/src/styles/globals.css"><link rel="stylesheet" href="/src/styles/workspace-product.css"><body class="app-product-overlays app-user-overlays"><div id="root"></div><script type="module">import RefreshRuntime from '/@react-refresh'; RefreshRuntime.injectIntoGlobalHook(window); window.$RefreshReg$ = () => {}; window.$RefreshSig$ = () => type => type; window.__vite_plugin_react_preamble_installed__ = true; import('/test/fixtures/team-pane-harness.tsx');</script></body></html>`,
            }));
            await page.route(`${viteOrigin}/api/**`, async route => {
                const req = route.request(), path = new URL(req.url()).pathname;
                const input = req.postDataJSON() || {};
                let result;
                if (path === "/api/team-entry" && req.method() === "GET") result = { enabled: true, pageAvailable: true, secure: false, localUrl: `${viteOrigin}/team.html`, port: "3000" };
                else if (path === "/api/teams" && req.method() === "GET") result = teams;
                else if (path === "/api/teams" && req.method() === "POST") { result = { id: "team-fixture", name: input.name, createdAt: new Date().toISOString() }; teams = [result]; }
                else if (path.endsWith("/members") && req.method() === "GET") result = [{ id: "member-fixture", teamId: "team-fixture", login: "editor", displayName: "测试成员", role: "editor", active: true }];
                else if (path.endsWith("/points/usage") && req.method() === "GET") result = [{ memberId: "member-fixture", limit: pointLimit, limitRevision, settled: 195, reserved: 405, refunded: 0, settledCapped: false, reservedCapped: false, refundedCapped: false }];
                else if (path.endsWith("/members/member-fixture/point-limit") && req.method() === "PUT") {
                    if (input.revision !== limitRevision) { await route.fulfill({ status: 409, json: { code: 409, msg: "上限已变化" } }); return; }
                    pointLimit = input.limit; limitRevision++;
                    if (!lostLimitReceipt) { lostLimitReceipt = true; await route.abort("failed"); return; }
                    result = { updated: true };
                }
                else if (path.endsWith("/groups") && req.method() === "GET") result = { groups, members: [] };
                else if (path.endsWith("/groups") && req.method() === "POST") { result = { id: "group-fixture", teamId: "team-fixture", name: input.name }; groups.push(result); }
                else if (path.endsWith("/groups/group-fixture") && req.method() === "PATCH") { groups[0].name = input.name; result = { updated: true }; }
                else if (path.endsWith("/groups/group-fixture") && req.method() === "DELETE") { groups = []; result = { deleted: true }; }
                else if (path.endsWith("/invitations") && req.method() === "GET") result = invitations;
                else if (path.endsWith("/invitations") && req.method() === "POST") {
                    const invitation = { id: "invite-fixture", teamId: "team-fixture", role: input.role, expiresAt: new Date(Date.now() + 86400000).toISOString() };
                    invitations.push(invitation); result = { invitation, code: "fixture-invite-code" };
                } else if (path.endsWith("/points") && req.method() === "GET") result = { account: { teamId: "team-fixture", balance }, events };
                else if (path.endsWith("/generation-costs") && req.method() === "GET") result = [{ charge: { id: "cost-fixture", taskId: "task-fixture", kind: "video", modelKey: "test::video", resolution: "720p", aspectRatio: "9:16", generateAudio: true, durationMs: 15000, points: 405, status: reviewStatus, createdAt: new Date().toISOString() }, apiCostMicros: 8250000, apiCostMicrosPerSecond: 550000, taskStatus: "failed", reviewable: reviewStatus === "reserved" }, { charge: { id: "image-cost", taskId: "image-task", kind: "image", modelKey: "test::image", resolution: "1024x1024", quality: "standard", durationMs: 0, points: 8, status: "settled", createdAt: new Date().toISOString() }, apiCostMicros: 700000, imageReference: true, referenceImages: 2, taskStatus: "succeeded", reviewable: false }, { charge: { id: "transcription-cost", taskId: "transcription-task", kind: "transcription", modelKey: "test::transcription", resolution: "", durationMs: 0, points: 6, status: "settled", createdAt: new Date().toISOString() }, apiCostMicros: null, taskStatus: "succeeded", reviewable: false }, { charge: { id: "art-cost", taskId: "art-task", kind: "art-critique", modelKey: "test::vision", resolution: "", durationMs: 0, points: 5, status: "reserved", createdAt: new Date().toISOString() }, apiCostMicros: 123456, taskStatus: "failed", reviewable: false }];
                else if (path.endsWith("/generation-costs/cost-fixture/resolution") && req.method() === "POST") {
                    reviewRequests++;
                    if (reviewStatus === "reserved") {
                        reviewStatus = input.status; reviewNote = input.note;
                        if (input.status === "refunded") balance += 405;
                        events.unshift({ id: "review-fixture", operationId: "generation-manual:cost-fixture", amount: input.status === "refunded" ? 405 : 0, kind: input.status, note: input.note, createdAt: new Date().toISOString() });
                    } else if (reviewStatus !== input.status || reviewNote !== input.note) {
                        await route.fulfill({ status: 409, json: { code: 409, msg: "核对内容冲突" } }); return;
                    }
                    if (reviewRequests === 1) { await route.abort("failed"); return; }
                    result = { id: "cost-fixture", status: reviewStatus };
                } else if (path.endsWith("/points/grants") && req.method() === "POST") {
                    if (!operations.has(input.operationId)) {
                        operations.add(input.operationId); balance += input.amount;
                        events.unshift({ id: "event-fixture", operationId: input.operationId, amount: input.amount, kind: "grant", note: "", createdAt: new Date().toISOString() });
                    }
                    if (!lostReceipt) { lostReceipt = true; await route.abort("failed"); return; }
                    result = { account: { teamId: "team-fixture", balance } };
                } else { await route.fulfill({ status: 404, json: { code: 404, msg: "未知请求" } }); return; }
                await route.fulfill({ json: { code: 0, data: result, msg: "ok" } });
            });
            await page.goto(`${viteOrigin}/team-pane-isolated-test?theme=${theme}`);
            await page.getByLabel("新团队名称").fill("测试团队");
            await page.getByRole("button", { name: "创建团队" }).click();
            await page.getByText("当前余额：0 积分").waitFor();
            await page.getByText("已结算 195 · 待结算 405 · 已退还 0 积分").waitFor();
            await page.getByText("管理测试成员积分上限").click();
            await page.getByLabel("测试成员累计积分上限").fill("800");
            await page.getByRole("button", { name: "保存上限" }).click();
            await page.getByText(/累计上限 800 积分/).waitFor();
            assert.equal(pointLimit, 800);
            assert.equal(lostLimitReceipt, true);
            await page.getByText("管理测试成员积分上限").click();
            await page.getByRole("button", { name: "取消上限" }).click();
            await page.getByText("已结算 195 · 待结算 405 · 已退还 0 积分").waitFor();
            assert.equal(pointLimit, null);
            assert.equal(await page.getByRole("link", { name: "打开成员入口" }).getAttribute("href"), `${viteOrigin}/team.html`);
            await page.getByText(/720p · 9:16 · 15 秒 · 生成声音/).waitFor();
            await page.getByText(/1024x1024 · standard · 1 张 · 参考图生图 · 2 张参考图/).waitFor();
            await page.getByText(/配置成本 ¥8\.25/).waitFor();
            await page.getByText(/test::transcription · 字幕转写 · 6 积分 · 配置成本未知/).waitFor();
            const artCost = page.getByText(/test::vision · 审美批改 · 5 积分 · 配置成本 ¥0\.123456/);
            await artCost.waitFor();
            assert.equal(await artCost.locator("..").getByRole("button", { name: "核对积分" }).count(), 0);
            await page.getByRole("button", { name: "创建邀请码" }).click();
            assert.equal(await page.getByLabel("邀请码").inputValue(), "fixture-invite-code");
            await page.getByLabel("新分组名称").fill("分镜组");
            await page.getByRole("button", { name: "创建分组" }).click();
            await page.getByLabel("选择分组").waitFor();
            await page.getByLabel("分组新名称").fill("制作组");
            await page.getByRole("button", { name: "重命名分组" }).click();
            await page.getByTitle("制作组", { exact: true }).waitFor();
            await page.getByRole("button", { name: "删除分组" }).click();
            await page.getByRole("dialog").getByRole("button", { name: "删除分组" }).click();
            await page.getByLabel("选择分组").waitFor({ state: "detached" });
            await page.getByLabel("发放积分").fill("500");
            await page.getByRole("button", { name: "发放积分" }).click();
            await page.getByText(/上次发放结果待确认/).waitFor();
            await page.reload();
            await page.getByRole("button", { name: "核对并重试" }).waitFor();
            await page.getByRole("button", { name: "核对并重试" }).click();
            await page.getByText("当前余额：500 积分").waitFor();
            assert.equal(balance, 500);
            assert.equal(operations.size, 1);
            await page.getByRole("button", { name: "核对积分" }).click();
            const dialog = page.getByRole("dialog", { name: "核对生成积分" });
            assert.equal(await dialog.getByRole("button", { name: "确认处理" }).isDisabled(), true);
            await dialog.getByLabel("核对结果").click();
            await page.getByText("上游已收费，结算积分", { exact: true }).click();
            await dialog.getByLabel("核对依据").fill("上游账单已确认收费");
            await dialog.getByRole("button", { name: "确认处理" }).click();
            await dialog.getByText(/核对结果未确认/).waitFor();
            assert.equal(await dialog.getByLabel("核对依据").isDisabled(), true);
            await dialog.getByRole("button", { name: "核对并重试" }).click();
            await page.getByText(/依据：上游账单已确认收费/).waitFor();
            assert.equal(reviewRequests, 2);
            assert.equal(reviewStatus, "settled");
            assert.equal(balance, 500);
            assert.equal(events.filter(event => event.id === "review-fixture").length, 1);
            assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
            assert.deepEqual(errors, []);
        } finally { await page.close(); }
    });
}
