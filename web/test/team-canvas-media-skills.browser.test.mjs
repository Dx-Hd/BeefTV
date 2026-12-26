import { test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.TEAM_UNIFIED_FIXTURE_URL;
const backend = process.env.STORYBOARD_SYNTHETIC_BACKEND;
const teamId = process.env.STORYBOARD_SYNTHETIC_TEAM;
const skillId = process.env.STORYBOARD_SYNTHETIC_SKILL;

test("团队图片技能展示授权后的实际提示词并确认积分", { skip: !origin || !backend || !teamId || !skillId, timeout: 120_000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const errors = [], submissions = [], quotations = [];
    const createContext = async () => {
        const context = await browser.newContext({ viewport: { width: 1440, height: 960 } });
        await context.route("**/*", async (route) => {
            const request = route.request(), url = new URL(request.url());
            if (url.origin !== origin) return route.abort();
            if (!url.pathname.startsWith("/api/")) return route.continue();
            const real = ["/api/team/account/me", "/api/team/login", "/api/team/logout", "/api/team/me", "/api/team/points", "/api/team/models", "/api/team/text-models", "/api/team/image-point-rates", "/api/team/point-rates", "/api/team/audio-point-rates", "/api/team/points/estimate", "/api/team/assets", "/api/team/members", "/api/team/groups", "/api/team/invitations", "/api/team/canvases"].includes(url.pathname) || url.pathname.startsWith("/api/team/skills/") || url.pathname.startsWith("/api/team/canvases/") || url.pathname.startsWith("/api/team/generation/");
            if (!real) return route.fulfill({ json: { code: 0, data: [], msg: "ok" } });
            let response;
            try { response = await route.fetch({ url: `${backend}${url.pathname}${url.search}` }); }
            catch { try { await route.abort(); } catch { /* already cancelled */ } return; }
            if (url.pathname === "/api/team/generation/quote" && response.ok()) quotations.push(await response.json());
            if (url.pathname === "/api/team/generation/submit") submissions.push(request.postDataJSON());
            return route.fulfill({ response });
        });
        return context;
    };
    const enter = async (context, login) => {
        const page = await context.newPage();
        page.on("pageerror", (error) => errors.push(error.message));
        page.setDefaultTimeout(20_000);
        await page.goto(`${origin}/team.html`, { waitUntil: "domcontentloaded", timeout: 60_000 });
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill(teamId);
        await page.getByLabel("成员账号").fill(login);
        await page.getByLabel("密码").fill("fixture-password");
        const loggedIn = page.waitForResponse(response => new URL(response.url()).pathname === "/api/team/login");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        assert.equal((await loggedIn).status(), 200);
        await page.getByRole("listitem").filter({ hasText: "临时技能图片画布" }).getByRole("button", { name: "打开", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60_000 });
        await frame.locator('[data-node-id="image"]').click();
        await frame.getByRole("textbox", { name: "图片提示词" }).waitFor();
        return { page, frame };
    };
    const denied = await createContext();
    const allowed = await createContext();
    try {
        const deniedUI = await enter(denied, "fixture-other");
        const firstQuote = deniedUI.page.waitForResponse(response =>
            new URL(response.url()).pathname === "/api/team/generation/quote" && response.request().method() === "POST"
        );
        await deniedUI.frame.getByRole("button", { name: "生成", exact: true }).click();
        const response = await firstQuote;
        const quoteBody = await response.json();
        if (process.env.STORYBOARD_SYNTHETIC_SKILL_MODE === "shared") {
            assert.equal(quoteBody.code, 0);
            const shared = deniedUI.frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
            await shared.getByText(/预计使用 8 积分/).waitFor();
            await shared.getByText("浏览器合成技能正文", { exact: false }).waitFor();
            assert.doesNotMatch(await shared.innerText(), /BROWSER_SCRIPT_MUST_NOT_LOAD/);
            await shared.getByRole("button", { name: "取消", exact: true }).click();
        } else {
            assert.equal(response.status(), 403);
            assert.notEqual(quoteBody.code, 0);
            assert.match(quoteBody.msg, /授权/);
            const denial = deniedUI.frame.getByRole("dialog").filter({ hasText: "团队生成提示" });
            await denial.getByText(`${quoteBody.msg.trim()}。本次尚未提交生成。`, { exact: true }).waitFor();
            await denial.getByRole("button", { name: "知道了" }).click();
        }
        assert.equal(submissions.length, 0);

        const ui = await enter(allowed, "fixture-editor");
        await ui.frame.getByRole("button", { name: "生成", exact: true }).click();
        const confirmation = ui.frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
        await confirmation.getByText(/预计使用 8 积分/).waitFor();
        await confirmation.getByText("浏览器合成技能正文", { exact: false }).waitFor();
        await confirmation.getByText("浏览器合成参考文件", { exact: false }).waitFor();
        assert.doesNotMatch(await confirmation.innerText(), /BROWSER_SCRIPT_MUST_NOT_LOAD/);
        await confirmation.getByRole("button", { name: "取消", exact: true }).click();
        assert.equal(submissions.length, 0);
        await ui.frame.getByRole("button", { name: "生成", exact: true }).click();
        const submitted = ui.page.waitForResponse((response) => response.request().method() === "POST" && new URL(response.url()).pathname === "/api/team/generation/submit");
        await confirmation.getByRole("button", { name: "确认生成", exact: true }).click();
        const receipt = await (await submitted).json();
        assert.equal(receipt.code, 0, receipt.msg);
        const id = receipt.data.charge.taskId;
        assert.ok(id);
        const terminal = await ui.frame.locator("[data-canvas-editor]").evaluate(async (_, id) => {
            const { getTeamCanvasSession } = await import("/src/services/team-canvas-session.ts");
            const { teamGenerationStatusByTask } = await import("/src/services/api/team-member.ts");
            for (let i = 0; i < 100; i++) {
                const task = await teamGenerationStatusByTask(getTeamCanvasSession().auth.session, id);
                if (["failed", "succeeded", "cancelled"].includes(task.taskStatus)) return task;
                await new Promise(resolve => setTimeout(resolve, 100));
            }
        }, id);
        assert.equal(terminal?.taskStatus, "succeeded", terminal?.error);
        assert.equal(submissions.length, 1);
        assert.match(submissions[0].promptFingerprint, /^[a-f0-9]{64}$/);
        const quote = quotations.at(-1)?.data;
        assert.equal(submissions[0].promptFingerprint, quote?.promptFingerprint);
        assert.match(quote.effectivePrompt, /浏览器合成技能正文/);
        assert.deepEqual(errors, []);
    } finally {
        await denied.unrouteAll({ behavior: "ignoreErrors" });
        await allowed.unrouteAll({ behavior: "ignoreErrors" });
        await denied.close();
        await allowed.close();
        await browser.close();
    }
});
