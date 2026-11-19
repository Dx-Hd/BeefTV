import { test } from "node:test";
import assert from "node:assert/strict";
import { writeFile } from "node:fs/promises";
import { chromium } from "playwright";

const { TEAM_BATCH_VITE: vite, TEAM_BATCH_BACKEND: backend, TEAM_BATCH_INVITE: invitation } = process.env;

function guardRoute(handler, errors, isClosing) {
    return async (route) => {
        try {
            if (isClosing()) await route.abort();
            else await handler(route);
        } catch (error) {
            if (!isClosing()) {
                errors.push(error instanceof Error ? error.message : String(error));
                await route.abort().catch(() => {});
            }
        }
    };
}

test("批量生成在回执丢失后按原编号恢复并分别交付", { skip: !vite || !backend || !invitation, timeout: 120000 }, async () => {
    for (const address of [vite, backend]) {
        const url = new URL(address);
        assert.equal(url.protocol, "http:");
        assert.equal(url.hostname, "127.0.0.1");
    }
    const browser = await chromium.launch({ headless: true });
    const page = await browser.newPage({ viewport: { width: 1100, height: 850 } });
    page.setDefaultTimeout(15000);
    const errors = [], submissions = [];
    let droppedReceipt = false, receiptDropped, joinedMember, closing = false;
    const receiptLost = new Promise(resolve => { receiptDropped = resolve; });
    page.on("pageerror", error => errors.push(error.message));
    try {
        await page.route("**/*", guardRoute(async route => {
            const request = route.request();
            const url = new URL(request.url());
            if (url.origin !== vite) return route.abort();
            if (!url.pathname.startsWith("/api/")) return route.continue();
            if (url.pathname === "/api/team/generation/batch/submit" && request.method() === "POST") submissions.push(request.postDataJSON());
            const response = await route.fetch({ url: `${backend}${url.pathname}${url.search}` });
            if (url.pathname === "/api/team/join" && response.ok()) joinedMember = (await response.json()).data.member;
            if (url.pathname === "/api/team/canvases" && request.method() === "POST" && response.ok()) {
                const document = request.postDataJSON().document;
                const revision = (await response.json()).data.revision;
                await page.evaluate(async ({ member, document, revision }) => {
                    const { APP_STATE_STORE_NAME, localForageInstance } = await import("/src/lib/localforage-storage.ts");
                    await localForageInstance(APP_STATE_STORE_NAME).setItem(`team-canvas-draft:${member.teamId}:${member.id}:${document.id}`, { revision, title: document.title, nodes: [], connections: [] });
                }, { member: joinedMember, document, revision });
            }
            if (!droppedReceipt && url.pathname === "/api/team/generation/batch/submit" && response.ok()) {
                droppedReceipt = true;
                await route.abort("failed");
                receiptDropped();
                return;
            }
            await route.fulfill({ response });
        }, errors, () => closing));
        await page.goto(`${vite}/team.html`);
        await page.getByRole("button", { name: "直接用邀请码加入", exact: true }).click();
        await page.getByLabel("邀请码").fill(invitation);
        await page.getByLabel("成员账号").fill("batch-editor");
        await page.getByLabel("显示名称").fill("批量测试成员");
        await page.getByLabel("密码").fill("fixture-password");
        const joined = page.waitForResponse(response => new URL(response.url()).pathname === "/api/team/join" && response.ok());
        await page.getByRole("button", { name: "加入团队", exact: true }).click();
        const teamId = (await (await joined).json()).data.member.teamId;
        assert.ok(teamId);
        await page.locator(".team-member-balance").filter({ hasText: "100" }).waitFor();
        await page.getByLabel("新画布名称").fill("批量测试画布");
        await page.getByRole("button", { name: "创建画布" }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.getByRole("button", { name: "生成所选节点" }).waitFor();
        await frame.getByRole("button", { name: "添加生成图片节点" }).click();
        await frame.getByRole("button", { name: "添加生成图片节点" }).click();
        const prompts = frame.locator('textarea[aria-label^="图片提示词 "]');
        await prompts.nth(0).fill("批量图片一");
        await prompts.nth(1).fill("批量图片二");
        const firstId = (await prompts.nth(0).getAttribute("aria-label")).replace("图片提示词 ", "");
        const secondId = (await prompts.nth(1).getAttribute("aria-label")).replace("图片提示词 ", "");
        await frame.getByRole("button", { name: "保存画布", exact: true }).click();
        await frame.getByText("画布已保存。", { exact: true }).waitFor();
        await frame.getByLabel(`选择节点 ${firstId}`).check();
        await frame.getByLabel(`选择节点 ${secondId}`).check();
        await frame.getByRole("button", { name: "生成所选节点" }).click();
        const dialog = frame.getByRole("dialog");
        await dialog.getByLabel(`生成数量 ${firstId}`).fill("2");
        await dialog.getByLabel(`生成数量 ${firstId}`).blur();
        await dialog.getByRole("button", { name: "查看总积分" }).click();
        await dialog.getByText("共 3 个结果，将预留 24 积分。", { exact: true }).waitFor();
        assert.doesNotMatch(await dialog.innerText(), /人民币|成本|[¥￥]/);
        await dialog.getByRole("button", { name: "确认生成" }).click();
        await receiptLost;
        await frame.getByText(/上次生成结果待确认（24 积分）/).waitFor();
        assert.equal(droppedReceipt, true);
        assert.equal(submissions.length, 1);
        await page.reload();
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill(teamId);
        await page.getByLabel("成员账号").fill("batch-editor");
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: "登录", exact: true }).click();
        await page.getByRole("listitem").filter({ hasText: "批量测试画布" }).getByRole("button", { name: "打开", exact: true }).click();
        await frame.getByText(/上次生成结果待确认（24 积分）/).waitFor();
        await frame.getByRole("button", { name: "核对生成" }).click();
        await frame.getByText("生成任务已提交，共 24 积分；请查看各任务状态。", { exact: true }).waitFor();
        assert.equal(submissions.length, 2);
        assert.deepEqual(submissions[1], submissions[0]);
        assert.equal(submissions[0].items.length, 2);
        await frame.locator('.team-member-node img[alt="团队图片"]').nth(2).waitFor({ timeout: 40000 });
        await frame.locator('.team-member-node').filter({ hasText: "积分已结算" }).nth(2).waitFor({ timeout: 40000 });
        assert.doesNotMatch(await frame.locator("body").innerText(), /人民币|API 成本|[¥￥]/);
        assert.deepEqual(errors, []);
    } finally {
        closing = true;
        await page.close();
        await browser.close();
    }
});

