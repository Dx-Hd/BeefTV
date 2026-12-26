import { test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.TEAM_UNIFIED_FIXTURE_URL;

test("团队画布素材引用按快照报价并在素材变更后重新确认", { skip: !origin, timeout: 150000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
    const page = await context.newPage();
    page.setDefaultTimeout(20000);
    const errors = [];
    const calls = [];
    const operations = [];
    const quotes = [];
    const member = { id: "member", teamId: "team", login: "fixture", displayName: "测试成员", role: "editor", active: true };
    const now = "2026-01-01T00:00:00.000Z";
    const prompt = "画面 @[asset:picture]，旁白 @[asset:words]";
    const picture = { id: "picture", kind: "image", title: "图片素材", coverUrl: "", tags: [], createdAt: now, updatedAt: now, teamRevision: "a".repeat(64), data: { dataUrl: "", storageKey: "resource:image-resource", width: 1, height: 1, bytes: 68, mimeType: "image/png" } };
    const words = { id: "words", kind: "text", title: "文字素材", coverUrl: "", tags: [], createdAt: now, updatedAt: now, teamRevision: "b".repeat(64), data: { content: "红色小船" } };
    const resource = { id: "image-resource", kind: "image", status: "ready", mimeType: "image/png", size: 68, width: 1, height: 1, durationMs: 0, createdAt: now };
    let canvas = {
        id: "canvas", title: "团队画布", revision: 1, createdAt: now, updatedAt: now,
        nodes: [{ id: "image", type: "image", title: "图片生成", position: { x: 380, y: 80 }, width: 300, height: 240, metadata: { composerContent: prompt, prompt, model: "fixture::image", count: 1 } }],
        connections: [],
    };
    let charge;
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
        if (url.pathname === "/api/team/assets") return reply([picture, words]);
        if (url.pathname === "/api/team/assets/picture") return reply(picture);
        if (url.pathname === "/api/team/assets/words") return reply(words);
        if (url.pathname === "/api/team/resources") return reply([resource]);
        if (url.pathname === "/api/team/resources/image-resource") return reply(resource);
        if (url.pathname === "/api/team/resources/image-resource/file") return route.fulfill({ contentType: "image/png", body: Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO7cpssAAAAASUVORK5CYII=", "base64") });
        if (["/api/team/points/usage", "/api/team/projects", "/api/team/point-rates", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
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
            const body = request.postDataJSON();
            const target = canvas.nodes.find((node) => node.id === body.nodeId);
            assert.ok(target);
            const reference = canvas.nodes.find((node) => node.metadata?.teamGenerationAssetId === "picture");
            const text = canvas.nodes.find((node) => node.metadata?.teamGenerationAssetId === "words" && node.metadata?.content === words.data.content);
            assert.ok(reference && text);
            assert.equal(reference.metadata.storageKey, "resource:image-resource");
            assert.ok(canvas.connections.some((edge) => edge.fromNodeId === reference.id && edge.toNodeId === target.id));
            assert.ok(canvas.connections.some((edge) => edge.fromNodeId === text.id && edge.toNodeId === target.id));
            assert.ok(target.metadata.composerContent.includes(words.data.content));
            assert.ok(target.metadata.composerContent.includes("@图片1"));
            quotes.push({ nodeId: body.nodeId, revision: canvas.revision, prompt: target.metadata.composerContent, referenceId: reference.id });
            return reply({ canvasId: "canvas", nodeId: body.nodeId, canvasRevision: canvas.revision, configRevision: 4, referenceNodeIds: [reference.id], pricing: { rateRevision: 5, modelKey: "fixture::image", kind: "image", resolution: "1024x1024", durationMs: 0, points: 8, pointsPerSecond: 0 } });
        }
        if (url.pathname === "/api/team/generation/submit") {
            const body = request.postDataJSON();
            assert.equal(body.canvasRevision, canvas.revision);
            assert.equal(body.nodeId, quotes.at(-1).nodeId);
            assert.equal(canvas.nodes.find((node) => node.id === body.nodeId).metadata.composerContent, quotes.at(-1).prompt);
            operations.push(body.operationId);
            charge = { id: "charge", teamId: member.teamId, memberId: member.id, canvasId: body.canvasId, nodeId: body.nodeId, taskId: "task", kind: "image", modelKey: "fixture::image", canvasRevision: body.canvasRevision, configRevision: body.configRevision, rateRevision: body.rateRevision, status: "reserved", points: 8 };
            canvas = { ...canvas, revision: canvas.revision + 1, nodes: canvas.nodes.map((node) => node.id === body.nodeId ? { ...node, metadata: { ...node.metadata, taskId: "task", status: "loading", taskStatus: "running" } } : node) };
            return reply({ charge, replayed: false });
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
        await frame.getByText("积分待报价", { exact: true }).first().waitFor();
        await frame.getByRole("button", { name: "生成", exact: true }).click();
        const confirmation = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
        await confirmation.getByText(/预计使用 8 积分/).waitFor();
        await confirmation.getByRole("button", { name: "取消", exact: true }).click();
        const firstNode = quotes.at(-1).nodeId;
        assert.equal(operations.length, 0);
        await frame.getByRole("button", { name: "生成", exact: true }).click();
        await confirmation.getByText(/预计使用 8 积分/).waitFor();
        assert.equal(quotes.at(-1).nodeId, firstNode);
        words.data.content = "蓝色小船";
        words.teamRevision = "c".repeat(64);
        await confirmation.getByRole("button", { name: "确认生成", exact: true }).click();
        const notice = frame.getByText(/团队素材已变化.*请重新报价/).first();
        await notice.waitFor({ state: "visible" });
        assert.equal(operations.length, 0);
        await frame.getByRole("dialog").filter({ hasText: "团队生成提示" }).getByRole("button", { name: "知道了" }).click();
        await frame.getByRole("button", { name: "生成", exact: true }).click();
        await confirmation.getByText(/预计使用 8 积分/).waitFor();
        assert.match(quotes.at(-1).prompt, /蓝色小船/);
        const submitted = page.waitForResponse((response) => response.request().method() === "POST" && new URL(response.url()).pathname === "/api/team/generation/submit" && response.ok());
        await confirmation.getByRole("button", { name: "确认生成", exact: true }).click();
        await submitted;
        await frame.getByText("当前画布 · 1 个进行中", { exact: true }).waitFor();
        await frame.getByRole("button", { name: "适合屏幕", exact: true }).click();
        const running = frame.locator('[data-task-id="task"][data-node-status="loading"][data-task-status="running"]');
        await running.waitFor({ state: "visible" });
        assert.equal(await running.getAttribute("data-node-id"), charge.nodeId);
        assert.equal(operations.length, 1);
        assert.equal(canvas.nodes.find((node) => node.id === "image").metadata.composerContent, prompt);
        assert.ok(calls.every((call) => call.includes(" /api/team/")));
        assert.equal(calls.filter((call) => call === "POST /api/team/points/estimate").length, 0);
        assert.deepEqual(errors, []);
    } catch (error) {
        console.error({ calls, errors, operations, quotes, frame: await page.locator('iframe[title="团队画布"]').count() ? (await page.frameLocator('iframe[title="团队画布"]').locator("body").innerText()).slice(0, 2500) : "" });
        throw error;
    } finally {
        await context.close();
        await browser.close();
    }
});
