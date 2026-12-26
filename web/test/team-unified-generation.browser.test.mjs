import { test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.TEAM_UNIFIED_FIXTURE_URL;

test("完整团队画布使用文字引用报价并确认积分", { skip: !origin, timeout: 150000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
    const page = await context.newPage();
    page.setDefaultTimeout(20000);
    const errors = [];
    const calls = [];
    const operations = [];
    const member = { id: "member", teamId: "team", login: "fixture", displayName: "测试成员", role: "editor", active: true };
    let canvas = {
        id: "canvas", title: "团队画布", revision: 1,
        createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z",
        nodes: [
            { id: "text", type: "text", title: "文字素材", position: { x: 30, y: 80 }, width: 240, height: 160, metadata: { content: "红色小船", prompt: "红色小船", status: "success" } },
            { id: "image", type: "image", title: "图片生成", position: { x: 380, y: 80 }, width: 300, height: 240, metadata: { composerContent: "@文本1", prompt: "@文本1", model: "fixture::image", count: 1 } },
        ],
        connections: [{ id: "edge", fromNodeId: "text", toNodeId: "image" }],
    };
    let charge;
    let originalRequest;
    let quoteFails = true;
    page.on("pageerror", error => errors.push(error.message));
    await context.route("**/*", async route => {
        const request = route.request();
        const url = new URL(request.url());
        if (url.origin !== origin) return route.abort();
        if (!url.pathname.startsWith("/api/")) return route.continue();
        calls.push(`${request.method()} ${url.pathname}`);
        const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
        if (url.pathname === "/api/team/login") return reply({ member, session: "fixture-session" });
        if (url.pathname === "/api/team/me") return reply(member);
        if (url.pathname === "/api/team/points") return reply({ account: { balance: 100 }, events: [] });
        if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/resources", "/api/team/point-rates", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
        if (url.pathname === "/api/team/models") return reply({ models: [{ modelKey: "fixture::image", displayName: "测试图片模型", capability: "image", protocol: "openai" }] });
        if (url.pathname === "/api/team/text-models") return reply({ models: [] });
        if (url.pathname === "/api/team/image-point-rates") return reply([{ modelKey: "fixture::image", size: "1024x1024", quality: "standard", pointsPerImage: 8, allowReferenceImage: true }]);
        if (url.pathname === "/api/team/points/estimate") return reply({ items: [{ amount: 8, label: "8 积分", basis: "image", text: "8 积分" }], summary: { amount: 8, priced: 1, unknown: 0, text: "8 积分" } });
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
        if (url.pathname === "/api/team/generation/quote") {
            if (quoteFails) { quoteFails = false; return route.fulfill({ status: 503, json: { code: 503, msg: "合成报价不可用" } }); }
            const body = request.postDataJSON();
            assert.equal(body.canvasId, "canvas");
            const target = canvas.nodes.find(node => node.id === body.nodeId);
            assert.ok(target);
            assert.match(target.metadata.composerContent || target.metadata.prompt, /红色小船/);
            return reply({ canvasId: "canvas", nodeId: body.nodeId, canvasRevision: canvas.revision, configRevision: 4, pricing: { rateRevision: 5, modelKey: "fixture::image", kind: "image", resolution: "1024x1024", durationMs: 0, points: 8, pointsPerSecond: 0 } });
        }
        if (url.pathname === "/api/team/generation/submit") {
            const body = request.postDataJSON();
            assert.equal(request.headers().authorization, "Bearer fixture-session");
            assert.ok(body.operationId);
            operations.push(body.operationId);
            if (charge) { assert.deepEqual(body, originalRequest); return reply({ charge, replayed: true }); }
            assert.equal(body.canvasRevision, canvas.revision);
            originalRequest = body;
            charge = { id: "charge", teamId: member.teamId, memberId: member.id, canvasId: body.canvasId, nodeId: body.nodeId, taskId: "task", kind: "image", modelKey: "fixture::image", canvasRevision: body.canvasRevision, configRevision: body.configRevision, rateRevision: body.rateRevision, status: "reserved", points: 8 };
            canvas = { ...canvas, revision: canvas.revision + 1, nodes: canvas.nodes.map(node => node.id === body.nodeId ? { ...node, metadata: { ...node.metadata, taskId: "task", status: "loading", taskStatus: "running" } } : node) };
            return route.abort("failed");
        }
        if (url.pathname === "/api/team/generation/task/task") return reply({ charge, taskStatus: "running", progress: 10, outcome: { phase: "running", regenerate: "blocked", reason: "task_running" } });
        return route.fulfill({ status: 404, json: { code: 404, msg: "未配置的测试接口" } });
    });
    try {
        await page.goto(`${origin}/team.html`);
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill("team");
        await page.getByLabel("成员账号").fill("fixture");
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        await page.getByRole("listitem").filter({ hasText: "团队画布" }).getByRole("button", { name: "打开", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        await frame.locator('[data-node-id="image"]').click();
        await frame.getByRole("textbox", { name: "图片提示词" }).waitFor();
        await frame.getByRole("button", { name: "生成", exact: true }).click();
        const quoteError = frame.getByRole("dialog").filter({ hasText: "团队生成提示" });
        await quoteError.getByText("合成报价不可用。本次尚未提交生成。", { exact: true }).waitFor({ state: "visible" });
        assert.equal(operations.length, 0);
        await quoteError.getByRole("button", { name: "知道了" }).click();
        await frame.getByRole("button", { name: "生成", exact: true }).click();
        const confirmation = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
        await confirmation.getByText(/预计使用 8 积分/).waitFor();
        await confirmation.getByRole("button", { name: "取消", exact: true }).click();
        assert.equal(operations.length, 0);
        await frame.getByRole("button", { name: "生成", exact: true }).click();
        const submitted = page.waitForRequest(request => request.method() === "POST" && new URL(request.url()).pathname === "/api/team/generation/submit");
        await confirmation.getByRole("button", { name: "确认生成", exact: true }).click();
        await submitted;
        const uncertain = frame.getByRole("dialog").filter({ hasText: "团队生成提示" });
        await uncertain.getByText(/生成结果尚未确认.*暂勿重新生成/).waitFor({ state: "visible" });
        assert.doesNotMatch(await uncertain.innerText(), /未开始生成/);
        assert.equal(operations.length, 1);
        await uncertain.getByRole("button", { name: "核对原操作" }).click();
        const recovery = frame.getByRole("dialog").filter({ hasText: "已核对原生成操作" });
        await recovery.getByText(/本次没有重新生成/).waitFor({ state: "visible" });
        await recovery.getByRole("button", { name: "知道了" }).click();
        await frame.getByText("当前画布 · 1 个进行中", { exact: true }).waitFor();
        await frame.getByRole("button", { name: "适合屏幕", exact: true }).click();
        const running = frame.locator('[data-task-id="task"][data-node-status="loading"][data-task-status="running"]');
        await running.waitFor({ state: "visible" });
        assert.equal(await running.getAttribute("data-node-id"), charge.nodeId);
        assert.deepEqual(operations, [originalRequest.operationId, originalRequest.operationId]);
        assert.equal(canvas.nodes.length, 3);
        assert.ok(canvas.nodes.some(node => node.metadata?.taskId === "task"));
        assert.ok(calls.every(call => call.includes(" /api/team/")));
        assert.doesNotMatch(await frame.locator("body").innerText(), /[¥￥]|API 成本|人民币/);
        assert.deepEqual(errors, []);
    } catch (error) {
        console.error({ calls, errors, frame: await page.locator('iframe[title="团队画布"]').count() ? (await page.frameLocator('iframe[title="团队画布"]').locator("body").innerText()).slice(0, 2000) : "" });
        throw error;
    } finally {
        await context.close();
        await browser.close();
    }
});

for (const sound of [true, false]) {
    test(`团队画布展示并确认托管视频固定声音：${sound ? "开启" : "关闭"}`, { skip: !origin, timeout: 150000 }, async () => {
        const browser = await chromium.launch({ headless: true });
        const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
        const page = await context.newPage();
        page.setDefaultTimeout(20000);
        const member = { id: "member", teamId: "team", login: "fixture", displayName: "测试成员", role: "editor", active: true };
        let canvas = { id: "canvas", title: "固定声音画布", revision: 1, createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z", nodes: [{ id: "video", type: "video", title: "视频生成", position: { x: 350, y: 80 }, width: 300, height: 240, metadata: { composerContent: "测试场景", prompt: "测试场景", model: "beeftv::fixed", generateAudio: String(!sound), seconds: "6" } }], connections: [] };
        let quotes = 0;
        let submissions = 0;
        const errors = [];
        page.on("pageerror", error => errors.push(error.message));
        await context.route("**/*", async route => {
            const request = route.request();
            const url = new URL(request.url());
            if (url.origin !== origin) return route.abort();
            if (!url.pathname.startsWith("/api/")) return route.continue();
            const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
            if (url.pathname === "/api/team/login") return reply({ member, session: "fixture-session" });
            if (url.pathname === "/api/team/me") return reply(member);
            if (url.pathname === "/api/team/points") return reply({ account: { balance: 100 }, events: [] });
            if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/resources", "/api/team/image-point-rates", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
            if (url.pathname === "/api/team/models") return reply({ models: [{ modelKey: "beeftv::fixed", displayName: "固定声音模型", capability: "video", protocol: "video-generations-json", videoCapabilitiesVersion: "fixture-v1", capabilityConfig: { version: 1, video: { references: { maxImages: 0, maxVideos: 0, maxAudios: 0 }, duration: { selection: "range", min: 1, max: 15, step: 1, default: 6 }, ratios: ["16:9"], defaultRatio: "16:9", resolutions: ["720p"], defaultResolution: "720p", generateAudio: { supported: false, default: sound }, watermark: { supported: false, default: false }, operations: ["text_to_video"], defaultOperation: "text_to_video" } } }] });
            if (url.pathname === "/api/team/text-models") return reply({ models: [] });
            if (url.pathname === "/api/team/point-rates") return reply([{ modelKey: "beeftv::fixed", resolution: "720p", pointsPerSecond: 3, allowPortrait: false, allowGenerateAudio: true, allowImageReferences: false, allowVideoReferences: false, allowAudioReferences: false }]);
            if (url.pathname === "/api/team/points/estimate") return reply({ items: [], summary: { amount: 18, priced: 1, unknown: 0, text: "18 积分" } });
            if (url.pathname === "/api/team/canvases") return reply([canvas]);
            if (url.pathname === "/api/team/canvases/canvas/revision") return reply({ revision: canvas.revision });
            if (url.pathname === "/api/team/canvases/canvas" && request.method() === "GET") return reply(canvas);
            if (url.pathname === "/api/team/canvases/canvas" && request.method() === "PUT") {
                const body = request.postDataJSON();
                assert.equal(body.revision, canvas.revision);
                canvas = { ...canvas, ...body.document, revision: canvas.revision + 1 };
                return reply({ document: canvas });
            }
            if (url.pathname === "/api/team/generation/quote") {
                quotes++;
                const { nodeId } = request.postDataJSON();
                const target = canvas.nodes.find(node => node.id === nodeId);
                assert.equal(target?.metadata?.generateAudio, String(sound));
                return reply({ canvasId: "canvas", nodeId, canvasRevision: canvas.revision, configRevision: 4, pricing: { rateRevision: 5, modelKey: "beeftv::fixed", kind: "video", generateAudio: sound, resolution: "720p", durationMs: 6000, points: 18, pointsPerSecond: 3 } });
            }
            if (url.pathname === "/api/team/generation/submit") { submissions++; return route.abort(); }
            return route.fulfill({ status: 404, json: { code: 404, msg: "未配置的测试接口" } });
        });
        try {
            await page.goto(`${origin}/team.html`);
            await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
            await page.getByLabel("团队编号").fill("team");
            await page.getByLabel("成员账号").fill("fixture");
            await page.getByLabel("密码").fill("fixture-password");
            await page.getByRole("button", { name: /^登\s*录$/ }).click();
            await page.getByRole("listitem").filter({ hasText: "固定声音画布" }).getByRole("button", { name: "打开", exact: true }).click();
            const frame = page.frameLocator('iframe[title="团队画布"]');
            await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
            await frame.locator('[data-node-id="video"]').click();
            await frame.getByRole("textbox", { name: "视频提示词" }).waitFor();
            await frame.getByRole("button", { name: /^高级设置：/ }).click();
            await frame.getByText(`${sound ? "开启" : "关闭"}（模型固定）`, { exact: true }).waitFor();
            await frame.getByRole("button", { name: /^高级设置：/ }).click();
            await frame.getByRole("button", { name: "生成", exact: true }).click();
            const confirmation = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
            await confirmation.getByText(new RegExp(`预计使用 18 积分。生成声音：${sound ? "开启" : "关闭"}`)).waitFor();
            await confirmation.getByRole("button", { name: "取消", exact: true }).click();
            assert.equal(quotes, 1);
            assert.equal(submissions, 0);
            assert.doesNotMatch(await frame.locator("body").innerText(), /[¥￥]|API 成本|人民币/);
            assert.deepEqual(errors, []);
        } finally {
            await context.close();
            await browser.close();
        }
    });
}