test("完整团队画布分镜通过真实后台报价并恢复原批量任务", { skip: !vite || !backend || !process.env.TEAM_BATCH_STORY_TEAM, timeout: 150000 }, async () => {
    for (const address of [vite, backend]) {
        const url = new URL(address);
        assert.equal(url.protocol, "http:");
        assert.equal(url.hostname, "127.0.0.1");
    }
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1440, height: 960 }, serviceWorkers: "block" });
    const page = await context.newPage();
    page.setDefaultTimeout(20000);
    const errors = [], calls = [], submissions = [];
    let droppedReceipt = false, fixtureSession = "", fixtureTaskIds = [], closing = false;
    page.on("pageerror", error => errors.push(error.message));
    await context.route("**/*", guardRoute(async route => {
        const request = route.request();
        const url = new URL(request.url());
        if (url.origin !== vite) return route.abort();
        if (!url.pathname.startsWith("/api/")) return route.continue();
        calls.push(`${request.method()} ${url.pathname}`);
        if (url.pathname === "/api/team/generation/batch/submit" && request.method() === "POST") submissions.push(request.postDataJSON());
        const response = await route.fetch({ url: `${backend}${url.pathname}${url.search}` });
        if (url.pathname === "/api/team/login" && response.ok()) fixtureSession = (await response.json()).data.session;
        if (url.pathname === "/api/team/generation/batch/submit" && response.ok()) {
            fixtureTaskIds = (await response.json()).data.charges.map((charge) => charge.taskId);
            if (!droppedReceipt) {
                droppedReceipt = true;
                return route.abort("failed");
            }
        }
        return route.fulfill({ response });
    }, errors, () => closing));
    try {
        await page.goto(`${vite}/team.html`);
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill(process.env.TEAM_BATCH_STORY_TEAM);
        await page.getByLabel("成员账号").fill("story-editor");
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        await page.getByRole("listitem").filter({ hasText: "真实分镜画布" }).getByRole("button", { name: "打开", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        await frame.locator('[data-node-id="script"]').getByRole("button", { name: "全屏编辑" }).click();
        const editor = frame.getByRole("dialog").filter({ hasText: "分镜脚本" });
        await editor.locator(".ant-table-selection-column input[type=checkbox]").first().check();
        const confirmation = frame.getByRole("dialog").filter({ hasText: "确认团队分镜批量生成" });
        await editor.getByRole("button", { name: "生成分镜图", exact: true }).click();
        await confirmation.getByText(/生成 2 项.*16 积分/).waitFor();
        await confirmation.getByRole("button", { name: "取消", exact: true }).click();
        assert.equal(submissions.length, 0);
        await editor.getByRole("button", { name: "生成分镜图", exact: true }).click();
        await confirmation.getByText(/生成 2 项.*16 积分/).waitFor();
        await confirmation.getByRole("button", { name: "确认生成", exact: true }).click();
        await frame.getByText(/团队批量结果尚未确认/).first().waitFor({ state: "visible" });
        await frame.getByRole("dialog").filter({ hasText: "团队分镜生成提示" }).getByRole("button", { name: "稍后" }).click();
        assert.equal(droppedReceipt, true);
        assert.equal(submissions.length, 1);
        await page.locator('iframe[title="团队画布"]').evaluate(element => element.contentWindow.location.reload());
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        await frame.getByRole("dialog").filter({ hasText: "已核对原生成操作" }).getByText(/本次没有重新生成/).waitFor();
        assert.equal(submissions.length, 2);
        assert.deepEqual(submissions[1], submissions[0]);
        assert.equal(submissions[0].items.length, 2);
        assert.ok(calls.every(call => call.includes(" /api/team/")));
        assert.deepEqual(errors, []);
        if (process.env.TEAM_STATUS_REPORT) {
            assert.ok(fixtureSession && fixtureTaskIds.length === 2);
            await page.waitForFunction(async ({ ids, session }) => {
                const states = await Promise.all(ids.map(async (id) => {
                    const response = await fetch(`/api/team/generation/task/${encodeURIComponent(id)}`, { headers: { Authorization: `Bearer ${session}` } });
                    if (!response.ok) return { taskStatus: "unavailable", httpStatus: response.status };
                    const result = (await response.json()).data;
                    return { taskStatus: result.taskStatus, stage: result.stage || null, chargeStatus: result.charge?.status, progress: result.progress, phase: result.outcome?.phase, reason: result.outcome?.reason, error: String(result.error || "").slice(0, 300) };
                }));
                window.__fixtureTaskStates = states;
                return states.every((item) => ["settled", "refunded"].includes(item.chargeStatus));
            }, { ids: fixtureTaskIds, session: fixtureSession }, { timeout: 25000, polling: 1000 }).catch(() => {});
            await writeFile(process.env.TEAM_STATUS_REPORT, JSON.stringify(await page.evaluate(() => window.__fixtureTaskStates || [])));
        }
    } catch (error) {
        const frame = page.locator('iframe[title="团队画布"]');
        console.error({ calls, submissions, errors, frame: await frame.count() ? (await page.frameLocator('iframe[title="团队画布"]').locator("body").innerText()).slice(0, 3000) : "" });
        throw error;
    } finally {
        closing = true;
        await context.close();
        await browser.close();
    }
});
