import { test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";
import { mediaConversionSourceFingerprint } from "../src/lib/media-conversion/contracts.ts";

const origin = process.env.TEAM_UNIFIED_FIXTURE_URL;
const image = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=", "base64");

test("团队转换图片必须与报价引用一致才可确认生成", { skip: !origin, timeout: 150000 }, async () => {
    assert.equal(new URL(origin).hostname, "127.0.0.1");
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1440, height: 960 }, serviceWorkers: "block" });
    const page = await context.newPage();
    page.setDefaultTimeout(20000);
    const errors = [], calls = [], operations = [];
    let closing = false, quoteCount = 0, charge, originalRequest;
    const member = { id: "member", teamId: "team", login: "fixture", displayName: "测试成员", role: "editor", active: true };
    const source = { id: "source", type: "image", title: "原图", position: { x: 20, y: 100 }, width: 220, height: 180, metadata: { storageKey: "resource:original", content: "/api/team/resources/original/file", mimeType: "image/png", naturalWidth: 1, naturalHeight: 1, status: "success" } };
    const conversion = { id: "conversion", type: "media-conversion", title: "转换图片", position: { x: 320, y: 100 }, width: 400, height: 360, metadata: { storageKey: "resource:converted", mimeType: "image/png", status: "success", mediaConversion: { schemaVersion: 1, operation: "grayscale", status: "completed", outputKind: "image", sourceNodeId: source.id, sourceFingerprint: mediaConversionSourceFingerprint(source), resultStorageKey: "resource:converted" } } };
    let canvas = { id: "canvas", title: "转换测试画布", revision: 1, createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z", nodes: [source, conversion, { id: "target", type: "image", title: "生成图片", position: { x: 820, y: 100 }, width: 300, height: 240, metadata: { composerContent: "参考转换图片生成", prompt: "参考转换图片生成", model: "fixture::image", count: 1 } }], connections: [{ id: "source-edge", fromNodeId: "source", toNodeId: "conversion" }, { id: "target-edge", fromNodeId: "conversion", toNodeId: "target" }] };
    page.on("pageerror", (error) => errors.push(error.message));
    await context.route("**/*", async (route) => {
        try {
            const request = route.request(), url = new URL(request.url());
            if (url.origin !== origin) return route.abort();
            if (!url.pathname.startsWith("/api/")) return route.continue();
            calls.push(`${request.method()} ${url.pathname}`);
            const reply = (data) => route.fulfill({ json: { code: 0, data, msg: "ok" } });
            if (url.pathname === "/api/team/login") return reply({ member, session: "fixture-session" });
            if (url.pathname === "/api/team/me") return reply(member);
            if (url.pathname === "/api/team/points") return reply({ account: { balance: 100 }, events: [] });
            if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/resources", "/api/team/point-rates", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
            if (/^\/api\/team\/resources\/(original|converted)\/file$/.test(url.pathname)) return route.fulfill({ contentType: "image/png", body: image });
            if (url.pathname === "/api/team/models") return reply({ models: [{ modelKey: "fixture::image", displayName: "测试图片模型", capability: "image", protocol: "openai" }] });
            if (url.pathname === "/api/team/text-models") return reply({ models: [] });
            if (url.pathname === "/api/team/image-point-rates") return reply([{ modelKey: "fixture::image", size: "1024x1024", quality: "standard", pointsPerImage: 8, allowReferenceImage: true }]);
            if (url.pathname === "/api/team/points/estimate") return reply({ items: [{ amount: 8, label: "8 积分", basis: "image", text: "8 积分" }], summary: { amount: 8, priced: 1, unknown: 0, text: "8 积分" } });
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
                quoteCount++;
                const body = request.postDataJSON();
                assert.equal(body.nodeId, "target");
                assert.ok(canvas.connections.some((edge) => edge.fromNodeId === "conversion" && edge.toNodeId === "target"));
                assert.equal(canvas.nodes.find((node) => node.id === "conversion").metadata.mediaConversion.resultStorageKey, "resource:converted");
                if (quoteCount === 1) return route.fulfill({ status: 503, json: { code: 503, msg: "合成转换报价不可用" } });
                return reply({ canvasId: "canvas", nodeId: body.nodeId, referenceNodeIds: quoteCount === 2 ? [] : ["conversion"], canvasRevision: canvas.revision, configRevision: 4, pricing: { rateRevision: 5, modelKey: "fixture::image", kind: "image", referenceImages: quoteCount === 3 ? 0 : 1, resolution: "1024x1024", durationMs: 0, points: 8, pointsPerSecond: 0 } });
            }
            if (url.pathname === "/api/team/generation/submit") {
                const body = request.postDataJSON();
                operations.push(body.operationId);
                if (charge) { assert.deepEqual(body, originalRequest); return reply({ charge, replayed: true }); }
                assert.equal(body.canvasRevision, canvas.revision);
                originalRequest = body;
                charge = { id: "charge", memberId: "member", canvasId: "canvas", nodeId: body.nodeId, taskId: "task", status: "reserved", points: 8 };
                canvas = { ...canvas, revision: canvas.revision + 1, nodes: canvas.nodes.map((node) => node.id === body.nodeId ? { ...node, metadata: { ...node.metadata, taskId: "task", status: "loading", taskStatus: "running" } } : node) };
                return route.abort("failed");
            }
            if (url.pathname === "/api/team/generation/task/task") return reply({ charge, taskStatus: "running", progress: 10, outcome: { phase: "running", regenerate: "blocked", reason: "task_running" } });
            return route.fulfill({ status: 404, json: { code: 404, msg: "未配置的测试接口" } });
        } catch (error) {
            if (!closing) { errors.push(error instanceof Error ? error.message : String(error)); await route.abort().catch(() => {}); }
        }
    });
    try {
        await page.goto(`${origin}/team.html`);
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill("team");
        await page.getByLabel("成员账号").fill("fixture");
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        await page.getByRole("listitem").filter({ hasText: "转换测试画布" }).getByRole("button", { name: "打开", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        await frame.locator('[data-node-id="target"]').click();
        await frame.getByRole("textbox", { name: "图片提示词" }).waitFor();
        await frame.getByRole("button", { name: "生成", exact: true }).click();
        let notice = frame.getByRole("dialog").filter({ hasText: "团队生成提示" });
        await notice.getByText(/团队转换图片暂时无法完成积分报价.*尚未提交生成/).waitFor({ state: "visible" });
        await notice.getByRole("button", { name: "知道了" }).click();
        await frame.getByRole("button", { name: "生成", exact: true }).click();
        notice = frame.getByRole("dialog").filter({ hasText: "团队生成提示" });
        await notice.getByText(/转换图片报价的参考素材与画布输入不一致/).waitFor({ state: "visible" });
        await notice.getByRole("button", { name: "知道了" }).click();
        assert.deepEqual(operations, []);
        await frame.getByRole("button", { name: "生成", exact: true }).click();
        notice = frame.getByRole("dialog").filter({ hasText: "团队生成提示" });
        await notice.getByText(/转换图片报价的参考数量与画布输入不一致/).waitFor({ state: "visible" });
        await notice.getByRole("button", { name: "知道了" }).click();
        assert.deepEqual(operations, []);
        await frame.getByRole("button", { name: "生成", exact: true }).click();
        const confirmation = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
        await confirmation.getByText(/预计使用 8 积分/).waitFor({ state: "visible" });
        await confirmation.getByRole("button", { name: "取消", exact: true }).click();
        assert.deepEqual(operations, []);
        await frame.getByRole("button", { name: "生成", exact: true }).click();
        await confirmation.getByRole("button", { name: "确认生成", exact: true }).click();
        const uncertain = frame.getByRole("dialog").filter({ hasText: "团队生成提示" });
        await uncertain.getByText(/生成结果尚未确认/).waitFor({ state: "visible" });
        await uncertain.getByRole("button", { name: "核对原操作" }).click();
        await frame.getByRole("dialog").filter({ hasText: "已核对原生成操作" }).waitFor({ state: "visible" });
        assert.deepEqual(operations, [originalRequest.operationId, originalRequest.operationId]);
        assert.ok(calls.every((call) => call.includes(" /api/team/")));
        assert.deepEqual(errors, []);
    } catch (error) {
        const frame = page.frames().find((item) => item.url().includes("editor=1"));
        const currentSource = canvas.nodes.find((node) => node.id === "source");
        console.error({ quoteCount, calls, errors, source: currentSource?.metadata, actualFingerprint: currentSource && mediaConversionSourceFingerprint(currentSource), conversion: canvas.nodes.find((node) => node.id === "conversion")?.metadata?.mediaConversion, body: frame ? (await frame.locator("body").innerText().catch(() => "unavailable")).slice(0, 2500) : "no frame" });
        throw error;
    } finally {
        closing = true;
        await context.close();
        await browser.close();
    }
});
