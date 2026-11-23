import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { createServer as createNetServer } from "node:net";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { createServer } from "vite";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=", "base64");
const webp = Buffer.from("UklGRjoAAABXRUJQVlA4IC4AAADQAQCdASoDAAIAAUAmJaACdLoB+AADsAD+6Wkf+YJX5Budf/2ln60P60P+XAAA", "base64");

test("真实团队画布图片格式、超分确认、丢回执恢复与查看者权限", { timeout: 360000 }, async () => {
    const port = await new Promise((done, fail) => {
        const probe = createNetServer().once("error", fail).listen(0, "127.0.0.1", () => {
            const { port } = probe.address();
            probe.close(() => done(port));
        });
    });
    const sandbox = await mkdtemp(path.join(tmpdir(), "team-upscale-canvas-"));
    const vite = await createServer({ root, configFile: false, envDir: sandbox, envPrefix: "UPSCALE_TEST_", cacheDir: path.join(sandbox, "vite"), resolve: { alias: { "@": path.join(root, "src") } }, esbuild: { jsx: "automatic" }, server: { host: "127.0.0.1", port, strictPort: true, watch: { ignored: ["**/*"] } }, logLevel: "silent" });
    let browser;
    try {
        await vite.listen();
        const origin = `http://127.0.0.1:${vite.httpServer.address().port}`;
        browser = await chromium.launch({ headless: true });
        for (const [role, mime] of [["editor", "image/png"], ["editor", "image/jpeg"], ["editor", "image/webp"], ["viewer", "image/png"]]) {
            const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: "block" });
            const page = await context.newPage();
            page.setDefaultTimeout(20000);
            const jpeg = Buffer.from(await page.evaluate(() => {
                const canvas = document.createElement("canvas");
                canvas.width = 3;
                canvas.height = 2;
                canvas.getContext("2d").fillRect(0, 0, 3, 2);
                return canvas.toDataURL("image/jpeg").split(",")[1];
            }), "base64");
            const source = mime === "image/jpeg" ? jpeg : mime === "image/webp" ? webp : png;
            const errors = [], calls = [], operations = [], charges = new Map();
            const member = { id: "member", teamId: "team", login: "fixture", displayName: "测试成员", role, active: true };
            let canvas = {
                id: "canvas", title: "团队画布", revision: 1, createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z",
                nodes: [
                    { id: "source", type: "image", title: "团队图片", position: { x: 40, y: 100 }, width: 260, height: 240, metadata: { status: "success", storageKey: "resource:source", mimeType: mime, naturalWidth: mime === "image/png" ? 1 : 3, naturalHeight: mime === "image/png" ? 1 : 2 } },
                    { id: "processor", type: "upscale", title: "超分处理", position: { x: 380, y: 100 }, width: 280, height: 240, metadata: { upscale: { channelId: "beeftv", scale: 2, image: { mode: "precision", model: "Standard V2", outputFormat: "png" }, video: { mode: "precision", model: "Proteus" } } } },
                ],
                connections: [{ id: "source-link", fromNodeId: "source", toNodeId: "processor" }], chatSessions: [], activeChatId: null,
            };
            let priceAvailable = false, recoveryCanvasReads = 0, releaseRecoveryRead;
            const recoveryReadGate = new Promise(resolve => { releaseRecoveryRead = resolve; });
            let holdRecoveryRead = false;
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
                    if (url.pathname === "/api/team/upscale/capabilities") return reply({ modes: [{ mediaType: "image", mode: "precision", models: ["Standard V2"], scales: [1, 2, 3, 4], outputFormats: ["png"] }], supportedSourceTypes: ["image/png", "image/jpeg", "image/webp"], videoAvailable: false });
                    if (url.pathname === "/api/team/resources/source/file") return route.fulfill({ status: 200, contentType: mime, body: source });
                    if (url.pathname === "/api/team/canvases") return reply([canvas]);
                    if (url.pathname === "/api/team/canvases/canvas/revision") return reply({ revision: canvas.revision });
                    if (url.pathname === "/api/team/canvases/canvas" && request.method() === "GET") {
                        if (holdRecoveryRead) {
                            recoveryCanvasReads++;
                            if (recoveryCanvasReads === 2) await recoveryReadGate;
                            if (recoveryCanvasReads === 3) {
                                await reply(canvas);
                                releaseRecoveryRead();
                                return;
                            }
                        }
                        return reply(canvas);
                    }
                    if (url.pathname === "/api/team/canvases/canvas" && request.method() === "PUT") {
                        assert.notEqual(role, "viewer");
                        const body = request.postDataJSON();
                        assert.equal(body.revision, canvas.revision);
                        canvas = { ...canvas, ...body.document, revision: canvas.revision + 1 };
                        return reply({ document: canvas });
                    }
                    if (url.pathname === "/api/team/upscale/quote") {
                        if (!priceAvailable) return route.fulfill({ status: 400, json: { code: 400, msg: "超分积分价目尚未配置" } });
                        const target = request.postDataJSON();
                        assert.ok(canvas.nodes.some(node => node.id === target.outputNodeId));
                        return reply({ ...target, canvasRevision: canvas.revision, modelKey: "beeftv::fixture", quoteHash: "a".repeat(64), pricing: { rateRevision: 2, mediaType: "image", mode: "precision", model: "Standard V2", scale: 2, outputFormat: "png", sourceWidth: mime === "image/png" ? 1 : 3, sourceHeight: mime === "image/png" ? 1 : 2, maxSourcePixels: 100, pointsPerUnit: 8, points: 8 } });
                    }
                    if (url.pathname === "/api/team/upscale/submit") {
                        assert.equal(role, "editor");
                        const body = request.postDataJSON();
                        assert.equal(body.canvasRevision, canvas.revision);
                        operations.push(body.operationId);
                        const charge = { id: `charge-${operations.length}`, teamId: "team", memberId: "member", canvasId: "canvas", nodeId: body.outputNodeId, taskId: `task-${operations.length}`, kind: "upscale", modelKey: "beeftv::fixture", points: 8, status: "reserved", canvasRevision: body.canvasRevision, rateRevision: 2 };
                        charges.set(body.operationId, charge);
                        canvas = { ...canvas, revision: canvas.revision + 1, nodes: canvas.nodes.map(node => node.id === charge.nodeId ? { ...node, metadata: { ...node.metadata, taskId: charge.taskId, taskStatus: "running", status: "loading", taskClientOperationId: body.operationId, generationSubmissionState: "accepted" } } : node) };
                        if (operations.length === 1) return route.abort("failed");
                        return reply({ charge, replayed: false });
                    }
                    if (url.pathname.startsWith("/api/team/upscale/by-operation/")) {
                        holdRecoveryRead = true;
                        const charge = charges.get(decodeURIComponent(url.pathname.split("/").pop()));
                        return charge ? reply({ charge }) : route.fulfill({ status: 404, json: { code: 404, msg: "未找到" } });
                    }
                    const taskMatch = url.pathname.match(/^\/api\/team\/(?:generation|upscale)\/task\/(task-\d+)$/);
                    if (taskMatch) {
                        const charge = [...charges.values()].find(item => item.taskId === taskMatch[1]);
                        return reply({ charge, taskStatus: "running", progress: 10, outcome: { phase: "running", regenerate: "blocked", reason: "task_running" } });
                    }
                    return route.fulfill({ status: 404, json: { code: 404, msg: "未配置的测试接口" } });
                } catch (error) { errors.push(String(error)); await route.abort().catch(() => {}); }
            });
            try {
                await page.goto(`${origin}/team.html`, { waitUntil: "domcontentloaded", timeout: 60000 });
                await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
                await page.getByLabel("团队编号").fill("team");
                await page.getByLabel("成员账号").fill("fixture");
                await page.getByLabel("密码").fill("fixture-password");
                await page.getByRole("button", { name: /^登\s*录$/ }).click();
                await page.getByRole("listitem").filter({ hasText: "团队画布" }).getByRole("button", { name: "打开", exact: true }).click();
                const frame = page.frameLocator('iframe[title="团队画布"]');
                await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
                await frame.locator('[data-node-id="processor"]').waitFor();
                const processor = frame.locator('[data-node-id="processor"]');
                await processor.getByText("团队图片").waitFor();
                if (role === "viewer") {
                    assert.equal(await processor.getByRole("button", { name: "超分", exact: true }).count(), 0);
                    assert.equal(operations.length, 0);
                } else {
                    await processor.click({ position: { x: 250, y: 20 } });
                    await processor.getByText("提交前将确认积分。", { exact: true }).waitFor();
                    const start = processor.getByRole("button", { name: "超分", exact: true });
                    await start.click();
                    const warning = frame.getByRole("dialog").filter({ hasText: "团队超分提示" });
                    await warning.getByText("超分积分价目尚未配置").waitFor();
                    await warning.getByRole("button", { name: "知道了" }).click();
                    assert.equal(operations.length, 0);
                    assert.equal(canvas.nodes.length, 2);
                    priceAvailable = true;
                    await start.click();
                    const confirmation = frame.getByRole("dialog").filter({ hasText: "确认团队超分" });
                    await confirmation.getByText("本次超分预计使用 8 积分。").waitFor();
                    const cleanup = page.waitForResponse(response => response.request().method() === "PUT" && new URL(response.url()).pathname === "/api/team/canvases/canvas" && response.request().postDataJSON().document.nodes.length === 2);
                    await confirmation.getByRole("button", { name: "取消", exact: true }).click();
                    await confirmation.waitFor({ state: "hidden" });
                    await cleanup;
                    assert.equal(canvas.nodes.length, 2);
                    assert.equal(operations.length, 0);
                    assert.equal(await frame.getByText("团队超分已提交").count(), 0);
                    await start.click();
                    await confirmation.getByRole("button", { name: "确认超分", exact: true }).click();
                    await warning.getByText(/尚未确认/).waitFor();
                    await warning.getByRole("button", { name: "知道了" }).click();
                    assert.equal(operations.length, 1);
                    const pending = await frame.locator("body").evaluate(async () => {
                        const { readTeamUpscaleIntent } = await import("/src/services/team-canvas-upscale.ts");
                        const { getTeamCanvasSession } = await import("/src/services/team-canvas-session.ts");
                        return readTeamUpscaleIntent(getTeamCanvasSession());
                    });
                    assert.equal(pending.request.operationId, operations[0]);
                    await start.click();
                    const recovered = frame.getByRole("dialog").filter({ hasText: "已核对原超分操作" });
                    await recovered.getByText("原任务已同步，本次没有重新提交。").waitFor();
                    await recovered.getByRole("button", { name: "知道了" }).click();
                    assert.ok(recoveryCanvasReads >= 3);
                    const cleared = await frame.locator("body").evaluate(async () => {
                        const { readTeamUpscaleIntent } = await import("/src/services/team-canvas-upscale.ts");
                        const { getTeamCanvasSession } = await import("/src/services/team-canvas-session.ts");
                        return readTeamUpscaleIntent(getTeamCanvasSession());
                    });
                    assert.equal(cleared, undefined);
                    assert.equal(operations.length, 1);
                    await start.click();
                    await confirmation.getByRole("button", { name: "确认超分", exact: true }).click();
                    const submitted = frame.getByRole("dialog").filter({ hasText: "团队超分已提交" });
                    await submitted.getByText("请在画布中查看任务状态和结果。").waitFor();
                    assert.equal(operations.length, 2);
                    assert.notEqual(operations[0], operations[1]);
                }
                assert.doesNotMatch(await frame.locator("body").innerText(), /[¥￥]|API 成本|人民币/);
                assert.deepEqual(errors, []);
            } catch (error) {
                console.error({ role, mime, calls, errors, frame: await page.locator('iframe[title="团队画布"]').count() ? (await page.frameLocator('iframe[title="团队画布"]').locator("body").innerText()).slice(0, 3000) : "" });
                throw error;
            } finally { await context.close(); }
        }
    } finally {
        await browser?.close();
        await vite.close();
        await rm(sandbox, { recursive: true, force: true });
    }
});
