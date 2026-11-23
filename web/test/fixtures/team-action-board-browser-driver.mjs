import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.argv[2];
const browser = await chromium.launch({ headless: true });
const calls = [], submissions = [], errors = [];
let dropped = false, holdSync = false, syncReads = 0;
let notifyHeld, releaseHeld;
const held = new Promise((resolve) => { notifyHeld = resolve; });
const proceed = new Promise((resolve) => { releaseHeld = resolve; });
async function open(context, suffix) {
    const page = await context.newPage();
    page.setDefaultTimeout(20000);
    page.on("pageerror", (error) => errors.push(error.message));
    await page.route("**/*", async (route) => {
        const request = route.request();
        const url = new URL(request.url());
        if (url.origin !== origin || (url.pathname.startsWith("/api/") && !url.pathname.startsWith("/api/team/"))) {
            errors.push(`unexpected route ${url.pathname}`);
            return route.abort();
        }
        if (url.pathname.startsWith("/api/")) calls.push(`${request.method()} ${url.pathname}`);
        if (holdSync && request.method() === "GET" && url.pathname === "/api/team/canvases/action-canvas" && ++syncReads === 2) {
            holdSync = false;
            const response = await route.fetch();
            notifyHeld();
            await proceed;
            return route.fulfill({ response });
        }
        if (url.pathname === "/api/team/generation/batch/submit") {
            submissions.push(request.postDataJSON());
            if (!dropped) {
                const response = await route.fetch();
                assert.equal(response.status(), 200);
                dropped = true;
                return route.abort("connectionreset");
            }
        }
        return route.continue();
    });
    await page.goto(`${origin}/fixture${suffix}`);
    await page.locator("#status").getByText("ready", { exact: true }).waitFor();
    return page;
}
async function startQuote(page) {
    await page.getByRole("button", { name: "生成动作板" }).click();
    await page.locator("#status").getByText("quote:16", { exact: true }).waitFor();
    const quote = await page.evaluate(() => window.lastActionQuote);
    assert.equal(quote.totalTasks, 2);
    assert.equal(quote.items.length, 2);
    assert.ok(quote.items.every((item) => item.count === 1 && item.quote.pricing.kind === "image" && item.quote.pricing.points === 8));
    return quote;
}
try {
    const context = await browser.newContext({ serviceWorkers: "block" });
    const editor = await open(context, "?role=editor");
    const firstQuote = await startQuote(editor);
    await editor.evaluate(() => window.answerActionQuote(false));
    await editor.locator("#status").getByText("cancelled", { exact: true }).waitFor();
    assert.equal(submissions.length, 0);
    const before = await editor.evaluate(async () => (await (await fetch(`/api/team/canvases/${window.actionFixture.canvasId}`)).json()).data);
    const boards = before.nodes.filter((node) => node.metadata?.workflowKind === "action_board");
    assert.equal(boards.length, 2);
    assert.ok(boards.some((node) => node.id === "existing-board"));
    for (const board of boards) {
        assert.equal(board.metadata.actionBoardRows, 4);
        assert.equal(board.metadata.actionBoardColumns, 3);
        assert.match(board.metadata.prompt, /严格 3 列 4 行/);
        assert.equal(board.metadata.count, 1);
    }
    assert.equal((await editor.evaluate(async () => (await (await fetch("/api/team/points")).json()).data)).account.balance, 100);
    const secondQuote = await startQuote(editor);
    assert.deepEqual(secondQuote.items.map((item) => item.quote.nodeId), firstQuote.items.map((item) => item.quote.nodeId));
    await editor.evaluate(() => window.answerActionQuote(true));
    await editor.locator("#status").getByText(/error:.*尚未确认/).waitFor();
    assert.equal(dropped, true);
    assert.equal(submissions.length, 1);
    await editor.reload();
    await editor.locator("#status").getByText("ready", { exact: true }).waitFor();
    await editor.evaluate(() => window.holdActionIntentRead());
    await editor.getByRole("button", { name: "生成动作板" }).click();
    await editor.waitForFunction(() => window.actionIntentHeld === true);
    await editor.evaluate(() => { window.switchActionScope(); window.restoreActionScope(); window.releaseActionIntentRead(); });
    await editor.locator("#status").getByText(/^error:/).waitFor();
    assert.equal(submissions.length, 1);
    holdSync = true;
    await editor.getByRole("button", { name: "生成动作板" }).click();
    let timeout;
    try { await Promise.race([held, new Promise((_, reject) => { timeout = setTimeout(() => reject(new Error("sync read did not start")), 15000); })]); }
    finally { clearTimeout(timeout); }
    await editor.evaluate(() => window.switchActionScope());
    releaseHeld();
    await editor.locator("#status").getByText(/error:.*尚未确认/).waitFor();
    const otherScope = await editor.evaluate(() => window.currentActionCanvas());
    assert.equal(otherScope.title, "其他团队同编号画布");
    assert.equal(otherScope.nodes.length, 0);
    await editor.evaluate(() => window.restoreActionScope());
    await editor.getByRole("button", { name: "生成动作板" }).click();
    await editor.locator("#status").getByText("recovered", { exact: true }).waitFor();
    assert.equal(submissions.length, 3);
    assert.deepEqual(submissions[1], submissions[0]);
    assert.deepEqual(submissions[2], submissions[0]);
    const after = await editor.evaluate(async () => (await (await fetch(`/api/team/canvases/${window.actionFixture.canvasId}`)).json()).data);
    assert.deepEqual(after.nodes.filter((node) => node.metadata?.workflowKind === "action_board").map((node) => node.id), boards.map((node) => node.id));
    assert.ok(after.nodes.filter((node) => node.metadata?.workflowKind === "action_board").every((node) => node.metadata.taskId));
    await context.close();

    const conflictContext = await browser.newContext({ serviceWorkers: "block" });
    const conflict = await open(conflictContext, "?role=editor&conflict=1");
    await startQuote(conflict);
    const changeStatus = await conflict.evaluate(async () => {
        const { canvasId, otherToken } = window.actionFixture;
        const headers = { Authorization: `Bearer ${otherToken}` };
        const current = (await (await fetch(`/api/team/canvases/${canvasId}`, { headers })).json()).data;
        const response = await fetch(`/api/team/canvases/${canvasId}`, { method: "PUT", headers: { ...headers, "Content-Type": "application/json" }, body: JSON.stringify({ revision: current.revision, document: { title: "另一成员修改", nodes: current.nodes, connections: current.connections } }) });
        return response.status;
    });
    assert.equal(changeStatus, 200);
    const conflictResponse = conflict.waitForResponse((response) => new URL(response.url()).pathname === "/api/team/generation/batch/submit");
    await conflict.evaluate(() => window.answerActionQuote(true));
    assert.equal((await conflictResponse).status(), 409);
    await conflict.locator("#status").getByText(/^error:/).waitFor();
    assert.equal(submissions.length, 4);
    assert.equal((await conflict.evaluate(async () => (await (await fetch("/api/team/points")).json()).data)).account.balance, 84);
    await conflictContext.close();

    const viewerContext = await browser.newContext({ serviceWorkers: "block" });
    const viewer = await open(viewerContext, "?role=viewer");
    await viewer.getByRole("button", { name: "生成动作板" }).click();
    await viewer.locator("#status").getByText(/error:.*没有生成权限/).waitFor();
    const deniedQuote = await viewer.evaluate(async () => {
        const response = await fetch("/api/team/generation/batch/quote", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ canvasId: window.actionFixture.canvasId, items: [{ nodeId: "existing-board", count: 1 }] }) });
        return response.status;
    });
    assert.equal(deniedQuote, 403);
    assert.equal(submissions.length, 4);
    const deniedSubmit = await viewer.evaluate(async () => {
        const response = await fetch("/api/team/generation/batch/submit", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ operationId: "viewer-bypass", canvasId: window.actionFixture.canvasId, canvasRevision: 1, items: [{ nodeId: "existing-board", count: 1, configRevision: 0, rateRevision: 0 }] }) });
        return response.status;
    });
    assert.equal(deniedSubmit, 403);
    assert.equal(submissions.length, 5);
    await viewerContext.close();
    assert.ok(calls.every((call) => call.includes(" /api/team/")));
    assert.deepEqual(errors, []);
    process.stdout.write("team action board browser fixture passed\n");
} finally {
    await browser.close();
}
