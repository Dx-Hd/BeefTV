import { test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.TEAM_UNIFIED_FIXTURE_URL;
const backend = process.env.STORYBOARD_SYNTHETIC_BACKEND;
const teamId = process.env.STORYBOARD_SYNTHETIC_TEAM;
const skillId = process.env.STORYBOARD_SYNTHETIC_SKILL;
const shared = process.env.STORYBOARD_SYNTHETIC_SKILL_MODE === "shared";
const expectedAfterRefresh = shared ? 1 : 0;

test("团队画布使用成员授权技能并恢复原分镜操作", { skip: !origin || !backend || !teamId || !skillId, timeout: 180_000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1440, height: 960 } });
    const page = await context.newPage();
    page.setDefaultTimeout(20_000);
    const calls = [], errors = [], submissions = [];
    let dropSubmit = true;
    page.on("pageerror", (error) => errors.push(error.message));
    const intercept = async (route) => {
        const request = route.request(), url = new URL(request.url());
        if (url.origin !== origin) return route.abort();
        if (!url.pathname.startsWith("/api/")) return route.continue();
        calls.push(`${request.method()} ${url.pathname}`);
        const real = url.pathname === "/api/team/account/me" || url.pathname === "/api/team/login" || url.pathname === "/api/team/logout" || url.pathname === "/api/team/me" || url.pathname === "/api/team/points" || url.pathname === "/api/team/text-models" || url.pathname === "/api/team/assets" || url.pathname === "/api/team/members" || url.pathname === "/api/team/groups" || url.pathname === "/api/team/invitations" || url.pathname.startsWith("/api/team/skills/") || url.pathname === "/api/team/canvases" || url.pathname.startsWith("/api/team/canvases/") || url.pathname.startsWith("/api/team/storyboard-generation/");
        if (!real) {
            if (url.pathname === "/api/team/models") return route.fulfill({ json: { code: 0, data: { models: [] }, msg: "ok" } });
            return route.fulfill({ json: { code: 0, data: [], msg: "ok" } });
        }
        let response;
        try { response = await route.fetch({ url: `${backend}${url.pathname}${url.search}` }); }
        catch { try { await route.abort(); } catch { /* request was already cancelled */ } return; }
        if (url.pathname === "/api/team/storyboard-generation/submit") {
            submissions.push(request.postDataJSON());
            if (dropSubmit && response.ok()) { dropSubmit = false; return route.abort("failed"); }
        }
        return route.fulfill({ response });
    };
    await context.route("**/*", intercept);
    try {
        const deniedContext = await browser.newContext({ viewport: { width: 1440, height: 960 } });
        await deniedContext.route("**/*", intercept);
        const deniedPage = await deniedContext.newPage();
        deniedPage.setDefaultTimeout(20_000);
        try {
            await deniedPage.goto(`${origin}/team.html`);
            await deniedPage.getByRole("button", { name: "按团队编号登录", exact: true }).click();
            await deniedPage.getByLabel("团队编号").fill(teamId);
            await deniedPage.getByLabel("成员账号").fill("fixture-other");
            await deniedPage.getByLabel("密码").fill("fixture-password");
            await deniedPage.getByRole("button", { name: /^登\s*录$/ }).click();
            await deniedPage.getByRole("listitem").filter({ hasText: "临时技能分镜画布" }).getByRole("button", { name: "打开", exact: true }).click();
            const deniedFrame = deniedPage.frameLocator('iframe[title="团队画布"]');
            await deniedFrame.locator("[data-canvas-editor]").waitFor({ timeout: 60_000 });
            const deniedCanvas = await (await deniedPage.locator('iframe[title="团队画布"]').elementHandle()).contentFrame();
            await deniedCanvas.waitForFunction(async () => {
                const resources = performance.getEntriesByType("resource").map((entry) => entry.name);
                const models = resources.filter((name) => name.includes("/src/services/team-canvas-models.ts")).at(-1);
                const sessions = resources.filter((name) => name.includes("/src/services/team-canvas-session.ts")).at(-1);
                if (!models || !sessions) return false;
                const session = (await import(sessions)).getTeamCanvasSession();
                return Boolean(session && (await import(models)).teamCanvasCatalog(session).textStatus === "ready");
            }, null, { timeout: 40_000 });
            await deniedFrame.locator('[data-node-id="script"] .ant-btn-circle').last().click();
            if (shared) {
                const quote = deniedFrame.getByRole("dialog").filter({ hasText: "确认团队分镜生成" });
                await quote.getByText(/7 积分/).waitFor();
                await quote.getByRole("button", { name: "取消", exact: true }).click();
            } else {
                const denial = deniedFrame.getByRole("dialog").filter({ hasText: "团队分镜生成提示" });
                await denial.getByText(/未获得当前成员授权|未获授权/).waitFor();
            }
            assert.equal(submissions.length, 0);
        } finally { await deniedContext.unrouteAll({ behavior: "ignoreErrors" }); await deniedContext.close(); }
        await page.goto(`${origin}/team.html`);
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill(teamId);
        await page.getByLabel("成员账号").fill("fixture-editor");
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        await page.getByRole("listitem").filter({ hasText: "临时技能分镜画布" }).getByRole("button", { name: "打开", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60_000 });
        await frame.getByRole("textbox", { name: "分镜剧情与项目设定" }).waitFor();
        const canvasFrame = await (await page.locator('iframe[title="团队画布"]').elementHandle()).contentFrame();
        await canvasFrame.waitForFunction(async () => {
            const resources = performance.getEntriesByType("resource").map((entry) => entry.name);
            const models = resources.filter((name) => name.includes("/src/services/team-canvas-models.ts")).at(-1);
            const sessions = resources.filter((name) => name.includes("/src/services/team-canvas-session.ts")).at(-1);
            if (!models || !sessions) return false;
            const session = (await import(sessions)).getTeamCanvasSession();
            return Boolean(session && (await import(models)).teamCanvasCatalog(session).textStatus === "ready");
        }, null, { timeout: 40_000 });
        const selected = await canvasFrame.evaluate(async () => {
            const sessions = await import("/src/services/team-canvas-session.ts");
            const service = await import("/src/services/team-canvas-skills.ts");
            return (await service.teamCanvasSkillCatalog(sessions.getTeamCanvasSession())).map((item) => ({ id: item.skillId, active: item.isAdded }));
        });
        assert.deepEqual(selected, [{ id: skillId, active: true }]);
        const editor = frame.getByRole("textbox", { name: "分镜剧情与项目设定" });
        await editor.fill("合成剧情 ");
        await editor.pressSequentially("@");
        const skillMenu = frame.locator("[data-canvas-resource-mention-menu]");
        await skillMenu.getByText("合成分镜技能", { exact: true }).click();
        const confirmation = frame.getByRole("dialog").filter({ hasText: "确认团队分镜生成" });
        for (let attempt = 0; attempt < 3; attempt++) {
            await frame.locator('[data-node-id="script"] .ant-btn-circle').last().click();
            const dialog = frame.getByRole("dialog").filter({ hasText: /确认团队分镜生成|团队分镜生成提示/ });
            await dialog.waitFor();
            if (await confirmation.isVisible()) break;
            const text = await dialog.innerText();
            if (!text.includes("团队文本模型目录尚未就绪")) throw new Error(text);
            await dialog.getByRole("button", { name: "知道了" }).click();
            await canvasFrame.evaluate(async () => {
                const models = await import("/src/services/team-canvas-models.ts");
                const sessions = await import("/src/services/team-canvas-session.ts");
                await models.loadTeamCanvasTextCatalog(sessions.getTeamCanvasSession());
            });
        }
        await confirmation.getByText(/7 积分/).waitFor();
        await confirmation.getByRole("button", { name: "确认生成" }).click();
        const pending = frame.getByRole("dialog").filter({ hasText: "原分镜操作待核对" });
        await pending.waitFor();
        await pending.getByRole("button", { name: "知道了" }).click();
        await page.locator('iframe[title="团队画布"]').evaluate((element) => element.contentWindow.location.reload());
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60_000 });
        const restored = frame.getByRole("dialog").filter({ hasText: "已恢复原分镜操作" });
        await restored.waitFor({ timeout: 60_000 });
        await restored.getByRole("button", { name: "知道了" }).click();
        const row = frame.locator('[data-node-id="script"]').getByPlaceholder("描述这一镜发生的事");
        await row.waitFor();
        assert.equal(await row.inputValue(), "临时技能镜头");
        assert.equal(submissions.length, 1);
        let currentFrame = await (await page.locator('iframe[title="团队画布"]').elementHandle()).contentFrame();
        const adminContext = await browser.newContext({ viewport: { width: 1440, height: 960 } });
        await adminContext.route("**/*", intercept);
        const adminPage = await adminContext.newPage();
        adminPage.setDefaultTimeout(20_000);
        try {
            await adminPage.goto(`${origin}/team.html`);
            await adminPage.getByRole("button", { name: "按团队编号登录", exact: true }).click();
            await adminPage.getByLabel("团队编号").fill(teamId);
            await adminPage.getByLabel("成员账号").fill("fixture-admin");
            await adminPage.getByLabel("密码").fill("fixture-password");
            await adminPage.getByRole("button", { name: /^登\s*录$/ }).click();
            const grants = adminPage.getByRole("region", { name: "成员技能授权" });
            await adminPage.getByRole("heading", { name: "团队管理", exact: true }).waitFor();
            if (shared) {
                assert.equal(await grants.count(), 0);
            } else {
                await grants.getByLabel("选择技能授权成员").click();
                await adminPage.getByText("fixture-editor", { exact: true }).last().click();
                await grants.getByRole("button", { name: "撤销授权" }).click();
                await grants.getByText("技能授权已撤销。").waitFor();
                await grants.locator("li").filter({ hasText: "合成分镜技能" }).getByRole("button", { name: /^授\s*权$/ }).click();
                await grants.getByText("技能授权已更新。").waitFor();
                await grants.getByRole("button", { name: "撤销授权" }).click();
                await grants.getByText("技能授权已撤销。").waitFor();
            }
            await adminPage.getByRole("button", { name: "退出", exact: true }).click();
            await adminPage.getByLabel("成员账号").fill("fixture-other");
            await adminPage.getByLabel("密码").fill("fixture-password");
            await adminPage.getByRole("button", { name: /^登\s*录$/ }).click();
            await adminPage.getByText("fixture-other", { exact: false }).first().waitFor();
            assert.equal(await adminPage.getByRole("region", { name: "成员技能授权" }).count(), 0);
        } finally { await adminContext.unrouteAll({ behavior: "ignoreErrors" }); await adminContext.close(); }
        const refreshed = page.waitForResponse((response) => new URL(response.url()).pathname === "/api/team/skills/catalog");
        await currentFrame.evaluate(() => window.dispatchEvent(new Event("focus")));
        await refreshed;
        const refreshedCatalog = await currentFrame.evaluate(async () => {
            const sessions = await import("/src/services/team-canvas-session.ts");
            return (await (await import("/src/services/team-canvas-skills.ts")).teamCanvasSkillCatalog(sessions.getTeamCanvasSession())).length;
        });
        assert.equal(refreshedCatalog, expectedAfterRefresh);
        const reopenedEditor = frame.getByRole("textbox", { name: "分镜剧情与项目设定" });
        await reopenedEditor.click();
        await reopenedEditor.press("End");
        await reopenedEditor.pressSequentially(" @");
        await frame.locator("[data-canvas-resource-mention-menu]").getByText("合成分镜技能", { exact: true }).waitFor({ state: shared ? "visible" : "hidden" });
        const loginAgain = async (login) => {
            await page.reload();
            await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
            await page.getByLabel("团队编号").fill(teamId);
            await page.getByLabel("成员账号").fill(login);
            await page.getByLabel("密码").fill("fixture-password");
            await page.getByRole("button", { name: /^登\s*录$/ }).click();
            await page.getByRole("listitem").filter({ hasText: "临时技能分镜画布" }).getByRole("button", { name: "打开", exact: true }).click();
            await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60_000 });
            currentFrame = await (await page.locator('iframe[title="团队画布"]').elementHandle()).contentFrame();
            await frame.getByRole("textbox", { name: "分镜剧情与项目设定" }).waitFor();
            const catalog = await currentFrame.evaluate(async () => {
                const sessions = await import("/src/services/team-canvas-session.ts");
                return (await (await import("/src/services/team-canvas-skills.ts")).teamCanvasSkillCatalog(sessions.getTeamCanvasSession())).length;
            });
            assert.equal(catalog, expectedAfterRefresh);
            const field = frame.getByRole("textbox", { name: "分镜剧情与项目设定" });
            await field.click();
            await field.press("End");
            await field.pressSequentially(" @");
            await frame.locator("[data-canvas-resource-mention-menu]").getByText("合成分镜技能", { exact: true }).waitFor({ state: shared ? "visible" : "hidden" });
        };
        await loginAgain("fixture-editor");
        await loginAgain("fixture-other");
        const switched = await currentFrame.evaluate(async () => {
            const sessions = await import("/src/services/team-canvas-session.ts");
            const service = await import("/src/services/team-canvas-skills.ts");
            const session = sessions.getTeamCanvasSession();
            const pending = service.teamCanvasSkillCatalog(session);
            sessions.endTeamCanvasSession(session);
            try { await pending; return false; } catch { return true; }
        });
        assert.equal(switched, true);
        assert.ok(calls.every((call) => call.includes(" /api/team/")), calls.join("\n"));
        assert.deepEqual(errors, []);
    } catch (error) {
        console.error({ calls, submissions: submissions.length, errors, frame: await page.locator('iframe[title="团队画布"]').count() ? (await page.frameLocator('iframe[title="团队画布"]').locator("body").innerText()).slice(0, 2500) : "" });
        throw error;
    } finally { await context.unrouteAll({ behavior: "ignoreErrors" }); await context.close(); await browser.close(); }
});
