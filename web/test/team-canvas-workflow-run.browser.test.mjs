import { test } from "node:test";
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { chromium } from "playwright";

const origin = process.env.TEAM_WORKFLOW_FIXTURE_URL;
const executablePath = [process.env.CHROME_PATH, "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe", "C:/Program Files/Google/Chrome/Application/chrome.exe"].find(path => path && existsSync(path));
const definition = { version: 1, presentationVersion: 1, nodes: [{ id: "picture", title: "生成图片", mediaType: "image", role: "operation", operationId: "generate.image", operationVersion: 1, config: { modelOption: "fixture::image", prompt: "合成图片", size: "1024x1024", quality: "standard" } }], edges: [], outputNodeIds: ["picture"] };
const textDefinition = { ...definition, nodes: [{ ...definition.nodes[0], config: { ...definition.nodes[0].config, prompt: "画 @[node:words] 的舞台" } }, { id: "words", title: "文本输入", mediaType: "text", role: "input" }], edges: [{ fromNodeId: "words", toNodeId: "picture", fromPort: "output", toPort: "prompt" }] };
const chainDefinition = { ...definition, nodes: [definition.nodes[0], { ...definition.nodes[0], id: "picture2", title: "后续图片", config: { ...definition.nodes[0].config, prompt: "参考上一步" } }], edges: [{ fromNodeId: "picture", toNodeId: "picture2", fromPort: "output", toPort: "referenceImages" }], outputNodeIds: ["picture2"] };
const branchDefinition = { ...chainDefinition, nodes: [...chainDefinition.nodes, { ...chainDefinition.nodes[1], id: "picture3", title: "分支图片", config: { ...chainDefinition.nodes[1].config, prompt: "引用第一张" } }], edges: [...chainDefinition.edges, { fromNodeId: "picture", toNodeId: "picture3", fromPort: "output", toPort: "referenceImages" }], outputNodeIds: ["picture3", "picture"] };
const multiDefinition = { ...branchDefinition, edges: [{ fromNodeId: "picture", toNodeId: "picture3", fromPort: "output", toPort: "referenceImages", order: 1 }, { fromNodeId: "picture2", toNodeId: "picture3", fromPort: "output", toPort: "referenceImages", order: 0 }], outputNodeIds: ["picture3"] };
const mixedDefinition = { ...multiDefinition, nodes: [{ ...multiDefinition.nodes[0], config: { ...multiDefinition.nodes[0].config, prompt: "画 @[node:words] 的舞台" } }, ...multiDefinition.nodes.slice(1), { id: "words", title: "文本输入", mediaType: "text", role: "input" }], edges: [...multiDefinition.edges, { fromNodeId: "words", toNodeId: "picture", fromPort: "output", toPort: "prompt" }] };
const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=", "base64");

