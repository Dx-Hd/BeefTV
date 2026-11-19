import { test } from "node:test";
import assert from "node:assert/strict";
import { createServer as createNetServer } from "node:net";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { createServer } from "vite";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const image = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=", "base64");
const digest = "a".repeat(64);
const scene = { imageType: "landscape", style: [], subjects: [], intendedFocus: "风景", compositionType: [], lightingType: [], mood: "平静", estimatedIntent: "空间感", sceneDepth: "medium" };

test("团队批改弹窗核对报告并逐阶段确认积分", { timeout: 180000 }, async () => {
    const sandbox = await mkdtemp(path.join(tmpdir(), "team-art-critique-modal-"));
    const port = await new Promise((resolve, reject) => {
        const server = createNetServer();
        server.once("error", reject);
        server.listen(0, "127.0.0.1", () => { const selected = server.address().port; server.close((error) => error ? reject(error) : resolve(selected)); });
    });
    const vite = await createServer({ root, configFile: false, envDir: sandbox, cacheDir: path.join(sandbox, "vite-cache"), envPrefix: "SYNTHETIC_FIXTURE_", resolve: { alias: { "@": path.join(root, "src") } }, esbuild: { jsx: "automatic" }, server: { host: "127.0.0.1", port, strictPort: true, watch: { ignored: ["**/*"] } }, logLevel: "silent" });
    let browser;
    try {
        await vite.listen();
        const origin = `http://127.0.0.1:${vite.httpServer.address().port}`;
        browser = await chromium.launch({ headless: true });
        for (const scenario of ["unready", "active", "delivery", "personal"]) {
            const context = await browser.newContext({ viewport: { width: 1440, height: 960 }, serviceWorkers: "block" });
            const page = await context.newPage();
            const calls = [], errors = [], submitted = [];
            let delivery;
            page.setDefaultTimeout(30000);
            let closing = false;
            page.on("pageerror", (error) => errors.push(error.message));
            await context.route("**/*", async (route) => {
                try {
                    const request = route.request();
                    const url = new URL(request.url());
                    if (url.origin !== origin) return route.abort();
                    if (url.pathname === "/_parent") return route.fulfill({ contentType: "text/html; charset=utf-8", body: `<iframe title="团队画布" style="width:1440px;height:960px" src="/_fixture?editor=1&prior=1${scenario === "active" || scenario === "delivery" ? "&active=1" : ""}"></iframe>` });
                    if (url.pathname === "/_fixture") return route.fulfill({ contentType: "text/html", body: '<!doctype html><html><head><meta charset="utf-8"></head><body><div id="root"></div><script type="module" src="/test/fixtures/team-art-critique-harness.tsx"></script></body></html>' });
                    if (!url.pathname.startsWith("/api/")) return route.continue();
                    calls.push(`${request.method()} ${url.pathname}`);
                    if (url.pathname.endsWith("/fixture-image/file")) return route.fulfill({ status: 200, contentType: "image/png", body: image });
                    const ok = (data) => route.fulfill({ json: { code: 0, data, msg: "" } });
                    if (url.pathname === "/api/team/art-critique/models") return ok({ models: [{ modelKey: "fixture::vision", displayName: "合成视觉模型", configRevision: 1, rateRevision: 1, maxOutputTokens: 100, maxImageBytes: 10000, maxImagePixels: 100, stages: [] }] });
                    if (url.pathname === "/api/team/art-critique/report") return ok(delivery ? { status: "verified", canvasId: "canvas", nodeId: "critique", canvasRevision: 2, deliveredRevision: 2, runId: delivery.runId, stateSha256: digest, verifiedState: delivery.state } : { status: "unverified", canvasId: "canvas", nodeId: "critique", canvasRevision: 1 });
                    if (url.pathname === "/api/team/art-critique/apply") {
                        delivery = request.postDataJSON();
                        return ok({ runId: delivery.runId, canvasId: "canvas", nodeId: "critique", revision: 2, replayed: false });
                    }
                    if (url.pathname === "/api/team/canvases/canvas") return ok({ id: "canvas", revision: 2, title: "合成画布", createdAt: "2026-01-01", updatedAt: "2026-01-01", nodes: [{ id: "image", type: "image", title: "测试图片", position: { x: 0, y: 0 }, width: 320, height: 200, metadata: { storageKey: "resource:fixture-image" } }, { id: "critique", type: "ai-art-critique", title: "批改", position: { x: 0, y: 0 }, width: 560, height: 420, metadata: delivery ? { artCritique: delivery.state } : {} }], connections: [{ id: "edge", fromNodeId: "image", toNodeId: "critique" }], chatSessions: [], activeChatId: null, backgroundMode: "dots", showImageInfo: false, viewport: { x: 0, y: 0, k: 1 }, directorScenes: [] });
                    if (url.pathname === "/api/team/art-critique/active") return ok({ state: "missing", configRevision: 0 });
                    if (url.pathname === "/api/team/art-critique/lookup") return ok({ state: "missing" });
                    if (url.pathname === "/api/team/art-critique/quote") {
                        const input = request.postDataJSON();
                        return ok({ operationId: input.operationId, canvasId: input.canvasId, canvasRevision: input.canvasRevision, nodeId: input.nodeId, sourceNodeId: input.sourceNodeId, resourceId: "fixture-image", contentSha256: digest, configRevision: 1, pricing: { modelKey: input.modelKey, stage: input.stage, rateRevision: 1, points: 5 }, confirmation: digest });
                    }
                    if (url.pathname === "/api/team/art-critique/submit") {
                        const { request: input, quote } = request.postDataJSON();
                        submitted.push(input.stage);
                        const data = input.stage === "analyze_art_scene" ? { scene } : { candidates: [] };
                        return ok({ replayed: false, receipt: { state: "received", operationId: input.operationId, stage: input.stage, confirmation: quote.confirmation, resourceId: quote.resourceId, contentSha256: quote.contentSha256, canvasRevision: quote.canvasRevision, configRevision: quote.configRevision, response: { content: "", toolCalls: [{ id: input.stage, type: "function", function: { name: input.stage, arguments: JSON.stringify(data) } }] } } });
                    }
                    if (url.pathname.startsWith("/api/team/")) return ok({ models: [] });
                    return route.fulfill({ status: 400, json: { code: 400, msg: "合成测试拒绝个人任务" } });
                } catch (error) {
                    if (!closing) { errors.push(error instanceof Error ? error.message : String(error)); await route.abort().catch(() => {}); }
                }
            });
            try {
                if (scenario === "personal") {
                    await page.goto(`${origin}/_fixture`);
                    const button = page.getByRole("button", { name: "开始批改", exact: true });
                    await button.waitFor();
                    assert.equal(await button.isEnabled(), true);
                    await button.click();
                    await page.getByText("批改失败", { exact: true }).waitFor();
                    assert.ok(calls.includes("POST /api/tasks"));
                    assert.ok(calls.every(call => !call.includes(" /api/team/") && !call.includes(" /api/creation-runs")));
                } else {
                    await page.goto(`${origin}/_parent`);
                    const frame = await (await page.locator("iframe").elementHandle()).contentFrame();
                    assert.ok(frame);
                    const button = frame.getByRole("button", { name: "开始批改", exact: true });
                    await button.waitFor();
                    assert.equal(await frame.getByText("既有批改报告", { exact: false }).count(), 0);
                    if (scenario === "unready") {
                        assert.equal(await button.isDisabled(), true);
                        assert.ok(calls.every((call) => !call.startsWith("POST ")));
                    } else {
                        await frame.getByText("报告尚未核对").waitFor();
                        await frame.getByRole("combobox", { name: "团队批改模型" }).waitFor();
                        await button.click();
                        await frame.getByText("场景分析：5 积分").waitFor();
                        const approval = frame.locator(".ant-modal").filter({ hasText: "确认批改积分" });
                        if (scenario === "active") {
                            await approval.getByRole("button", { name: /取\s*消/ }).click();
                            await frame.getByText("已取消批改阶段积分确认").waitFor();
                            assert.deepEqual(submitted, []);
                            await button.click();
                            await frame.getByText("场景分析：5 积分").waitFor();
                            await approval.getByRole("button", { name: /确\s*认/ }).click();
                            await frame.getByText("构图检查：5 积分").waitFor();
                            await approval.getByRole("button", { name: /取\s*消/ }).click();
                            assert.deepEqual(submitted, ["analyze_art_scene"]);
                        } else {
                            for (const label of ["场景分析", "构图检查", "色彩检查", "光影检查", "结构检查"]) {
                                await frame.getByText(`${label}：5 积分`).waitFor();
                                await approval.getByRole("button", { name: /确\s*认/ }).click();
                            }
                            await frame.getByText("本轮未发现重点问题", { exact: false }).first().waitFor({ timeout: 45000 });
                            assert.deepEqual(submitted, ["analyze_art_scene", "review_art_composition", "review_art_color", "review_art_lighting", "review_art_structure"]);
                            assert.ok(calls.includes("POST /api/team/art-critique/apply"));
                            assert.ok(calls.includes("GET /api/team/canvases/canvas"));
                        }
                        assert.ok(calls.every((call) => !call.includes(" /api/creation-runs") && !call.includes(" /api/tasks") && !call.includes(" /api/ai/")));
                    }
                }
                assert.deepEqual(errors, []);
            } catch (error) {
                const frame = page.frames().find((item) => item.url().includes("/_fixture"));
                console.error({ scenario, calls, errors, body: frame ? await frame.locator("body").innerText().catch(() => "unavailable") : "no fixture frame" });
                throw error;
            } finally {
                closing = true;
                await context.close();
            }
        }
    } finally {
        await browser?.close();
        await vite.close();
        await rm(sandbox, { recursive: true, force: true });
    }
});
