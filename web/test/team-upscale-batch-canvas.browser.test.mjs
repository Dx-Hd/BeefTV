import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { createServer } from "vite";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=", "base64");

test("团队画布批量超分支持混合视频并恢复原批次", { timeout: 240000 }, async () => {
    const sandbox = await mkdtemp(path.join(tmpdir(), "team-upscale-batch-canvas-"));
    const vite = await createServer({ root, configFile: false, envDir: sandbox, envPrefix: "UPSCALE_TEST_", cacheDir: path.join(sandbox, "vite"), resolve: { alias: { "@": path.join(root, "src") } }, esbuild: { jsx: "automatic" }, server: { host: "127.0.0.1", port: 0, watch: { ignored: ["**/*"] } }, logLevel: "silent" });
    let browser;
    try {
        await vite.listen();
        const origin = `http://127.0.0.1:${vite.httpServer.address().port}`;
        browser = await chromium.launch({ headless: true });
        for (const { mixed, videoAvailable } of [{ mixed: true, videoAvailable: false }, { mixed: false, videoAvailable: false }, { mixed: true, videoAvailable: true }]) {
            const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: "block" });
            const page = await context.newPage();
            page.setDefaultTimeout(20000);
            const errors = [], calls = [], operations = [], receipts = new Map();
            const member = { id: "member", teamId: "team", login: "fixture", displayName: "测试成员", role: "editor", active: true };
            const sources = [
                { id: "source-1", type: "image", title: "图片一", position: { x: 20, y: 80 }, width: 200, height: 180, metadata: { status: "success", storageKey: "resource:source-1", naturalWidth: 1, naturalHeight: 1 } },
                { id: "source-2", type: "image", title: "图片二", position: { x: 20, y: 300 }, width: 200, height: 180, metadata: { status: "success", storageKey: "resource:source-2", naturalWidth: 1, naturalHeight: 1 } },
                ...(mixed ? [{ id: "source-video", type: "video", title: "视频素材", position: { x: 20, y: 520 }, width: 200, height: 180, metadata: { status: "success", storageKey: "resource:source-video", durationMs: 1000 } }] : []),
            ];
            let canvas = {
                id: "canvas", title: "团队画布", revision: 1, createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z",
                nodes: [...sources, { id: "processor", type: "upscale", title: "超分处理", position: { x: 300, y: 100 }, width: 280, height: 300, metadata: { upscale: { channelId: "beeftv", scale: 2, image: { mode: "precision", model: "Standard V2", outputFormat: "png" }, video: { mode: "precision", model: "Proteus" } } } }],
                connections: sources.map(source => ({ id: `edge-${source.id}`, fromNodeId: source.id, toNodeId: "processor" })), chatSessions: [], activeChatId: null,
            };
            page.on("pageerror", error => errors.push(error.message));
            await context.route("**/*", async route => {
                try {
                    const request = route.request(), url = new URL(request.url());
                    if (url.origin !== origin) { errors.push(`external ${url.origin}`); return route.abort(); }
                    if (!url.pathname.startsWith("/api/")) return route.continue();
                    calls.push(`${request.method()} ${url.pathname}`);
                    const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
                    if (url.pathname === "/api/team/login") return reply({ member, session: "fixture-session" });
                    if (url.pathname === "/api/team/me") return reply(member);
                    if (url.pathname === "/api/team/points") return reply({ account: { balance: 100 }, events: [] });
                    if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/resources", "/api/team/point-rates", "/api/team/image-point-rates", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
                    if (["/api/team/models", "/api/team/text-models"].includes(url.pathname)) return reply({ models: [] });
                    if (url.pathname === "/api/team/upscale/capabilities") return reply({ modes: [{ mediaType: "image", mode: "precision", models: ["Standard V2"], scales: [1, 2, 3, 4], outputFormats: ["png"] }, { mediaType: "video", mode: "precision", models: ["Proteus"], scales: [1, 2, 3, 4], outputFormats: ["mp4"] }], supportedSourceTypes: ["image/png", "image/jpeg", "image/webp", ...(videoAvailable ? ["video/mp4"] : [])], videoAvailable });
                    if (/^\/api\/team\/resources\/source-[12]\/file$/.test(url.pathname)) return route.fulfill({ status: 200, contentType: "image/png", body: png });
                    if (url.pathname === "/api/team/resources/source-video/file") return route.fulfill({ status: 200, contentType: "video/mp4", body: Buffer.alloc(0) });
                    if (url.pathname === "/api/team/canvases") return reply([canvas]);
                    if (url.pathname === "/api/team/canvases/canvas/revision") return reply({ revision: canvas.revision });
                    if (url.pathname === "/api/team/canvases/canvas" && request.method() === "GET") return reply(canvas);
                    if (url.pathname === "/api/team/canvases/canvas" && request.method() === "PUT") {
                        const body = request.postDataJSON();
                        assert.equal(body.revision, canvas.revision);
                        canvas = { ...canvas, ...body.document, revision: canvas.revision + 1 };
                        return reply({ document: canvas });
                    }
                    if (url.pathname === "/api/team/upscale/batch/quote") {
                        assert.ok(!mixed || videoAvailable);
                        const body = request.postDataJSON();
                        assert.equal(body.canvasId, "canvas");
                        assert.deepEqual(body.items.map(item => item.sourceNodeId).sort(), sources.map(source => source.id).sort());
                        for (const item of body.items) {
                            const kind = sources.find(source => source.id === item.sourceNodeId)?.type;
                            assert.ok(canvas.nodes.some(node => node.id === item.outputNodeId && node.type === kind));
                            assert.ok(canvas.connections.some(edge => edge.fromNodeId === "processor" && edge.toNodeId === item.outputNodeId));
                            assert.equal("mediaTypes" in item, false);
                        }
                        return reply({ canvasId: "canvas", canvasRevision: canvas.revision, totalPoints: mixed ? 36 : 20, items: body.items.map((item, index) => {
                            const video = item.sourceNodeId === "source-video", points = [8, 12, 16][index];
                            return { ...item, canvasId: "canvas", canvasRevision: canvas.revision, modelKey: "beeftv::fixture", quoteHash: ["a", "b", "c"][index].repeat(64), pricing: { rateRevision: 2, mediaType: video ? "video" : "image", mode: "precision", model: video ? "Proteus" : "Standard V2", scale: 2, outputFormat: video ? "mp4" : "png", sourceWidth: 1, sourceHeight: 1, ...(video ? { durationMs: 1000 } : {}), maxSourcePixels: 100, pointsPerUnit: points, points } };
                        }) });
                    }
                    if (url.pathname === "/api/team/upscale/batch/submit") {
                        const body = request.postDataJSON();
                        assert.equal(body.canvasRevision, canvas.revision);
                        operations.push(body.operationId);
                        const charges = body.items.map((item, index) => ({ id: `charge-${operations.length}-${index}`, teamId: "team", memberId: "member", canvasId: "canvas", nodeId: item.outputNodeId, taskId: `task-${operations.length}-${index}`, kind: "upscale", modelKey: "beeftv::fixture", points: [8, 12, 16][index], status: "reserved", canvasRevision: body.canvasRevision + index, rateRevision: 2 }));
                        receipts.set(body.operationId, { charges, points: mixed ? 36 : 20, replayed: true });
                        canvas = { ...canvas, revision: canvas.revision + charges.length, nodes: canvas.nodes.map(node => {
                            const charge = charges.find(item => item.nodeId === node.id);
                            return charge ? { ...node, metadata: { ...node.metadata, taskId: charge.taskId, taskStatus: "running", status: "loading", generationSubmissionState: "accepted" } } : node;
                        }) };
                        return route.abort("failed");
                    }
                    if (url.pathname.startsWith("/api/team/upscale/batch/by-operation/")) {
                        const operation = decodeURIComponent(url.pathname.split("/").pop());
                        const receipt = receipts.get(operation);
                        return receipt ? reply(receipt) : route.fulfill({ status: 404, json: { code: 404, msg: "未找到" } });
                    }
                    const taskMatch = url.pathname.match(/^\/api\/team\/(?:generation|upscale)\/task\/(task-\d+-\d+)$/);
                    if (taskMatch) {
                        const charge = [...receipts.values()].flatMap(item => item.charges).find(item => item.taskId === taskMatch[1]);
                        return reply({ charge, taskStatus: "running", progress: 10, outcome: { phase: "running", regenerate: "blocked", reason: "task_running" } });
                    }
                    return route.fulfill({ status: 404, json: { code: 404, msg: "未配置的测试接口" } });
                } catch (error) { errors.push(String(error)); await route.abort().catch(() => {}); }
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
                const processor = frame.locator('[data-node-id="processor"]');
                await processor.waitFor();
                await processor.click({ position: { x: 250, y: 20 } });
                const batch = processor.getByRole("button", { name: /批量超分|全部超分/ });
                await batch.waitFor();
                if (mixed && !videoAvailable) {
                    await batch.click();
                    await processor.getByRole("alert").getByText("批量超分暂不支持视频，请先断开视频素材后重试。", { exact: true }).waitFor();
                    assert.equal(calls.some(value => value.startsWith("POST /api/team/upscale/batch/")), false);
                    assert.equal(operations.length, 0);
                } else {
                    await batch.click();
                    const confirmation = frame.getByRole("dialog").filter({ hasText: "确认团队批量超分" });
                    await confirmation.getByText(mixed ? "图片一：8 积分；图片二：12 积分；视频素材：1 秒，16 积分。本次共预留 36 积分。" : "图片一：8 积分；图片二：12 积分。本次共预留 20 积分。").waitFor();
                    assert.doesNotMatch(await confirmation.innerText(), /[¥￥]|人民币|API 成本/);
                    const cleanup = page.waitForResponse(response => response.request().method() === "PUT" && new URL(response.url()).pathname === "/api/team/canvases/canvas" && response.request().postDataJSON().document.nodes.length === sources.length + 1);
                    await confirmation.getByRole("button", { name: /取\s*消/ }).click();
                    await confirmation.waitFor({ state: "hidden" });
                    await cleanup;
                    assert.equal(canvas.nodes.length, sources.length + 1);
                    assert.equal(operations.length, 0);
                    await batch.click();
                    await confirmation.getByRole("button", { name: "确认超分", exact: true }).click();
                    const warning = frame.getByRole("dialog").filter({ hasText: "团队批量超分提示" });
                    await warning.getByText(/尚未确认/).waitFor();
                    await warning.getByRole("button", { name: "知道了" }).click();
                    await warning.waitFor({ state: "hidden" });
                    assert.equal(operations.length, 1);
                    const pending = await frame.locator("body").evaluate(async () => {
                        const { readTeamUpscaleIntent } = await import("/src/services/team-canvas-upscale.ts");
                        const { getTeamCanvasSession } = await import("/src/services/team-canvas-session.ts");
                        return readTeamUpscaleIntent(getTeamCanvasSession());
                    });
                    assert.equal(pending.kind, "batch");
                    assert.equal(pending.request.operationId, operations[0]);
                    await batch.click();
                    const recovered = frame.getByRole("dialog").filter({ hasText: "已核对原批量超分" });
                    await recovered.getByText("原批次任务已同步，本次没有重新提交。").waitFor();
                    await recovered.getByRole("button", { name: "知道了" }).click();
                    await recovered.waitFor({ state: "hidden" });
                    const cleared = await frame.locator("body").evaluate(async () => {
                        const { readTeamUpscaleIntent } = await import("/src/services/team-canvas-upscale.ts");
                        const { getTeamCanvasSession } = await import("/src/services/team-canvas-session.ts");
                        return readTeamUpscaleIntent(getTeamCanvasSession());
                    });
                    assert.equal(cleared, undefined);
                    assert.equal(operations.length, 1);
                    assert.equal(calls.filter(value => value === `GET /api/team/upscale/batch/by-operation/${operations[0]}`).length, 1);
                    assert.equal(canvas.nodes.filter(node => node.metadata?.taskId).length, sources.length);
                    await batch.click();
                    await confirmation.getByRole("button", { name: "确认超分", exact: true }).click();
                    await warning.getByText(/尚未确认/).waitFor();
                    await warning.getByRole("button", { name: "知道了" }).click();
                    await warning.waitFor({ state: "hidden" });
                    assert.equal(operations.length, 2);
                    const secondOperation = operations[1];
                    const startupLookup = page.waitForResponse(response => response.request().method() === "GET" && new URL(response.url()).pathname === `/api/team/upscale/batch/by-operation/${secondOperation}`);
                    await page.locator('iframe[title="团队画布"]').evaluate(element => element.contentWindow.location.reload());
                    await startupLookup;
                    await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
                    const startup = frame.getByRole("dialog").filter({ hasText: "已核对原生成操作" });
                    await startup.getByText("已恢复上次团队生成，请查看画布任务状态；本次没有重新生成。").waitFor();
                    await startup.getByRole("button", { name: "知道了" }).click();
                    const afterStartup = await frame.locator("body").evaluate(async () => {
                        const { readTeamUpscaleIntent } = await import("/src/services/team-canvas-upscale.ts");
                        const { getTeamCanvasSession } = await import("/src/services/team-canvas-session.ts");
                        return readTeamUpscaleIntent(getTeamCanvasSession());
                    });
                    assert.equal(afterStartup, undefined);
                    assert.equal(operations.length, 2);
                    assert.equal(calls.filter(value => value === `GET /api/team/upscale/batch/by-operation/${secondOperation}`).length, 1);
                    assert.equal(canvas.nodes.filter(node => node.metadata?.taskId).length, sources.length * 2);
                }
                assert.doesNotMatch(await frame.locator("body").innerText(), /[¥￥]|人民币|API 成本/);
                assert.deepEqual(errors, []);
            } catch (error) {
                console.error({ mixed, calls, errors, frame: await page.locator('iframe[title="团队画布"]').count() ? (await page.frameLocator('iframe[title="团队画布"]').locator("body").innerText()).slice(0, 3000) : "" });
                throw error;
            } finally { await context.close(); }
        }
    } finally {
        await browser?.close();
        await vite.close();
        await rm(sandbox, { recursive: true, force: true });
    }
});
