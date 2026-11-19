import { test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.TEAM_UNIFIED_FIXTURE_URL;

test("团队查看者临时展开背板与文件夹且不保存", { skip: !origin, timeout: 90000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1440, height: 1000 } });
    const page = await context.newPage();
    const errors = [];
    const writes = [];
    const canvas = {
        id: "fixture-canvas", title: "只读画布", revision: 1,
        createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z",
        viewport: { x: 0, y: 0, k: 1 },
        nodes: [
            { id: "frame", type: "frame", title: "收起的背板", position: { x: 80, y: 140 }, width: 240, height: 144, metadata: { frame: { collapsed: true, expandedWidth: 600, expandedHeight: 400 } } },
            { id: "frame-child", parentId: "frame", type: "text", title: "背板内容", position: { x: 130, y: 220 }, width: 240, height: 160, metadata: { content: "背板中的合成文字" } },
            { id: "folder", type: "frame", title: "收起的文件夹", position: { x: 770, y: 140 }, width: 360, height: 280, metadata: { frame: { collapsed: true, expandedWidth: 500, expandedHeight: 300 }, folder: { style: "glass", createdAt: "2026-01-01T00:00:00.000Z", themeCover: "data:image/svg+xml,%3Csvg%20xmlns%3D%22http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg%22%20width%3D%221%22%20height%3D%221%22%2F%3E" } } },
            { id: "folder-child", parentId: "folder", type: "text", title: "文件夹内容", position: { x: 810, y: 200 }, width: 220, height: 150, metadata: { content: "文件夹中的合成文字" } },
        ],
        connections: [{ id: "edge", fromNodeId: "frame-child", toNodeId: "folder-child" }],
    };
    const member = { id: "fixture-viewer", teamId: "team-fixture", login: "fixture", displayName: "测试成员", role: "viewer", active: true };
    page.on("pageerror", error => errors.push(error.message));
    await context.route("**/*", route => {
        const request = route.request();
        const url = new URL(request.url());
        if (url.origin !== origin) return route.abort();
        if (!url.pathname.startsWith("/api/")) return route.continue();
        if (request.method() !== "GET" && url.pathname !== "/api/team/login") writes.push(`${request.method()} ${url.pathname}`);
        const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
        if (url.pathname === "/api/team/login") return reply({ member, session: "fixture-session" });
        if (url.pathname === "/api/team/me") return reply(member);
        if (url.pathname === "/api/team/points") return reply({ account: { balance: 100 }, events: [] });
        if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/resources", "/api/team/point-rates", "/api/team/image-point-rates", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
        if (["/api/team/models", "/api/team/text-models"].includes(url.pathname)) return reply({ models: [] });
        if (url.pathname === "/api/team/canvases") return reply([canvas]);
        if (url.pathname === "/api/team/canvases/fixture-canvas/revision") return reply({ revision: canvas.revision });
        if (url.pathname === "/api/team/canvases/fixture-canvas" && request.method() === "GET") return reply(canvas);
        return route.fulfill({ status: 404, json: { code: 404, msg: "未配置的测试接口" } });
    });
    try {
        await page.goto(`${origin}/team.html`);
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill("team-fixture");
        await page.getByLabel("成员账号").fill("fixture");
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        await page.getByRole("listitem").filter({ hasText: "只读画布" }).getByRole("button", { name: "打开", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator('[data-canvas-readonly="true"]').waitFor({ timeout: 60000 });
        const board = frame.locator('[data-node-id="frame"]');
        const folder = frame.locator('[data-node-id="folder"]');
        assert.equal(await frame.locator('[data-node-id="frame-child"]').count(), 0);
        assert.equal(await frame.locator('[data-node-id="folder-child"]').count(), 0);
        await board.getByRole("button", { name: "展开背板" }).click();
        await frame.locator('[data-node-id="frame-child"]').waitFor();
        assert.equal(await board.getAttribute("data-canvas-frame-collapsed"), "false");
        await folder.getByRole("button", { name: "打开文件夹" }).click({ timeout: 5000 });
        await frame.locator('[data-node-id="folder-child"]').waitFor();
        await frame.locator('[data-node-id="frame-child"] .canvas-node-shell').click();
        assert.equal(await frame.locator('[data-node-id="frame-child"]').getAttribute("data-node-selected"), "true");
        assert.equal(await frame.locator('[data-canvas-connection-id="edge"]').count(), 1);
        await board.getByRole("button", { name: "折叠背板" }).click();
        assert.equal(await frame.locator('[data-node-id="frame-child"]').count(), 0);
        await folder.getByRole("button", { name: "折叠背板" }).click();
        assert.equal(await frame.locator('[data-node-id="folder-child"]').count(), 0);
        await page.waitForTimeout(1200);
        assert.deepEqual(writes, []);
        assert.equal(canvas.nodes[0].metadata.frame.collapsed, true);
        assert.equal(canvas.nodes[2].metadata.frame.collapsed, true);
        assert.deepEqual(errors, []);
    } finally {
        await context.close();
        await browser.close();
    }
});
