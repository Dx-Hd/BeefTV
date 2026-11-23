import { test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.TEAM_UNIFIED_FIXTURE_URL;
const backend = process.env.STORYBOARD_SYNTHETIC_BACKEND;
const teamId = process.env.STORYBOARD_SYNTHETIC_TEAM;

test("完整画布通过临时团队后端恢复一次分镜生成", { skip: !origin || !backend || !teamId, timeout: 110_000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1440, height: 960 } });
    const page = await context.newPage();
    page.setDefaultTimeout(20_000);
    const calls = [], errors = [], submissions = [];
    let dropSubmit = true;
    page.on("pageerror", (error) => errors.push(error.message));
    await context.route("**/*", async (route) => {
        const request = route.request(), url = new URL(request.url());
        if (url.origin !== origin) return route.abort();
        if (!url.pathname.startsWith("/api/")) return route.continue();
        calls.push(`${request.method()} ${url.pathname}`);
        const real = url.pathname === "/api/team/account/me" || url.pathname === "/api/team/login" || url.pathname === "/api/team/me" || url.pathname === "/api/team/points" || url.pathname === "/api/team/text-models" || url.pathname === "/api/team/assets" || url.pathname.startsWith("/api/team/assets/") || url.pathname.startsWith("/api/team/resources/") || url.pathname === "/api/team/canvases" || url.pathname.startsWith("/api/team/canvases/") || url.pathname.startsWith("/api/team/storyboard-generation/");
        if (!real) {
            if (url.pathname === "/api/team/models") return route.fulfill({ json: { code: 0, data: { models: [] }, msg: "ok" } });
            return route.fulfill({ json: { code: 0, data: [], msg: "ok" } });
        }
        const response = await route.fetch({ url: `${backend}${url.pathname}${url.search}` });
        if (url.pathname === "/api/team/storyboard-generation/submit") {
            submissions.push(request.postDataJSON());
            if (dropSubmit && response.ok()) { dropSubmit = false; return route.abort("failed"); }
        }
        return route.fulfill({ response });
    });
    try {
        await page.goto(`${origin}/team.html`, { waitUntil: "domcontentloaded", timeout: 60_000 });
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill(teamId);
        await page.getByLabel("成员账号").fill("fixture-editor");
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        await page.getByRole("listitem").filter({ hasText: "临时分镜画布" }).getByRole("button", { name: "打开", exact: true }).click();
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
        const confirmation = frame.getByRole("dialog").filter({ hasText: "确认团队分镜生成" });
        for (let attempt = 0; attempt < 3; attempt++) {
            await frame.locator('[data-node-id="script"] .ant-btn-circle').last().click();
            const dialog = frame.getByRole("dialog").filter({ hasText: /确认团队分镜生成|团队分镜生成提示/ });
            await dialog.waitFor();
            if (await confirmation.isVisible()) break;
            assert.match(await dialog.innerText(), /团队文本模型目录尚未就绪|画布内容在保存期间发生变化，请重新核对/);
            await dialog.getByRole("button", { name: "知道了" }).click();
            await canvasFrame.evaluate(async () => {
                const resources = performance.getEntriesByType("resource").map((entry) => entry.name);
                const models = resources.filter((name) => name.includes("/src/services/team-canvas-models.ts")).at(-1);
                const sessions = resources.filter((name) => name.includes("/src/services/team-canvas-session.ts")).at(-1);
                const session = (await import(sessions)).getTeamCanvasSession();
                await (await import(models)).loadTeamCanvasTextCatalog(session);
            });
        }
        await confirmation.getByText(/7 积分/).waitFor();
        await confirmation.getByText(/模型不会读取图片、视频、音频或绘图内容/).waitFor();
        await confirmation.getByRole("button", { name: "确认生成" }).click();
        const pending = frame.getByRole("dialog").filter({ hasText: "原分镜操作待核对" });
        await pending.waitFor(); await pending.getByRole("button", { name: "知道了" }).click();
        await page.locator('iframe[title="团队画布"]').evaluate((element) => element.contentWindow.location.reload());
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60_000 });
        const restored = frame.getByRole("dialog").filter({ hasText: "已恢复原分镜操作" });
        await restored.waitFor({ timeout: 60_000 });
        await restored.getByRole("button", { name: "知道了" }).click();
        const row = frame.locator('[data-node-id="script"]').getByPlaceholder("描述这一镜发生的事");
        await row.waitFor();
        assert.equal(await row.inputValue(), "临时模型镜头");
        assert.equal(submissions.length, 1);
        assert.ok(calls.every((call) => call.includes(" /api/team/")), calls.join("\n"));
        assert.deepEqual(errors, []);
    } catch (error) {
        console.error({ calls, submissions: submissions.length, errors, frame: await page.locator('iframe[title="团队画布"]').count() ? (await page.frameLocator('iframe[title="团队画布"]').locator("body").innerText()).slice(0, 2500) : "" });
        throw error;
    } finally { await context.close(); await browser.close(); }
});
