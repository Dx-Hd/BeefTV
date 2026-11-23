import { test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.TEAM_UNIFIED_FIXTURE_URL;

test("保存回执丢失后核对原版本并保留协作者修改", { skip: !origin, timeout: 120000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
    const page = await context.newPage();
    page.setDefaultTimeout(20000);
    const member = { id: "recovery-member", teamId: "recovery-team", login: "fixture", displayName: "测试成员", role: "editor", active: true };
    let canvas = { id: "recovery-canvas", title: "协作画布", revision: 1, nodes: [], connections: [] };
    let attempts = 0;
    await context.route("**/*", async route => {
        const request = route.request();
        const url = new URL(request.url());
        if (url.origin !== origin) return route.abort();
        if (!url.pathname.startsWith("/api/")) return route.continue();
        const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
        if (url.pathname === "/api/team/login") return reply({ member, session: "fixture-session" });
        if (url.pathname === "/api/team/me") return reply(member);
        if (url.pathname === "/api/team/points") return reply({ account: { balance: 100 }, events: [] });
        if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/resources", "/api/team/point-rates", "/api/team/image-point-rates", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
        if (["/api/team/models", "/api/team/text-models"].includes(url.pathname)) return reply({ models: [] });
        if (url.pathname === "/api/team/canvases") return reply([canvas]);
        if (url.pathname === "/api/team/canvases/recovery-canvas/revision") return reply({ revision: 1 });
        if (url.pathname === "/api/team/canvases/recovery-canvas" && request.method() === "GET") return reply(canvas);
        if (url.pathname === "/api/team/canvases/recovery-canvas" && request.method() === "PUT") {
            const body = request.postDataJSON();
            attempts++;
            if (attempts === 1) {
                assert.equal(body.revision, 1);
                canvas = { ...canvas, ...body.document, revision: 2 };
                canvas = { ...canvas, revision: 3, nodes: [{ id: "other-node", type: "text", title: "协作者新增", position: { x: 100, y: 100 }, width: 240, height: 160, metadata: { content: "协作内容" } }] };
                return route.abort("failed");
            }
            if (body.revision !== canvas.revision) return route.fulfill({ status: 409, json: { code: 409, reason: "stale_revision", msg: "画布版本已变化" } });
            canvas = { ...canvas, ...body.document, revision: canvas.revision + 1 };
            return reply({ document: canvas });
        }
        return route.fulfill({ status: 404, json: { code: 404, msg: "未配置的测试接口" } });
    });
    try {
        await page.goto(`${origin}/team.html`);
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill("recovery-team");
        await page.getByLabel("成员账号").fill("fixture");
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        await page.getByRole("listitem").filter({ hasText: "协作画布" }).getByRole("button", { name: "打开", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        await frame.getByTitle("点击修改画布名称").click();
        await frame.getByLabel("画布名称", { exact: true }).fill("新的名称");
        await frame.getByLabel("画布名称", { exact: true }).press("Enter");
        await frame.getByRole("button", { name: /画布保存状态：保存失败/ }).click();
        await frame.getByRole("button", { name: "重试保存", exact: true }).click();
        await frame.getByText("协作者新增", { exact: true }).first().waitFor({ timeout: 30000 });
        assert.equal(canvas.title, "新的名称");
        assert.equal(canvas.nodes[0].title, "协作者新增");
        assert.ok(attempts >= 2);
    } finally {
        await context.close();
        await browser.close();
    }
});
