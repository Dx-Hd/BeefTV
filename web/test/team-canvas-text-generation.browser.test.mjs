import { test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.TEAM_UNIFIED_FIXTURE_URL;

test("团队文本生成确认积分并在丢失回执后恢复原操作和结果", { skip: !origin, timeout: 150000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
    const page = await context.newPage();
    page.setDefaultTimeout(20000);
    const calls = [];
    const operations = [];
    const errors = [];
    const member = { id: "member", teamId: "team", login: "fixture", displayName: "测试成员", role: "editor", active: true };
    let canvas = {
        id: "canvas", title: "团队画布", revision: 1, createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z",
        nodes: [{ id: "text", type: "text", title: "文本生成", position: { x: 380, y: 80 }, width: 300, height: 240, metadata: { composerContent: "写一个小故事", prompt: "写一个小故事", model: "fixture::text" } }], connections: [],
    };
    let charge;
    let rewriteCharge;
    let originalRequest;
    const quotedNodeIds = [];
    let ready = false;
    let quoteFails = true;
    let textCatalogAvailable = false;
    page.on("pageerror", (error) => errors.push(error.message));
    await context.route("**/*", async (route) => {
        const request = route.request();
        const url = new URL(request.url());
        if (url.origin !== origin) return route.abort();
        if (!url.pathname.startsWith("/api/")) return route.continue();
        calls.push(`${request.method()} ${url.pathname}`);
        const reply = (data) => route.fulfill({ json: { code: 0, data, msg: "ok" } });
        if (url.pathname === "/api/team/login") return reply({ member, session: "fixture-session" });
        if (url.pathname === "/api/team/me") return reply(member);
        if (url.pathname === "/api/team/points") return reply({ account: { balance: 100 }, events: [] });
        if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/resources", "/api/team/point-rates", "/api/team/image-point-rates", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
        if (url.pathname === "/api/team/models") return reply({ models: [] });
        if (url.pathname === "/api/team/text-models") return textCatalogAvailable ? reply({ models: [{ modelKey: "fixture::text", displayName: "测试文本模型", capability: "text", protocol: "chat-completion", pointsPerCall: 7, maxOutputTokens: 100, configRevision: 4, rateRevision: 5 }] }) : route.fulfill({ status: 404, json: { code: 404, msg: "文本目录尚未挂载" } });
        if (url.pathname === "/api/team/canvases") return reply([canvas]);
        if (url.pathname === "/api/team/canvases/canvas/revision") return reply({ revision: canvas.revision });
        if (url.pathname === "/api/team/canvases/canvas" && request.method() === "GET") return reply(canvas);
        if (url.pathname === "/api/team/canvases/canvas" && request.method() === "PUT") {
            assert.equal(request.headers().authorization, "Bearer fixture-session");
            const body = request.postDataJSON();
            assert.equal(body.revision, canvas.revision);
            canvas = { ...canvas, ...body.document, revision: canvas.revision + 1 };
            return reply({ document: canvas });
        }
        if (url.pathname === "/api/team/text-generation/quote") {
            if (quoteFails) { quoteFails = false; return route.fulfill({ status: 503, json: { code: 503, msg: "合成报价不可用" } }); }
            const body = request.postDataJSON();
            const target = canvas.nodes.find((node) => node.id === body.nodeId);
            assert.equal(body.canvasId, "canvas");
            assert.equal(body.maxOutputTokens, 100);
            assert.equal(target.metadata.model, "fixture::text");
            if (body.nodeId === "text") assert.equal(target.metadata.composerContent, "写一个小故事");
            else {
                assert.equal(canvas.nodes.find((node) => node.id === "text").metadata.content, "这是合成的文本结果。");
                assert.equal(target.metadata.composerContent, "请根据要求修改以下文本。\n\n原文：\n这是合成的文本结果。\n\n修改要求：\n写得更简洁");
                assert.equal(target.metadata.content || "", "");
                assert.equal(target.metadata.taskId || "", "");
                assert.equal(canvas.connections.some((edge) => edge.toNodeId === target.id), false);
            }
            quotedNodeIds.push(body.nodeId);
            return reply({ canvasId: "canvas", nodeId: body.nodeId, canvasRevision: canvas.revision, configRevision: 4, pricing: { rateRevision: 5, modelKey: "fixture::text", kind: "text", points: 7, maxOutputTokens: 100 } });
        }
        if (url.pathname === "/api/team/text-generation/submit") {
            const body = request.postDataJSON();
            assert.equal(request.headers().authorization, "Bearer fixture-session");
            operations.push(body.operationId);
            if (body.nodeId !== "text") {
                assert.equal(body.canvasRevision, canvas.revision);
                rewriteCharge = { id: "rewrite-charge", teamId: "team", memberId: "member", canvasId: "canvas", nodeId: body.nodeId, taskId: "rewrite-task", kind: "text", modelKey: "fixture::text", canvasRevision: body.canvasRevision, configRevision: body.configRevision, rateRevision: body.rateRevision, status: "reserved", points: 7 };
                canvas = { ...canvas, revision: canvas.revision + 1, nodes: canvas.nodes.map((node) => node.id === body.nodeId ? { ...node, metadata: { ...node.metadata, taskId: "rewrite-task", status: "loading", taskStatus: "running" } } : node) };
                return reply({ charge: rewriteCharge, replayed: false });
            }
            if (!charge) {
                assert.equal(body.canvasRevision, canvas.revision);
                originalRequest = body;
                charge = { id: "charge", teamId: "team", memberId: "member", canvasId: "canvas", nodeId: "text", taskId: "text-task", kind: "text", modelKey: "fixture::text", canvasRevision: body.canvasRevision, configRevision: body.configRevision, rateRevision: body.rateRevision, status: "reserved", points: 7 };
                canvas = { ...canvas, revision: canvas.revision + 1, nodes: canvas.nodes.map((node) => node.id === "text" ? { ...node, metadata: { ...node.metadata, taskId: "text-task", status: "loading", taskStatus: "running" } } : node) };
                return route.abort("failed");
            }
            assert.deepEqual(body, originalRequest);
            return reply({ charge, replayed: true });
        }
        if (url.pathname === "/api/team/text-generation/task/text-task") return reply({ charge: { ...charge, status: ready ? "settled" : "reserved" }, taskStatus: ready ? "succeeded" : "running", progress: ready ? 100 : 10, outcome: ready ? { phase: "ready", regenerate: "allowed", reason: "result_ready" } : { phase: "running", regenerate: "blocked", reason: "task_running" } });
        if (url.pathname === "/api/team/text-generation/task/rewrite-task") return reply({ charge: rewriteCharge, taskStatus: "running", progress: 10, outcome: { phase: "running", regenerate: "blocked", reason: "task_running" } });
        if (url.pathname === "/api/team/text-generation/task/text-task/cancel") return reply({ charge, taskStatus: "running", progress: 10, outcome: { phase: "retrievable", regenerate: "blocked", reason: "submission_unknown" } });
        if (url.pathname === "/api/team/text-generation/task/text-task/recover") return reply({ charge: { ...charge, status: "settled" }, text: "这是合成的文本结果。" });
        return route.fulfill({ status: 404, json: { code: 404, msg: "未配置的测试接口" } });
    });
    try {
        await page.goto(`${origin}/team.html`);
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill("team");
        await page.getByLabel("成员账号").fill("fixture");
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        const unavailableResponse = page.waitForResponse((response) => new URL(response.url()).pathname === "/api/team/text-models" && response.status() === 404);
        await page.getByRole("listitem").filter({ hasText: "团队画布" }).getByRole("button", { name: "打开", exact: true }).click();
        await unavailableResponse;
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        await frame.locator('[data-node-id="text"]').click();
        await frame.getByRole("textbox", { name: "文本提示词" }).waitFor();
        const unavailable = frame.getByRole("button", { name: "暂无可用的团队文本模型" });
        await unavailable.waitFor();
        assert.equal(await unavailable.isDisabled(), true);
        textCatalogAvailable = true;
        await frame.locator("body").evaluate(() => window.dispatchEvent(new Event("focus")));
        await frame.getByText("测试文本模型", { exact: true }).first().waitFor();
        await frame.getByText("积分待报价", { exact: true }).first().waitFor();
        await frame.getByRole("button", { name: "生成", exact: true }).click();
        const quoteError = frame.getByRole("dialog").filter({ hasText: "团队生成提示" });
        await quoteError.getByText("合成报价不可用。本次尚未提交生成。", { exact: true }).waitFor({ state: "visible" });
        assert.equal(operations.length, 0);
        await quoteError.getByRole("button", { name: "知道了" }).click();
        await frame.getByRole("button", { name: "生成", exact: true }).click();
        const confirmation = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
        await confirmation.getByText(/预计使用 7 积分/).waitFor();
        await confirmation.getByRole("button", { name: "取消", exact: true }).click();
        assert.equal(operations.length, 0);
        await frame.getByRole("button", { name: "生成", exact: true }).click();
        await confirmation.getByText(/预计使用 7 积分/).waitFor();
        const firstSubmit = page.waitForRequest((req) => req.method() === "POST" && new URL(req.url()).pathname === "/api/team/text-generation/submit");
        await confirmation.getByRole("button", { name: "确认生成", exact: true }).click();
        await firstSubmit;
        await frame.getByText(/文本生成结果尚未确认/).first().waitFor({ state: "visible" });
        assert.equal(operations.length, 1);
        await frame.getByRole("dialog").filter({ hasText: "团队生成提示" }).getByRole("button", { name: "稍后" }).click();
        await page.locator('iframe[title="团队画布"]').evaluate((element) => element.contentWindow.location.reload());
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        await page.waitForResponse((response) => response.request().method() === "POST" && new URL(response.url()).pathname === "/api/team/text-generation/submit" && response.ok(), { timeout: 30000 }).catch(async (error) => { if (operations.length < 2) throw error; });
        assert.deepEqual(operations, [originalRequest.operationId, originalRequest.operationId]);
        const recoveryNotice = frame.getByRole("dialog").filter({ hasText: "已核对原生成操作" });
        await recoveryNotice.getByText(/本次没有重新生成/).waitFor({ state: "visible" });
        await recoveryNotice.getByRole("button", { name: "知道了" }).click();
        const taskPanel = frame.getByRole("region", { name: "当前画布生成任务" });
        await taskPanel.getByRole("button", { name: /生成任务/ }).first().click();
        await taskPanel.locator("article button").first().click();
        await taskPanel.getByRole("button", { name: "取消任务", exact: true }).click();
        const cancelDialog = frame.getByRole("dialog").filter({ hasText: "取消生成任务" });
        await cancelDialog.getByText(/积分是否退还取决于任务状态/).waitFor();
        const cancellation = page.waitForResponse((response) => response.request().method() === "POST" && new URL(response.url()).pathname === "/api/team/text-generation/task/text-task/cancel" && response.ok());
        await cancelDialog.getByRole("button", { name: "取消任务", exact: true }).click();
        await cancellation;
        assert.equal(operations.length, 2);
        ready = true;
        await frame.getByText("这是合成的文本结果。", { exact: true }).first().waitFor({ timeout: 45000 });
        assert.equal(canvas.nodes.find((node) => node.id === "text").metadata.content, "这是合成的文本结果。");
        assert.equal(operations.length, 2);
        await frame.locator('[data-node-id="text"]').click();
        await frame.getByRole("textbox", { name: "文本提示词" }).fill("写得更简洁");
        await frame.getByRole("button", { name: "生成", exact: true }).click();
        await confirmation.getByText(/预计使用 7 积分/).waitFor();
        await confirmation.getByText("实际发送的提示词", { exact: true }).waitFor();
        await confirmation.getByText(/原文：[\s\S]*这是合成的文本结果。[\s\S]*修改要求：[\s\S]*写得更简洁/).waitFor();
        const rewriteId = quotedNodeIds.at(-1);
        assert.notEqual(rewriteId, "text");
        await confirmation.getByRole("button", { name: "取消", exact: true }).click();
        assert.equal(operations.length, 2);
        await frame.getByRole("button", { name: "生成", exact: true }).click();
        await confirmation.getByText(/预计使用 7 积分/).waitFor();
        assert.equal(quotedNodeIds.at(-1), rewriteId);
        const rewriteSubmit = page.waitForResponse((response) => response.request().method() === "POST" && new URL(response.url()).pathname === "/api/team/text-generation/submit" && response.ok());
        await confirmation.getByRole("button", { name: "确认生成", exact: true }).click();
        await rewriteSubmit;
        assert.equal(operations.length, 3);
        assert.equal(canvas.nodes.find((node) => node.id === "text").metadata.content, "这是合成的文本结果。");
        assert.equal(canvas.nodes.filter((node) => node.id === rewriteId).length, 1);
        assert.ok(calls.every((call) => call.includes(" /api/team/")));
        assert.equal(calls.some((call) => call.includes("/api/team/generation/task/text-task")), false);
        assert.deepEqual(errors, []);
    } catch (error) {
        console.error({ calls, operations, errors, canvas, frame: await page.locator('iframe[title="团队画布"]').count() ? (await page.frameLocator('iframe[title="团队画布"]').locator("body").innerText()).slice(0, 2500) : "" });
        throw error;
    } finally {
        await context.close();
        await browser.close();
    }
});
