import { test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.TEAM_ART_CRITIQUE_BROWSER_ORIGIN;
const teamId = process.env.TEAM_ART_CRITIQUE_BROWSER_TEAM;
const password = process.env.TEAM_ART_CRITIQUE_BROWSER_PASSWORD;
const api = "/api/team/art-critique/";
const stages = [
    ["analyze_art_scene", "场景分析"],
    ["review_art_composition", "构图检查"],
    ["review_art_color", "色彩检查"],
    ["review_art_lighting", "光影检查"],
    ["review_art_structure", "结构检查"],
];

test("完整团队画布逐阶段确认积分并恢复原批改和交付", { skip: !origin || !teamId || !password, timeout: 105_000 }, async () => {
    assert.match(origin, /^http:\/\/127\.0\.0\.1:\d+$/);
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1440, height: 960 }, serviceWorkers: "block" });
    const page = await context.newPage();
    page.setDefaultTimeout(15_000);
    const errors = [], calls = [], submissions = [], recovered = [], deliveries = [];
    page.on("pageerror", error => errors.push(error.message));
    await context.route("**/*", async route => {
        const request = route.request();
        const url = new URL(request.url());
        if (url.origin !== origin) return route.abort();
        if (!url.pathname.startsWith("/api/")) return route.continue();
        calls.push(`${request.method()} ${url.pathname}`);
        if (!url.pathname.startsWith("/api/team/")) return route.abort();
        const action = url.pathname.slice(api.length);
        if (!url.pathname.startsWith(api) || !["submit", "lookup", "apply"].includes(action)) return route.continue();
        const response = await route.fetch({ maxRedirects: 0 });
        const { data, msg } = await response.json();
        if (action === "submit") {
            const { request: stage, confirmed } = request.postDataJSON();
            submissions.push({ stage: stage.stage, operationId: stage.operationId, confirmed, state: data?.receipt?.state, msg });
            // Let the real handler commit before simulating a lost response.
            if (submissions.length === 1 && response.ok()) return route.abort("failed");
        } else if (action === "lookup" && data?.state === "received") {
            recovered.push(data.operationId);
        } else if (action === "apply") {
            deliveries.push({ ...data, msg });
            if (deliveries.length === 1 && response.ok()) return route.abort("failed");
        }
        return route.fulfill({ response });
    });

    const frame = page.frameLocator('iframe[title="团队画布"]');
    const node = frame.locator('[data-node-id="critique"]');
    const approval = frame.getByRole("dialog").filter({ hasText: "确认批改积分" });
    async function openCanvas() {
        await page.getByRole("listitem").filter({ hasText: "合成批改画布" }).getByRole("button", { name: /^打\s*开$/ }).click();
        await frame.locator("[data-canvas-editor]").waitFor();
    }
    async function reopenCanvas() {
        await frame.getByRole("button", { name: "关闭批改报告" }).click();
        await frame.getByRole("button", { name: "打开画布菜单" }).click();
        await frame.getByRole("menuitem", { name: "返回团队" }).click();
        await openCanvas();
    }
    async function openCritique(name) {
        await node.getByRole("button", { name, exact: true }).click();
        await frame.getByRole("combobox", { name: "团队批改模型" }).waitFor();
    }
    async function confirmStage(label) {
        await approval.getByText(`${label}：5 积分`, { exact: true }).waitFor();
        await approval.getByRole("button", { name: /确\s*认/ }).click();
    }

    try {
        await page.goto(`${origin}/team`);
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill(teamId);
        await page.getByLabel("成员账号").fill("editor");
        await page.getByLabel("密码").fill(password);
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        await openCanvas();
        await frame.getByRole("button", { name: "画布保存状态：已保存到团队", exact: true }).waitFor();
        await openCritique("开始 AI 批改");
        const start = frame.getByRole("button", { name: "开始批改", exact: true });
        await start.click();
        await approval.getByText("场景分析：5 积分", { exact: true }).waitFor();
        await approval.getByRole("button", { name: /取\s*消/ }).click();
        await frame.getByText("已取消批改阶段积分确认", { exact: true }).waitFor();
        assert.equal(submissions.length, 0);

        await start.click();
        await confirmStage(stages[0][1]);
        await frame.getByText("批改失败", { exact: true }).waitFor();
        assert.equal(submissions[0]?.state, "received");
        await reopenCanvas();
        await openCritique("开始 AI 批改");
        await start.click();
        for (const [, label] of stages.slice(1)) await confirmStage(label);
        await frame.getByText("批改失败", { exact: true }).waitFor();
        assert.equal(deliveries[0]?.replayed, false);
        assert.deepEqual(recovered, [submissions[0].operationId]);
        assert.deepEqual(submissions.map(({ stage }) => stage), stages.map(([stage]) => stage));
        assert.ok(submissions.every(({ confirmed, state }) => confirmed && state === "received"));

        await reopenCanvas();
        await openCritique("查看批改报告");
        const modal = frame.getByRole("dialog").filter({ has: frame.getByRole("heading", { name: "AI 审美批改", exact: true }) });
        const result = modal.getByText("本轮未发现重点问题", { exact: true });
        await result.waitFor();
        const verification = page.waitForResponse(response => new URL(response.url()).pathname === `${api}report` && response.ok());
        await modal.getByRole("button", { name: "重新批改", exact: true }).click();
        const { data: verified } = await (await verification).json();
        const [original, replay] = deliveries;
        assert.equal(deliveries.length, 2);
        assert.deepEqual(replay, { ...original, replayed: true });
        assert.equal(verified.status, "verified");
        assert.equal(verified.runId, original.runId);
        assert.equal(verified.deliveredRevision, original.revision);
        assert.equal(verified.verifiedState.lastRunId, original.runId);
        await modal.getByText(verified.verifiedState.report.summary, { exact: true }).waitFor();
        await frame.getByRole("button", { name: "关闭批改报告" }).click();
        await frame.getByRole("button", { name: "添加节点", exact: true }).click();
        await frame.getByRole("button", { name: "AI 审美批改", exact: true }).click();
        const added = frame.locator('[data-canvas-node-type="ai-art-critique"]:not([data-node-id="critique"])');
        await added.getByText("等待图片输入", { exact: true }).waitFor();
        assert.equal(submissions.length, 5);
        assert.ok(calls.every(call => call.includes(" /api/team/")), calls.join("\n"));
        assert.deepEqual(errors, []);
        console.log("统一画布：取消首个报价后零提交，恢复首个阶段回执，五阶段逐次确认，重放原交付并核对原报告。");
    } catch (error) {
        const editor = await page.locator('iframe[title="团队画布"]').count();
        console.error({ calls, submissions, recovered, deliveries, errors, body: editor ? await frame.locator("body").innerText({ timeout: 2000 }).catch(() => "unavailable") : await page.locator("body").innerText({ timeout: 2000 }).catch(() => "unavailable") });
        throw error;
    } finally {
        await context.close();
        await browser.close();
    }
});
