import assert from "node:assert/strict";
import { chromium } from "playwright";

const [vite, backend, teamId] = process.argv.slice(2);
for (const address of [vite, backend]) {
    const url = new URL(address);
    assert.equal(url.protocol, "http:");
    assert.equal(url.hostname, "127.0.0.1");
}
const browser = await chromium.launch({ headless: true });
const calls = [], submissions = [], errors = [];
async function open(role) {
    const context = await browser.newContext({ viewport: { width: 1440, height: 960 }, serviceWorkers: "block" });
    const page = await context.newPage();
    page.setDefaultTimeout(30000);
    page.on("pageerror", (error) => errors.push(error.message));
    await context.route("**/*", async (route) => {
        const request = route.request();
        const url = new URL(request.url());
        if (url.origin !== vite) return route.abort();
        if (!url.pathname.startsWith("/api/")) return route.continue();
        calls.push(`${request.method()} ${url.pathname}`);
        if (request.method() === "POST" && url.pathname === "/api/team/generation/batch/submit") submissions.push(request.postDataJSON());
        if (request.method() === "POST" && !url.pathname.startsWith("/api/team/")) {
            errors.push(`unexpected personal write ${url.pathname}`);
            return route.abort();
        }
        const response = await route.fetch({ url: `${backend}${url.pathname}${url.search}` });
        return route.fulfill({ response });
    });
    await page.goto(`${vite}/team.html`);
    await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
    await page.getByLabel("团队编号").fill(teamId);
    await page.getByLabel("成员账号").fill(role);
    await page.getByLabel("密码").fill("fixture-password");
    await page.getByRole("button", { name: /^登\s*录$/ }).click();
    await page.getByRole("listitem").filter({ hasText: "动作拆分 ui-canvas" }).getByRole("button", { name: "打开", exact: true }).click();
    const frame = page.frameLocator('iframe[title="团队画布"]');
    await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
    return { context, page, frame };
}
async function quote(frame) {
    await frame.locator('[data-node-id="script"]').getByRole("button", { name: "更多操作" }).click();
    await frame.getByRole("menuitem", { name: "生成动作拆分 12 宫格" }).click();
    const dialog = frame.getByRole("dialog").filter({ hasText: "确认团队动作拆分生成" });
    await dialog.getByText(/生成 2 项.*18 积分/).waitFor();
    return dialog;
}
async function personalRegression() {
    const context = await browser.newContext({ viewport: { width: 1440, height: 960 }, serviceWorkers: "block" });
    const page = await context.newPage();
    const personalCalls = [], tasks = [], browserMessages = [];
    let project = {
        id: "personal-canvas", title: "个人动作拆分", revision: 0, createdAt: "2026-01-01T00:00:00Z", updatedAt: "2026-01-01T00:00:00Z",
        viewport: { x: 0, y: 0, k: 1 }, backgroundMode: "grid", connections: [],
        nodes: [{ id: "script", type: "script", title: "分镜", position: { x: 80, y: 60 }, width: 920, height: 360, metadata: { storyboard: {
            rows: [{ id: "row-a", shotNumber: 1, durationSeconds: 6, plotDescription: "红色小船", videoMotionPrompt: "红色小船", characters: [], assetBindings: [] },
                { id: "row-b", shotNumber: 2, durationSeconds: 6, plotDescription: "蓝色天空", videoMotionPrompt: "蓝色天空", characters: [], assetBindings: [] }],
            visibleColumns: ["shotNumber"], referenceNodeIds: [],
        } } }],
    };
    page.on("pageerror", (error) => errors.push(error.message));
    page.on("console", (message) => { if (message.type() === "error") browserMessages.push(message.text()); });
    page.on("response", (response) => { if (response.status() >= 400) browserMessages.push(`${response.status()} ${new URL(response.url()).pathname}`); });
    await context.route("**/*", async (route) => {
        const request = route.request();
        const url = new URL(request.url());
        if (url.origin !== vite) return route.abort();
        if (url.pathname === "/personal-action-board-fixture") return route.fulfill({ contentType: "text/html", body: '<meta charset="utf-8"><div id="root"></div><script type="module" src="/test/fixtures/personal-action-board-canvas.tsx"></script>' });
        if (!url.pathname.startsWith("/api/")) return route.continue();
        personalCalls.push(`${request.method()} ${url.pathname}`);
        const reply = (data) => route.fulfill({ json: { code: 0, msg: "ok", data } });
        if (url.pathname.startsWith("/api/team/")) {
            errors.push(`unexpected personal team call ${url.pathname}`);
            return route.abort();
        }
        if (url.pathname === "/api/canvas-projects/personal-canvas") return reply({ project });
        if (url.pathname === "/api/ops/canvas.document.commit" && request.method() === "POST") {
            const body = request.postDataJSON();
            assert.equal(body.params.expectedRevision, project.revision);
            project = { ...body.params.document, revision: project.revision + 1 };
            return reply({ revision: project.revision, result: { canvasId: project.id, revision: project.revision, title: project.title, updatedAt: project.updatedAt } });
        }
        if (url.pathname === "/api/points/estimate" && request.method() === "POST") return reply({ items: [], summary: { amount: 6, priced: 2, unknown: 0, text: "预计使用 6 积分" } });
        if (url.pathname === "/api/tasks" && request.method() === "POST") {
            const input = request.postDataJSON();
            const task = { id: `personal-task-${tasks.length + 1}`, projectId: input.projectId, type: input.type, prompt: input.prompt, clientOperationId: input.input?.metadata?.clientOperationId, status: "running", stage: "假任务处理中", progress: 10, attempts: 1, createdAt: "2026-01-01T00:00:00Z", updatedAt: "2026-01-01T00:00:00Z", inputJson: JSON.stringify({ mode: input.input?.mode, metadata: input.input?.metadata }) };
            tasks.push({ input, task });
            return reply(task);
        }
        if (url.pathname === "/api/tasks") return reply(tasks.map(({ task }) => task));
        if (url.pathname.startsWith("/api/tasks/personal-task-")) return reply(tasks.find(({ task }) => url.pathname.endsWith(task.id))?.task);
        if (url.pathname === "/api/assets") return reply({ assets: [], page: 1, pageSize: 100, total: 0, hasMore: false });
        return reply([]);
    });
    try {
        await page.goto(`${vite}/personal-action-board-fixture`);
        await page.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        const action = async () => {
            await page.locator('[data-node-id="script"]').getByRole("button", { name: "更多操作" }).click();
            await page.getByRole("menuitem", { name: "生成动作拆分 12 宫格" }).click();
            const dialog = page.getByRole("dialog").filter({ hasText: "确认提交 2 个动作板生成任务" });
            await dialog.getByText("预计使用 6 积分", { exact: false }).waitFor();
            return dialog;
        };
        let dialog = await action();
        await dialog.getByRole("button", { name: /^取\s*消$/ }).click();
        assert.equal(tasks.length, 0);
        dialog = await action();
        await dialog.getByRole("button", { name: "确认生成", exact: true }).click();
        await page.evaluate(async () => { window.actionCanvasStore = (await import("/src/stores/canvas/use-canvas-store.ts")).useCanvasStore; });
        await page.waitForFunction(() => {
            const nodes = window.actionCanvasStore.getState().openProject("personal-canvas")?.nodes || [];
            return nodes.filter((node) => node.metadata?.workflowKind === "action_board" && node.metadata?.taskId).length === 2;
        }, null, { timeout: 60000 });
        assert.equal(tasks.length, 2);
        assert.ok(tasks.every(({ input }) => input.projectId === "personal-canvas" && input.input?.mode === "image"));
        assert.equal(personalCalls.some((call) => call.includes("/api/team/")), false);
    } catch (error) {
        console.error({ personalCalls, tasks: tasks.length, browserMessages, body: await page.locator("body").innerText().catch(() => "") });
        throw error;
    } finally {
        await context.unrouteAll({ behavior: "ignoreErrors" });
        await context.close();
    }
}
try {
    const editor = await open("editor");
    let dialog = await quote(editor.frame);
    await dialog.getByRole("button", { name: "取消", exact: true }).click();
    assert.equal(submissions.length, 0);
    dialog = await quote(editor.frame);
    const iframe = await editor.page.locator('iframe[title="团队画布"]').elementHandle();
    const content = await iframe.contentFrame();
    await content.evaluate(async () => {
        const scopes = await import("/src/lib/user-scope.ts");
        window.originalActionScope = scopes.getActiveUserScope();
        scopes.setActiveUserScope("fixture-other-team", { persist: false });
    });
    await dialog.getByRole("button", { name: "确认生成", exact: true }).click();
    await editor.frame.getByRole("dialog").filter({ hasText: "团队动作拆分提示" }).getByRole("button", { name: "知道了" }).click();
    assert.equal(submissions.length, 0);
    await content.evaluate(async () => { const scopes = await import("/src/lib/user-scope.ts"); scopes.setActiveUserScope(window.originalActionScope, { persist: false }); });
    dialog = await quote(editor.frame);
    const response = editor.page.waitForResponse((item) => new URL(item.url()).pathname === "/api/team/generation/batch/submit");
    await dialog.getByRole("button", { name: "确认生成", exact: true }).click();
    assert.equal((await response).status(), 200);
    const success = editor.frame.getByRole("dialog").filter({ hasText: "动作拆分任务已提交" });
    await success.getByText("请在画布中查看生成状态。").waitFor();
    await success.getByRole("button", { name: "知道了" }).click();
    await content.evaluate(async () => { window.actionCanvasStore = (await import("/src/stores/canvas/use-canvas-store.ts")).useCanvasStore; });
    await content.waitForFunction(() => {
        const nodes = window.actionCanvasStore.getState().openProject("ui-canvas")?.nodes || [];
        return nodes.filter((node) => node.metadata?.workflowKind === "action_board" && node.metadata?.taskId).length === 2;
    }, null, { timeout: 30000 });
    assert.equal(submissions.length, 1);
    assert.equal(submissions[0].canvasId, "ui-canvas");
    assert.equal(submissions[0].items.length, 2);
    await editor.context.unrouteAll({ behavior: "ignoreErrors" });
    await editor.context.close();

    const viewer = await open("viewer");
    assert.equal(await viewer.frame.locator('[data-node-id="script"]').getByRole("button", { name: "更多操作" }).count(), 0);
    assert.equal(submissions.length, 1);
    await viewer.context.unrouteAll({ behavior: "ignoreErrors" });
    await viewer.context.close();
    await personalRegression();
    assert.deepEqual(errors, []);
    process.stdout.write("real action board canvas passed\n");
} catch (error) {
    console.error({ calls, submissions, errors });
    throw error;
} finally {
    await browser.close();
}