async function openFixture(role = "editor", workflowDefinition = definition) {
    assert.match(origin || "", /^http:\/\/127\.0\.0\.1:\d+$/);
    const browser = await chromium.launch({ headless: true, executablePath, timeout: 20000 });
    const context = await browser.newContext({ viewport: { width: 1440, height: 1000 } });
    // Keep Vite hot updates and external WebSockets out of the isolated fixture.
    await context.routeWebSocket(/.*/, socket => socket.send('{"type":"connected"}'));
    const page = await context.newPage();
    page.setDefaultTimeout(20000);
    const errors = [], calls = [], confirmed = [];
    const member = { id: "member", teamId: "team", login: "fixture", displayName: "测试成员", role, active: true };
    let canvas = { id: "canvas", title: "合成工作流画布", revision: 1, createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z", viewport: { x: 0, y: 0, k: 1 }, nodes: [
        { id: "frame", type: "reusable-workflow", title: "工作流", position: { x: 40, y: 80 }, width: 760, height: 680 },
        { id: "instance", type: "workflow-control", title: "合成流程", parentId: "frame", position: { x: 80, y: 140 }, width: 680, height: 180, metadata: { reusableWorkflow: { layoutVersion: 1, templateId: "template", templateRevision: 1, definition: workflowDefinition } } },
        { id: "slot", type: "image", title: "生成图片", parentId: "frame", position: { x: 80, y: 400 }, width: 300, height: 260, metadata: { nodeRole: "result", status: "idle", workflowSlot: { instanceId: "instance", nodeId: "picture", role: "operation", mediaType: "image" } } },
    ], connections: [] };
    const textInput = workflowDefinition.nodes.find(node => node.role === "input" && node.mediaType === "text");
    const chain = workflowDefinition.nodes.filter(node => node.role === "operation").length > 1;
    const slotFor = new Map(workflowDefinition.nodes.map((node, index) => [node.id, index === 0 ? "slot" : `slot-${index + 1}`]));
    const imageNodes = workflowDefinition.nodes.filter(node => node.role === "operation");
    const referenceEdges = workflowDefinition.edges.filter(edge => edge.toPort === "referenceImages");
    const queue = imageNodes.filter(node => !referenceEdges.some(edge => edge.toNodeId === node.id));
    const graphOrder = [];
    const remaining = new Map(imageNodes.map(node => [node.id, referenceEdges.filter(edge => edge.toNodeId === node.id).length]));
    while (queue.length) {
        const node = queue.shift();
        graphOrder.push(node);
        for (const edge of referenceEdges.filter(item => item.fromNodeId === node.id)) {
            const count = remaining.get(edge.toNodeId) - 1;
            remaining.set(edge.toNodeId, count);
            if (count === 0) queue.push(workflowDefinition.nodes.find(item => item.id === edge.toNodeId));
        }
    }
    for (const [index, node] of workflowDefinition.nodes.entries()) {
        if (index === 0) continue;
        canvas.nodes.push({ id: slotFor.get(node.id), type: node.mediaType, title: node.title, parentId: "frame", position: { x: 430, y: 400 + (index - 1) * 300 }, width: 300, height: 260, metadata: { nodeRole: "result", status: "idle", ...(node.role === "input" ? { content: "灯下的雨" } : {}), workflowSlot: { instanceId: "instance", nodeId: node.id, role: node.role, mediaType: node.mediaType } } });
    }
    canvas.connections.push(...workflowDefinition.edges.map((edge, index) => ({ id: `edge-${index}`, fromNodeId: slotFor.get(edge.fromNodeId), toNodeId: slotFor.get(edge.toNodeId) })));
    let run, dropConfirm = false, dropBeforeConfirm = false, dropBeforeStart = false, initialOperation, changeAfterStart = false;
    page.on("pageerror", error => errors.push(error.message));
    await context.route("**/*", async route => {
        const request = route.request();
        const url = new URL(request.url());
        if (url.origin !== origin) return route.abort();
        if (!url.pathname.startsWith("/api/")) return route.continue();
        calls.push(`${request.method()} ${url.pathname}`);
        const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
        if (!url.pathname.startsWith("/api/team/")) return route.fulfill({ status: 403, json: { code: 403, msg: "unexpected personal route" } });
        if (url.pathname === "/api/team/login") return reply({ member, session: "fixture-session" });
        if (request.headers().authorization !== "Bearer fixture-session") return route.fulfill({ status: 401, json: { code: 401, msg: "missing fixture session" } });
        if (url.pathname === "/api/team/me") return reply(member);
        if (url.pathname === "/api/team/points") return reply({ account: { balance: 100 }, events: [] });
        if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/resources", "/api/team/point-rates", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
        if (url.pathname === "/api/team/models") return reply({ models: [{ modelKey: "fixture::image", displayName: "测试图片模型", capability: "image", protocol: "openai" }] });
        if (url.pathname === "/api/team/text-models") return reply({ models: [] });
        if (url.pathname === "/api/team/image-point-rates") return reply([{ modelKey: "fixture::image", size: "1024x1024", quality: "standard", pointsPerImage: 8, allowReferenceImage: false }]);
        if (url.pathname === "/api/team/canvases") return reply([canvas]);
        if (url.pathname === "/api/team/canvases/canvas/revision") return reply({ revision: canvas.revision });
        if (url.pathname === "/api/team/canvases/canvas" && request.method() === "GET") return reply(canvas);
        if (url.pathname === "/api/team/canvases/canvas" && request.method() === "PUT") {
            const body = request.postDataJSON();
            if (body.revision !== canvas.revision) return route.fulfill({ status: 409, json: { code: 409, msg: "画布版本冲突" } });
            canvas = { ...canvas, ...body.document, revision: canvas.revision + 1 };
            return reply({ document: canvas });
        }
        if (url.pathname === "/api/team/canvas-workflow-runs" && request.method() === "GET") {
            assert.equal(url.searchParams.get("canvasId"), "canvas");
            assert.equal(url.searchParams.get("instanceId"), "instance");
            return reply({ run: run || null });
        }
        if (url.pathname === "/api/team/canvas-workflows/template/runs" && request.method() === "POST") {
            const body = request.postDataJSON();
            assert.equal(body.canvasRevision, canvas.revision);
            assert.equal(body.instanceId, "instance");
            assert.ok(body.clientOperationId);
            if (initialOperation) assert.equal(body.clientOperationId, initialOperation);
            initialOperation = body.clientOperationId;
            if (dropBeforeStart) { dropBeforeStart = false; return route.abort("failed"); }
            assert.equal(run, undefined);
            const sourceCanvasRevision = canvas.revision;
            const inputText = textInput ? canvas.nodes.find(node => node.id === slotFor.get(textInput.id))?.metadata?.content : undefined;
            const templatePrompt = workflowDefinition.nodes.find(node => node.id === "picture").config.prompt;
            const token = textInput ? `@[node:${textInput.id}]` : "";
            const prompt = textInput ? templatePrompt.includes(token) ? templatePrompt.split(token).join(inputText) : inputText : templatePrompt;
            canvas = { ...canvas, revision: canvas.revision + 1, nodes: canvas.nodes.map(node => node.id === "slot" ? { ...node, metadata: { workflowSlot: node.metadata.workflowSlot, nodeRole: "result", status: "idle", model: "fixture::image", prompt, composerContent: prompt, size: "1024x1024", quality: "standard", count: "1" } } : node) };
            run = { id: "run", teamId: "team", memberId: "member", clientOperationId: body.clientOperationId, canvasId: "canvas", instanceId: "instance", canvasNodeId: "slot", sourceCanvasRevision, canvasRevision: canvas.revision, templateId: "template", templateName: "合成流程", templateRevision: 1, status: "waiting_confirmation", points: 0, steps: [{ nodeId: "picture", title: "生成图片", status: "pending" }], outputs: [], createdAt: "2026-01-01T00:00:00Z", updatedAt: "2026-01-01T00:00:00Z" };
            if (chain) run = { ...run, stepCount: graphOrder.length, stepOperationId: `step:${graphOrder[0].id}`, steps: graphOrder.map(node => ({ nodeId: node.id, title: node.title, status: "pending" })) };
            if (changeAfterStart) canvas = { ...canvas, revision: canvas.revision + 1, nodes: canvas.nodes.map(node => node.id === "frame" ? { ...node, title: "其他成员的修改" } : node) };
            return reply(run);
        }
        if (url.pathname === "/api/team/canvas-workflow-runs/run" && request.method() === "GET") return reply(run);
        if (url.pathname === "/api/team/canvas-workflow-runs/run/retry-step") {
            assert.equal(run.status, "failed");
            assert.deepEqual(request.postDataJSON(), { failedTaskId: run.taskId });
            const index = run.stepIndex || 0;
            canvas = { ...canvas, revision: canvas.revision + 1, nodes: canvas.nodes.map(node => node.id === run.canvasNodeId
                ? { ...node, metadata: { ...node.metadata, taskId: undefined, taskStatus: undefined, status: "idle" } } : node) };
            run = { ...run, status: "waiting_confirmation", canRetryStep: false, taskId: undefined, chargeId: undefined, error: undefined, points: 0,
                stepOperationId: run.stepOperationId + ":retry", canvasRevision: canvas.revision,
                steps: run.steps.map((step,i) => i === index ? { ...step, status: "pending", taskId: undefined } : step) };
            return reply(run);
        }
        if (url.pathname === "/api/team/canvas-workflow-runs/run/next") {
            assert.equal(chain, true);
            assert.deepEqual(request.postDataJSON(), { afterStepOperationId: run.stepOperationId });
            assert.equal(run.status, "waiting_next");
            const index = (run.stepIndex || 0) + 1, next = graphOrder[index];
            const parents = referenceEdges.filter(edge => edge.toNodeId === next.id).sort((a, b) => (a.order || 0) - (b.order || 0)).map(edge => edge.fromNodeId);
            const referenceNodeIds = parents.map(parent => slotFor.get(parent));
            const referenceResourceIds = parents.map(parent => run.steps.find(step => step.nodeId === parent).resourceId);
            canvas = { ...canvas, revision: canvas.revision + 1, nodes: canvas.nodes.map(node => node.id === slotFor.get(next.id) ? { ...node, metadata: { workflowSlot: node.metadata.workflowSlot, nodeRole: "result", status: "idle", model: next.config.modelOption, prompt: next.config.prompt, composerContent: next.config.prompt, size: next.config.size, quality: next.config.quality, count: "1" } } : node) };
            run = { ...run, canvasNodeId: slotFor.get(next.id), canvasRevision: canvas.revision, stepIndex: index, stepOperationId: `step:${next.id}`, referenceNodeId: referenceNodeIds[0], referenceResourceId: referenceResourceIds[0], referenceNodeIds: referenceNodeIds.length ? referenceNodeIds : undefined, referenceResourceIds: referenceResourceIds.length ? referenceResourceIds : undefined, status: "waiting_confirmation", points: 0, taskId: undefined, chargeId: undefined };
            return reply(run);
        }
        if (url.pathname === "/api/team/canvas-workflow-runs/run/quote") return reply({ canvasId: "canvas", nodeId: run.canvasNodeId, canvasRevision: run.canvasRevision, configRevision: 4, ...(run.referenceNodeIds ? { referenceNodeIds: run.referenceNodeIds } : {}), pricing: { rateRevision: 5, modelKey: "fixture::image", kind: "image", size: "1024x1024", quality: "standard", points: textInput && run.referenceNodeIds?.length === 2 ? 12 : 8, ...(run.referenceNodeIds ? { referenceImages: run.referenceNodeIds.length } : {}), resolution: "", durationMs: 0, pointsPerSecond: 0 } });
        if (url.pathname === "/api/team/canvas-workflow-runs/run/confirm") {
            const body = request.postDataJSON();
            assert.deepEqual(body, { canvasRevision: run.canvasRevision, configRevision: 4, rateRevision: 5, points: textInput && run.referenceNodeIds?.length === 2 ? 12 : 8, ...(chain ? { stepOperationId: run.stepOperationId } : {}) });
            confirmed.push(body);
            if (dropBeforeConfirm) { dropBeforeConfirm = false; return route.abort("failed"); }
            const index = run.stepIndex || 0, taskId = chain ? `task-${index + 1}${run.stepOperationId?.endsWith(":retry") ? "-retry" : ""}` : "task", chargeId = chain ? `charge-${index + 1}` : "charge";
            run = { ...run, status: "running", points: body.points, taskId, chargeId, steps: run.steps.map((step, i) => i === index ? { ...step, status: "running", taskId } : step) };
            canvas = { ...canvas, revision: canvas.revision + 1, nodes: canvas.nodes.map(node => node.id === run.canvasNodeId ? { ...node, metadata: { ...node.metadata, taskId, taskStatus: "running", status: "loading" } } : node) };
            if (dropConfirm) { dropConfirm = false; return route.abort("failed"); }
            return reply(run);
        }
        if (url.pathname === "/api/team/canvas-workflow-runs/run/cancel") {
            run = { ...run, status: "cancelled", steps: run.steps.map(step => step.status === "succeeded" ? step : { ...step, status: "cancelled" }) };
            return reply(run);
        }
        if (url.pathname === "/api/team/canvas-workflow-runs/run/recover-delivery") {
            assert.equal(run.taskId, "task");
            run = { ...run, status: "succeeded", error: undefined, steps: [{ nodeId: "picture", title: "生成图片", status: "succeeded", taskId: "task", resourceId: "result" }], outputs: [{ nodeId: "picture", mediaType: "image", resourceId: "result" }] };
            canvas = { ...canvas, revision: canvas.revision + 1, nodes: canvas.nodes.map(node => node.id === "slot" ? { ...node, metadata: { ...node.metadata, status: "success", taskStatus: "succeeded", storageKey: "resource:result", assetId: "asset-result" } } : node) };
            return reply(run);
        }
        const resource = url.pathname.match(/^\/api\/team\/resources\/(result(?:-\d+)?)(\/file)?$/);
        if (resource && !resource[2]) return reply({ id: resource[1], kind: "image", status: "ready", mimeType: "image/png", size: png.length, width: 1, height: 1, durationMs: 0, createdAt: "2026-01-01T00:00:00Z" });
        if (resource?.[2]) return route.fulfill({ status: 200, contentType: "image/png", body: png });
        return route.fulfill({ status: 404, json: { code: 404, msg: `未配置的测试接口 ${url.pathname}` } });
    });
    try {
        await page.goto(`${origin}/team.html`, { timeout: 60000 });
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill("team");
        await page.getByLabel("成员账号").fill("fixture");
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        await page.getByRole("listitem").filter({ hasText: "合成工作流画布" }).getByRole("button", { name: "打开", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        return { browser, context, page, frame, errors, calls, confirmed, getRun: () => run, failCurrentStep: () => {
            const index = run.stepIndex || 0;
            run = { ...run, status: "failed", canRetryStep: true, error: "模拟首次生成失败", steps: run.steps.map((step,i) => i === index ? { ...step, status:"failed" } : step) };
        }, dropNextConfirmation: () => { dropConfirm = true; }, dropBeforeConfirmation: () => { dropBeforeConfirm = true; }, dropBeforeStart: () => { dropBeforeStart = true; }, changeCanvasAfterStart: () => { changeAfterStart = true; }, makeRetrievable: () => { run = { ...run, error: "原任务仍需核对或取回，请勿重新生成" }; }, completeChainStep: () => {
            assert.equal(chain, true);
            assert.equal(run.status, "running");
            const index = run.stepIndex || 0, resourceId = `result-${index + 1}`;
            canvas = { ...canvas, revision: canvas.revision + 1, nodes: canvas.nodes.map(node => node.id === run.canvasNodeId ? { ...node, metadata: { ...node.metadata, status: "success", taskStatus: "succeeded", storageKey: `resource:${resourceId}`, assetId: `asset-${resourceId}` } } : node) };
            const steps = run.steps.map((step, i) => i === index ? { ...step, status: "succeeded", resourceId } : step);
            const outputs = workflowDefinition.outputNodeIds.flatMap(id => { const step = steps.find(item => item.nodeId === id); return step?.status === "succeeded" ? [{ nodeId: id, mediaType: "image", resourceId: step.resourceId }] : []; });
            run = { ...run, status: index + 1 < graphOrder.length ? "waiting_next" : "succeeded", steps, outputs };
        } };
    } catch (error) {
        await context.close();
        await browser.close();
        throw error;
    }
}

test("团队工作流编辑器使用已配置的尺寸和质量", { skip: !origin, timeout: 90000 }, async () => {
    const browser = await chromium.launch({ headless: true, executablePath, timeout: 20000 });
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    await context.routeWebSocket(/.*/, socket => socket.send('{"type":"connected"}'));
    await context.route("**/api/team/**", route => {
        const path = new URL(route.request().url()).pathname;
        const data = path === "/api/team/models" ? { models: [{ modelKey: "fixture::image", displayName: "图片模型", capability: "image", protocol: "openai-image" }] } : path === "/api/team/image-point-rates" ? [{ modelKey: "fixture::image", size: "1024x1024", quality: "standard", pointsPerImage: 8, allowReferenceImage: false }, { modelKey: "fixture::image", size: "2048x2048", quality: "high", pointsPerImage: 12, allowReferenceImage: false }] : [];
        return route.fulfill({ json: { code: 0, data, msg: "ok" } });
    });
    try {
        const page = await context.newPage();
        page.setDefaultTimeout(20000);
        const rates = page.waitForResponse(response => response.url().endsWith("/api/team/image-point-rates"), { timeout: 60000 });
        void rates.catch(() => {});
        await page.goto(`${origin}/test/fixtures/canvas-workflow-editor-harness.html?team=1`, { waitUntil: "domcontentloaded", timeout: 60000 });
        await rates;
        await page.getByRole("button", { name: "添加图片生成节点" }).click();
        const properties = page.locator(".workflow-editor-properties");
        await properties.getByText("1024x1024", { exact: true }).waitFor();
        await properties.getByText("standard", { exact: true }).waitFor();
        await properties.getByRole("combobox", { name: "尺寸" }).click();
        await page.locator(".ant-select-dropdown:not(.ant-select-dropdown-hidden) .ant-select-item-option-content").getByText("2048x2048", { exact: true }).click();
        await properties.getByTitle("2048x2048", { exact: true }).waitFor();
        await properties.getByTitle("high", { exact: true }).waitFor();
    } finally {
        await context.close();
        await browser.close();
    }
});

test("团队工作流接受普通邮箱但拒绝动态引用", { skip: !origin, timeout: 120000 }, async () => {
    const emailDefinition = { ...definition, nodes: [{ ...definition.nodes[0], config: { ...definition.nodes[0].config, prompt: "联系 editor@example.com" } }] };
    const fixture = await openFixture("editor", emailDefinition);
    const { browser, context, frame, confirmed, errors } = fixture;
    try {
        const control = frame.locator('[data-node-id="instance"]');
        await control.locator(".canvas-node-shell").click({ position: { x: 10, y: 10 } });
        await control.getByRole("button", { name: "运行工作流" }).click();
        const dialog = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
        await dialog.getByText(/预计使用 8 积分/).waitFor();
        await dialog.getByRole("button", { name: "确认生成", exact: true }).click();
        await control.getByText("进行中").waitFor();
        assert.equal(confirmed.length, 1);
        assert.deepEqual(errors, []);
    } finally { await context.close(); await browser.close(); }
    const unsafe = { ...definition, nodes: [{ ...definition.nodes[0], config: { ...definition.nodes[0].config, prompt: "参考 @图片1" } }] };
    const rejected = await openFixture("editor", unsafe);
    try {
        const control = rejected.frame.locator('[data-node-id="instance"]');
        await control.locator(".canvas-node-shell").click({ position: { x: 10, y: 10 } });
        await control.getByRole("button", { name: "运行工作流" }).click();
        await control.getByText("动态提示词引用暂不支持团队工作流运行").waitFor();
        assert.equal(rejected.confirmed.length, 0);
        assert.ok(!rejected.calls.includes("POST /api/team/canvas-workflows/template/runs"));
    } finally { await rejected.context.close(); await rejected.browser.close(); }
});

test("团队工作流确认实际文本输入和积分", { skip: !origin, timeout: 150000 }, async () => {
    const fixture = await openFixture("editor", textDefinition);
    const { browser, context, frame, confirmed, errors } = fixture;
    try {
        const control = frame.locator('[data-node-id="instance"]');
        await control.locator(".canvas-node-shell").click({ position: { x: 10, y: 10 } });
        await control.getByRole("button", { name: "运行工作流" }).click();
        const dialog = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
        await dialog.getByText(/提示词：画 灯下的雨 的舞台/).waitFor();
        await dialog.getByText(/预计使用 8 积分/).waitFor();
        await dialog.getByRole("button", { name: "取消", exact: true }).click();
        assert.equal(confirmed.length, 0);
        await control.getByRole("button", { name: "确认积分" }).click();
        await dialog.getByText(/提示词：画 灯下的雨 的舞台/).waitFor();
        await dialog.getByRole("button", { name: "确认生成", exact: true }).click();
        await control.getByText("进行中").waitFor();
        assert.equal(confirmed.length, 1);
        assert.equal(fixture.getRun().taskId, "task");
        assert.deepEqual(errors, []);
    } finally {
        await context.close();
        await browser.close();
    }
});

test("团队画布确认积分、核对中断并取回原结果", { skip: !origin, timeout: 150000 }, async () => {
    const fixture = await openFixture();
    const { browser, context, page, frame, calls, confirmed, errors } = fixture;
    try {
        const control = frame.locator('[data-node-id="instance"]');
        await control.locator(".canvas-node-shell").click({ position: { x: 10, y: 10 } });
        const start = control.getByRole("button", { name: "运行工作流" });
        await start.click();
        const dialog = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
        await dialog.getByText(/预计使用 8 积分/).waitFor();
        await dialog.getByRole("button", { name: "取消", exact: true }).click();
        assert.equal(confirmed.length, 0);
        await control.getByRole("button", { name: "确认积分" }).click();
        await dialog.getByText(/预计使用 8 积分/).waitFor();
        fixture.dropNextConfirmation();
        await dialog.getByRole("button", { name: "确认生成", exact: true }).click();
        await control.getByRole("button", { name: "核对原操作" }).waitFor();
        assert.equal(confirmed.length, 1);
        await control.getByRole("button", { name: "核对原操作" }).click();
        await control.getByText("进行中").waitFor();
        assert.equal(confirmed.length, 1);
        fixture.makeRetrievable();
        await control.getByRole("button", { name: "取回原结果" }).waitFor({ timeout: 15000 });
        await control.getByRole("button", { name: "取回原结果" }).click();
        await control.getByText("已完成").waitFor();
        assert.equal(confirmed.length, 1);
        assert.equal(fixture.getRun().outputs[0].resourceId, "result");
        assert.ok(calls.every(call => call.includes(" /api/team/")));
        assert.doesNotMatch(await frame.locator("body").innerText(), /[¥￥]|API 成本|人民币/);
        assert.deepEqual(errors, []);
    } catch (error) {
        console.error({ calls, errors, content: (await frame.locator("body").innerText()).slice(0, 2500) });
        throw error;
    } finally { await context.close(); await browser.close(); }
});

test("确认前断线后核对并再次确认原操作", { skip: !origin, timeout: 120000 }, async () => {
    const fixture = await openFixture();
    const { browser, context, frame, calls, confirmed, errors } = fixture;
    try {
        const control = frame.locator('[data-node-id="instance"]');
        await control.locator(".canvas-node-shell").click({ position: { x: 10, y: 10 } });
        await control.getByRole("button", { name: "运行工作流" }).click();
        const dialog = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
        await dialog.getByText(/预计使用 8 积分/).waitFor();
        fixture.dropBeforeConfirmation();
        await dialog.getByRole("button", { name: "确认生成", exact: true }).click();
        await control.getByRole("button", { name: "核对原操作" }).waitFor();
        assert.equal(fixture.getRun().status, "waiting_confirmation");
        assert.equal(confirmed.length, 1);
        await control.getByRole("button", { name: "核对原操作" }).click();
        await control.getByRole("button", { name: "确认积分" }).waitFor();
        assert.equal(confirmed.length, 1);
        await control.getByRole("button", { name: "确认积分" }).click();
        await dialog.getByText(/预计使用 8 积分/).waitFor();
        await dialog.getByRole("button", { name: "确认生成", exact: true }).click();
        await control.getByText("进行中").waitFor();
        assert.equal(confirmed.length, 2);
        assert.deepEqual(confirmed[0], confirmed[1]);
        assert.equal(fixture.getRun().taskId, "task");
        assert.equal(calls.filter(call => call === "POST /api/team/canvas-workflows/template/runs").length, 1);
        assert.deepEqual(errors, []);
    } finally { await context.close(); await browser.close(); }
});

test("创建运行断线后停止会核对相同操作", { skip: !origin, timeout: 120000 }, async () => {
    const fixture = await openFixture();
    const { browser, context, frame, calls, confirmed, errors } = fixture;
    try {
        const control = frame.locator('[data-node-id="instance"]');
        await control.locator(".canvas-node-shell").click({ position: { x: 10, y: 10 } });
        fixture.dropBeforeStart();
        await control.getByRole("button", { name: "运行工作流" }).click();
        await control.getByRole("button", { name: "核对原操作" }).waitFor();
        assert.equal(fixture.getRun(), undefined);
        await control.getByRole("button", { name: "停止" }).click();
        await control.getByText("已停止").waitFor();
        assert.equal(fixture.getRun().status, "cancelled");
        assert.equal(calls.filter(call => call === "POST /api/team/canvas-workflows/template/runs").length, 2);
        assert.ok(calls.includes("POST /api/team/canvas-workflow-runs/run/cancel"));
        assert.equal(confirmed.length, 0);
        assert.deepEqual(errors, []);
    } finally { await context.close(); await browser.close(); }
});

test("关闭积分确认后可停止未付费的原运行", { skip: !origin, timeout: 90000 }, async () => {
    const fixture = await openFixture();
    const { browser, context, page, frame, calls, confirmed, errors } = fixture;
    try {
        const control = frame.locator('[data-node-id="instance"]');
        await control.locator(".canvas-node-shell").click({ position: { x: 10, y: 10 } });
        await control.getByRole("button", { name: "运行工作流" }).click();
        const dialog = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
        await dialog.getByText(/预计使用 8 积分/).waitFor();
        await dialog.getByRole("button", { name: "取消", exact: true }).click();
        await dialog.waitFor({ state: "hidden" });
        const slot = frame.locator('[data-node-id="slot"]');
        await slot.locator(".canvas-node-external-header").click({ position: { x: 3, y: 3 } });
        await frame.locator('[data-node-id="slot"][data-node-selected="true"]').waitFor();
        await page.keyboard.press("Delete");
        await control.getByRole("alert").filter({ hasText: "请先结束或核对团队工作流，再删除节点" }).waitFor();
        assert.equal(await slot.count(), 1);
        await control.locator(".canvas-node-shell").click({ position: { x: 10, y: 10 } });
        await control.getByRole("button", { name: "停止" }).click();
        await control.getByText("已停止").waitFor();
        assert.equal(fixture.getRun().status, "cancelled");
        assert.equal(confirmed.length, 0);
        assert.ok(calls.includes("POST /api/team/canvas-workflow-runs/run/cancel"));
        assert.deepEqual(errors, []);
    } finally { await context.close(); await browser.close(); }
});

test("确认中断后重开画布只恢复原任务", { skip: !origin, timeout: 120000 }, async () => {
    const fixture = await openFixture();
    const { browser, context, page, frame, calls, confirmed, errors } = fixture;
    try {
        const control = frame.locator('[data-node-id="instance"]');
        await control.locator(".canvas-node-shell").click({ position: { x: 10, y: 10 } });
        await control.getByRole("button", { name: "运行工作流" }).click();
        const dialog = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
        await dialog.getByText(/预计使用 8 积分/).waitFor();
        fixture.dropNextConfirmation();
        await dialog.getByRole("button", { name: "确认生成", exact: true }).click();
        await control.getByRole("button", { name: "核对原操作" }).waitFor();
        await page.locator('iframe[title="团队画布"]').evaluate(element => { element.src = element.src; });
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        await frame.locator('[data-node-id="instance"]').getByText("进行中").waitFor({ timeout: 30000 });
        assert.equal(fixture.getRun().taskId, "task");
        assert.equal(confirmed.length, 1);
        assert.equal(calls.filter(call => call === "POST /api/team/canvas-workflow-runs/run/confirm").length, 1);
        assert.deepEqual(errors, []);
    } finally { await context.close(); await browser.close(); }
});

test("准备后其他成员修改画布时不报价或扣费", { skip: !origin, timeout: 90000 }, async () => {
    const fixture = await openFixture();
    const { browser, context, frame, calls, confirmed, errors } = fixture;
    try {
        const control = frame.locator('[data-node-id="instance"]');
        await control.locator(".canvas-node-shell").click({ position: { x: 10, y: 10 } });
        fixture.changeCanvasAfterStart();
        await control.getByRole("button", { name: "运行工作流" }).click();
        await control.getByText("画布已变化或尚未同步，请重新核对").waitFor();
        assert.equal(confirmed.length, 0);
        assert.ok(!calls.includes("GET /api/team/canvas-workflow-runs/run/quote"));
        await control.getByRole("button", { name: "停止" }).click();
        await control.getByText("已停止").waitFor();
        assert.deepEqual(errors, []);
    } finally { await context.close(); await browser.close(); }
});

test("不支持的图片参数不会启动团队运行", { skip: !origin, timeout: 90000 }, async () => {
    const unsupported = { ...definition, nodes: [{ ...definition.nodes[0], config: { ...definition.nodes[0].config, seed: 123 } }] };
    const fixture = await openFixture("editor", unsupported);
    const { browser, context, frame, calls, confirmed, errors } = fixture;
    try {
        const control = frame.locator('[data-node-id="instance"]');
        await control.locator(".canvas-node-shell").click({ position: { x: 10, y: 10 } });
        await control.getByRole("button", { name: "运行工作流" }).click();
        await control.getByText("图片模型、提示词、尺寸和质量须明确设置，其他参数暂不支持").waitFor();
        assert.equal(confirmed.length, 0);
        assert.ok(!calls.some(call => call.startsWith("POST /api/team/canvas-workflow")));
        assert.deepEqual(errors, []);
    } finally { await context.close(); await browser.close(); }
});

test("线性图片步骤分别确认并恢复原参考任务", { skip: !origin, timeout: 180000 }, async () => {
    const fixture = await openFixture("editor", chainDefinition);
    const { browser, context, page, frame, calls, confirmed, errors } = fixture;
    try {
        const control = frame.locator('[data-node-id="instance"]');
        await control.locator(".canvas-node-shell").click({ position: { x: 10, y: 10 } });
        await control.getByRole("button", { name: "运行工作流" }).click();
        const dialog = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
        await dialog.getByText(/第 1\/2 步.*8 积分/).waitFor();
        await dialog.getByRole("button", { name: "确认生成", exact: true }).click();
        await control.getByText("进行中").waitFor();
        assert.equal(confirmed.length, 1);
        fixture.completeChainStep();
        await control.getByText("等待确认下一步积分").waitFor({ timeout: 30000 });
        await control.getByRole("button", { name: "确认积分" }).click();
        await dialog.getByText(/第 2\/2 步.*使用前序步骤结果作为参考.*8 积分/).waitFor();
        await dialog.getByRole("button", { name: "取消", exact: true }).click();
        assert.equal(confirmed.length, 1);
        await control.getByRole("button", { name: "确认积分" }).click();
        await dialog.getByText(/第 2\/2 步.*8 积分/).waitFor();
        fixture.dropNextConfirmation();
        await dialog.getByRole("button", { name: "确认生成", exact: true }).click();
        await control.getByRole("button", { name: "核对原操作" }).waitFor();
        assert.equal(confirmed.length, 2);
        assert.notEqual(confirmed[0].stepOperationId, confirmed[1].stepOperationId);
        await page.locator('iframe[title="团队画布"]').evaluate(element => { element.src = element.src; });
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        await frame.locator('[data-node-id="instance"]').getByText("进行中").waitFor({ timeout: 30000 });
        assert.equal(confirmed.length, 2);
        assert.equal(fixture.getRun().referenceResourceId, "result-1");
        fixture.completeChainStep();
        await frame.locator('[data-node-id="instance"]').getByText("已完成").waitFor({ timeout: 30000 });
        assert.equal(fixture.getRun().outputs[0].resourceId, "result-2");
        assert.equal(calls.filter(call => call === "POST /api/team/canvas-workflow-runs/run/confirm").length, 2);
        assert.ok(calls.every(call => call.includes(" /api/team/")));
        assert.deepEqual(errors, []);
    } finally { await context.close(); await browser.close(); }
});

test("线性工作流在下一步确认前可停止", { skip: !origin, timeout: 120000 }, async () => {
    const fixture = await openFixture("editor", chainDefinition);
    const { browser, context, frame, calls, confirmed, errors } = fixture;
    try {
        const control = frame.locator('[data-node-id="instance"]');
        await control.locator(".canvas-node-shell").click({ position: { x: 10, y: 10 } });
        await control.getByRole("button", { name: "运行工作流" }).click();
        const dialog = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
        await dialog.getByText(/第 1\/2 步.*8 积分/).waitFor();
        await dialog.getByRole("button", { name: "确认生成", exact: true }).click();
        await control.getByText("进行中").waitFor();
        fixture.completeChainStep();
        await control.getByText("等待确认下一步积分").waitFor({ timeout: 30000 });
        await control.getByRole("button", { name: "停止" }).click();
        await control.getByText("已停止").waitFor();
        assert.equal(confirmed.length, 1);
        assert.ok(!calls.includes("POST /api/team/canvas-workflow-runs/run/next"));
        assert.deepEqual(errors, []);
    } finally { await context.close(); await browser.close(); }
});

test("同一画布逐步确认分支并保留多个原结果", { skip: !origin, timeout: 150000 }, async () => {
    const fixture = await openFixture("editor", branchDefinition);
    const { browser, context, page, frame, calls, confirmed, errors } = fixture;
    try {
        const control = frame.locator('[data-node-id="instance"]');
        await control.locator(".canvas-node-shell").click({ position: { x: 10, y: 10 } });
        await control.getByRole("button", { name: "运行工作流" }).click();
        const dialog = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
        for (let index = 0; index < 3; index++) {
            if (index > 0) await control.getByRole("button", { name: "确认积分" }).click();
            await dialog.getByText(new RegExp(`第 ${index + 1}/3 步.*8 积分`)).waitFor();
            if (index === 1) {
                await dialog.getByRole("button", { name: "取消", exact: true }).click();
                assert.equal(confirmed.length, 1);
                await control.getByRole("button", { name: "确认积分" }).click();
                await dialog.getByText(/第 2\/3 步.*8 积分/).waitFor();
            }
            await dialog.getByRole("button", { name: "确认生成", exact: true }).click();
            await control.getByText("进行中").waitFor();
            assert.equal(confirmed.length, index + 1);
            if (index > 0) assert.equal(fixture.getRun().referenceResourceId, "result-1");
            fixture.completeChainStep();
            await control.getByText(index === 2 ? "已完成" : "等待确认下一步积分").waitFor({ timeout: 30000 });
        }
        assert.deepEqual(fixture.getRun().outputs.map(output => [output.nodeId, output.resourceId]), [["picture3", "result-3"], ["picture", "result-1"]]);
        await page.locator('iframe[title="团队画布"]').evaluate(element => { element.src = element.src; });
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        await frame.locator('[data-node-id="instance"]').getByText("已完成").waitFor({ timeout: 30000 });
        assert.equal(confirmed.length, 3);
        assert.equal(calls.filter(call => call === "POST /api/team/canvas-workflow-runs/run/confirm").length, 3);
        assert.ok(calls.every(call => call.includes(" /api/team/")));
        assert.deepEqual(errors, []);
    } finally { await context.close(); await browser.close(); }
});

test("多张前序图片按顺序确认并在刷新后恢复", { skip: !origin, timeout: 180000 }, async () => {
    const fixture = await openFixture("editor", multiDefinition);
    const { browser, context, page, frame, calls, confirmed, errors } = fixture;
    try {
        const control = frame.locator('[data-node-id="instance"]');
        await control.locator(".canvas-node-shell").click({ position: { x: 10, y: 10 } });
        await control.getByRole("button", { name: "运行工作流" }).click();
        const dialog = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
        for (let index = 0; index < 3; index++) {
            if (index > 0) await control.getByRole("button", { name: "确认积分" }).click();
            await dialog.getByText(new RegExp(`第 ${index + 1}/3 步.*8 积分`)).waitFor();
            if (index === 2) {
                await dialog.getByText(/使用 2 张前序步骤结果作为参考/).waitFor();
                assert.deepEqual(fixture.getRun().referenceNodeIds, ["slot-2", "slot"]);
                assert.deepEqual(fixture.getRun().referenceResourceIds, ["result-2", "result-1"]);
                await dialog.getByRole("button", { name: "取消", exact: true }).click();
                assert.equal(confirmed.length, 2);
                await control.getByRole("button", { name: "确认积分" }).click();
                await dialog.getByText(/第 3\/3 步.*8 积分/).waitFor();
            }
            await dialog.getByRole("button", { name: "确认生成", exact: true }).click();
            await control.getByText("进行中").waitFor();
            fixture.completeChainStep();
            await control.getByText(index === 2 ? "已完成" : "等待确认下一步积分").waitFor({ timeout: 30000 });
        }
        await page.locator('iframe[title="团队画布"]').evaluate(element => { element.src = element.src; });
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        await frame.locator('[data-node-id="instance"]').getByText("已完成").waitFor({ timeout: 30000 });
        assert.equal(confirmed.length, 3);
        assert.equal(calls.filter(call => call === "POST /api/team/canvas-workflow-runs/run/confirm").length, 3);
        assert.deepEqual(errors, []);
    } finally { await context.close(); await browser.close(); }
});

test("文本输入接多步图片时逐步确认并保留参考顺序", { skip: !origin, timeout: 180000 }, async () => {
    const fixture = await openFixture("editor", mixedDefinition);
    const { browser, context, page, frame, calls, confirmed, errors } = fixture;
    try {
        const control = frame.locator('[data-node-id="instance"]');
        await control.locator(".canvas-node-shell").click({ position: { x: 10, y: 10 } });
        await control.getByRole("button", { name: "运行工作流" }).click();
        const dialog = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
        for (let index = 0; index < 3; index++) {
            if (index > 0) await control.getByRole("button", { name: "确认积分" }).click();
            await dialog.getByText(new RegExp(`第 ${index + 1}/3 步.*${index === 2 ? 12 : 8} 积分`)).waitFor();
            if (index === 0) await dialog.getByText(/提示词：画 灯下的雨 的舞台/).waitFor();
            if (index === 2) {
                await dialog.getByText(/使用 2 张前序步骤结果作为参考/).waitFor();
                assert.deepEqual(fixture.getRun().referenceNodeIds, ["slot-2", "slot"]);
                assert.deepEqual(fixture.getRun().referenceResourceIds, ["result-2", "result-1"]);
            }
            await dialog.getByRole("button", { name: "确认生成", exact: true }).click();
            try {
                await control.getByText("进行中").waitFor();
            } catch (error) {
                throw new Error(`第 ${index + 1} 步未进入运行：${JSON.stringify({ confirmed, run: fixture.getRun(), calls: calls.slice(-8), text: await control.innerText(), errors })}`, { cause: error });
            }
            fixture.completeChainStep();
            await control.getByText(index === 2 ? "已完成" : "等待确认下一步积分").waitFor({ timeout: 30000 });
        }
        await page.locator('iframe[title="团队画布"]').evaluate(element => { element.src = element.src; });
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        await frame.locator('[data-node-id="instance"]').getByText("已完成").waitFor({ timeout: 30000 });
        assert.deepEqual(confirmed.map(item => item.points), [8, 8, 12]);
        assert.equal(calls.filter(call => call === "POST /api/team/canvas-workflow-runs/run/confirm").length, 3);
        assert.deepEqual(errors, []);
    } finally { await context.close(); await browser.close(); }
});

test("团队查看者不能运行或确认工作流", { skip: !origin, timeout: 90000 }, async () => {
    const fixture = await openFixture("viewer");
    const { browser, context, frame, calls, confirmed, errors } = fixture;
    try {
        const control = frame.locator('[data-node-id="instance"]');
        await control.getByRole("button", { name: "运行工作流" }).waitFor();
        assert.equal(await control.getByRole("button", { name: "运行工作流" }).isDisabled(), true);
        assert.equal(confirmed.length, 0);
        assert.ok(!calls.some(call => call.startsWith("POST /api/team/canvas-workflow")));
        assert.deepEqual(errors, []);
    } finally { await context.close(); await browser.close(); }
});

test("团队画布只重新确认失败步骤的积分", { skip: !origin, timeout: 150000 }, async () => {
    const fixture = await openFixture("editor", chainDefinition);
    const { frame, confirmed, calls } = fixture;
    try {
        const control = frame.locator('[data-node-id="instance"]');
        await control.locator(".canvas-node-shell").click({position:{x:10,y:10}});
        const dialog = frame.getByRole("dialog").filter({hasText:"确认团队积分生成"});
        await control.getByRole("button",{name:"运行工作流"}).click();
        await dialog.getByRole("button",{name:"确认生成"}).click();
        await control.getByText("进行中").waitFor();
        fixture.completeChainStep();
        await control.getByRole("button",{name:"确认积分"}).click();
        await dialog.getByRole("button",{name:"确认生成"}).click();
        await control.getByText("进行中").waitFor();
        const first = fixture.getRun().steps[0];
        fixture.failCurrentStep();
        await control.getByRole("button",{name:"重试失败步骤"}).click();
        await dialog.getByText(/第 2\/2 步.*8 积分/).waitFor();
        await dialog.getByRole("button",{name:"取消",exact:true}).click();
        assert.equal(confirmed.length,2);
        await control.getByRole("button",{name:"确认积分"}).click();
        await dialog.getByRole("button",{name:"确认生成"}).click();
        await control.getByText("进行中").waitFor();
        assert.equal(confirmed.length,3);
        assert.deepEqual(fixture.getRun().steps[0],first);
        assert.equal(fixture.getRun().taskId,"task-2-retry");
        assert.equal(calls.filter(call=>call.endsWith("/retry-step")).length,1);
    } finally { await fixture.context.close(); await fixture.browser.close(); }
});
