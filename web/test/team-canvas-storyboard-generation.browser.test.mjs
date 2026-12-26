import { test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.TEAM_UNIFIED_FIXTURE_URL;
const row = (id, shotNumber, prompt) => ({ id, shotNumber, durationSeconds: 6, plotDescription: prompt, dialogue: "", characters: [], narrativeIntent: "", viewerPOV: "", performanceBlocking: "", shotSize: "", emotion: "", lightingAndAtmosphere: "", audioEffects: "", camera: "", motion: "", timeBeats: "", imageGenerationPrompt: prompt, ...(id === "row-a" ? { imagePromptTemplateVariables: { 项目视觉: "手绘动画", 首帧构图: "红伞" } } : {}), videoMotionPrompt: prompt, mustHave: [], optionalDetails: [], continuityOut: "", negativePrompt: "", assetBindings: [], status: "idle" });

test("分镜多节点一次报价确认并在丢失回执后恢复", { skip: !origin, timeout: 150000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1440, height: 960 } });
    const page = await context.newPage();
    page.setDefaultTimeout(20000);
    const calls = [], errors = [], submissions = [], quotes = [];
    const member = { id: "member", teamId: "team", login: "fixture", displayName: "测试成员", role: "editor", active: true };
    const picture = { id: "picture", kind: "image", title: "团队参考图", teamRevision: "a".repeat(64), data: { storageKey: "resource:picture", mimeType: "image/png" } };
    const words = { id: "words", kind: "text", title: "团队文字", teamRevision: "b".repeat(64), data: { content: "红色小船" } };
    const resource = { id: "picture", kind: "image", status: "ready", mimeType: "image/png", size: 100, width: 100, height: 100 };
    const now = "2026-01-01T00:00:00.000Z";
    let canvas = { id: "canvas", title: "分镜画布", revision: 1, createdAt: now, updatedAt: now, nodes: [{ id: "script", type: "script", title: "分镜脚本", position: { x: 80, y: 60 }, width: 1000, height: 620, metadata: { storyboard: { rows: [row("row-a", 1, "画面 @[asset:picture] @[asset:words]"), row("row-b", 2, "蓝色的天空")], visibleColumns: ["shotNumber", "durationSeconds", "imageGenerationPrompt"], referenceNodeIds: [] } } }], connections: [] };
    let receipt;
    let quoteFails = true;
    page.on("pageerror", (error) => errors.push(error.message));
    await context.route("**/*", async (route) => {
        const request = route.request(), url = new URL(request.url());
        if (url.origin !== origin) return route.abort();
        if (!url.pathname.startsWith("/api/")) return route.continue();
        calls.push(`${request.method()} ${url.pathname}`);
        const reply = (data) => route.fulfill({ json: { code: 0, data, msg: "ok" } });
        if (url.pathname === "/api/team/login") return reply({ member, session: "fixture-session" });
        if (url.pathname === "/api/team/me") return reply(member);
        if (url.pathname === "/api/team/points") return reply({ account: { balance: 100 }, events: [] });
        if (["/api/team/points/usage", "/api/team/projects", "/api/team/point-rates", "/api/team/audio-point-rates", "/api/team/resources"].includes(url.pathname)) return reply([]);
        if (url.pathname === "/api/team/assets") return reply([picture, words]);
        if (url.pathname === "/api/team/assets/picture") return reply(picture);
        if (url.pathname === "/api/team/assets/words") return reply(words);
        if (url.pathname === "/api/team/resources/picture") return reply(resource);
        if (url.pathname === "/api/team/resources/picture/file") return route.fulfill({ contentType: "image/png", body: Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO7cpssAAAAASUVORK5CYII=", "base64") });
        if (url.pathname === "/api/team/models") return reply({ models: [{ modelKey: "fixture::image", displayName: "测试图片模型", capability: "image", protocol: "openai" }] });
        if (url.pathname === "/api/team/text-models") return reply({ models: [] });
        if (url.pathname === "/api/team/image-point-rates") return reply([{ modelKey: "fixture::image", size: "1024x1024", quality: "standard", pointsPerImage: 8, allowReferenceImage: true }]);
        if (url.pathname === "/api/team/generation/capabilities") return reply({ batch: true });
        if (url.pathname === "/api/team/canvases") return reply([canvas]);
        if (url.pathname === "/api/team/canvases/canvas/revision") return reply({ revision: canvas.revision });
        if (url.pathname === "/api/team/canvases/canvas" && request.method() === "GET") return reply(canvas);
        if (url.pathname === "/api/team/canvases/canvas" && request.method() === "PUT") {
            const body = request.postDataJSON();
            assert.equal(body.revision, canvas.revision);
            canvas = { ...canvas, ...body.document, revision: canvas.revision + 1 };
            return reply({ document: canvas });
        }
        if (url.pathname === "/api/team/generation/batch/quote") {
            if (quoteFails) { quoteFails = false; return route.fulfill({ status: 503, json: { code: 503, msg: "合成报价不可用" } }); }
            const body = request.postDataJSON();
            assert.equal(body.canvasId, "canvas");
            assert.equal(body.items.length, 2);
            const details = body.items.map((item, index) => {
                const node = canvas.nodes.find((value) => value.id === item.nodeId);
                assert.ok(node && node.type === "image");
                assert.equal(item.count, 1);
                const references = canvas.connections.filter((edge) => edge.toNodeId === node.id).map((edge) => canvas.nodes.find((value) => value.id === edge.fromNodeId)).filter((value) => value && ["image", "video", "audio"].includes(value.type)).map((value) => value.id);
                return { count: 1, quote: { canvasId: "canvas", nodeId: node.id, canvasRevision: canvas.revision, configRevision: 4, referenceNodeIds: references, ...(node.metadata.promptTemplateOperation ? { promptFingerprint: "d".repeat(64), effectivePrompt: "合成提示词：手绘动画中的红伞" } : {}), pricing: { rateRevision: 5, modelKey: "fixture::image", kind: "image", resolution: "1024x1024", durationMs: 0, points: index === 0 ? 7 : 9, pointsPerSecond: 0 } } };
            });
            const first = canvas.nodes.find((node) => node.id === body.items[0].nodeId);
            assert.match(first.metadata.composerContent, /红色小船/);
            assert.equal(first.metadata.promptTemplateOperation, "storyboard_first_frame");
            assert.equal(first.metadata.promptTemplateVariables.首帧构图, "红伞");
            assert.ok(canvas.nodes.some((node) => node.metadata?.teamGenerationAssetId === "picture" && node.metadata.storageKey === "resource:picture"));
            assert.equal(canvas.nodes.find((node) => node.id === "script").metadata.storyboard.rows[0].imageNodeId, body.items[0].nodeId);
            quotes.push(body);
            return reply({ canvasId: "canvas", canvasRevision: canvas.revision, totalTasks: 2, totalPoints: 16, items: details });
        }
        if (url.pathname === "/api/team/generation/batch/submit") {
            const body = request.postDataJSON();
            submissions.push(body);
            if (receipt) {
                assert.deepEqual(body, submissions[0]);
                if (submissions.length === 2) return reply({ ...receipt, charges: receipt.charges.map((charge, index) => ({ ...charge, points: index === 0 ? 9 : 7 })), replayed: true });
                return reply({ ...receipt, replayed: true });
            }
            assert.equal(body.canvasRevision, canvas.revision);
            assert.equal(body.items[0].promptFingerprint, "d".repeat(64));
            assert.equal(body.items[1].promptFingerprint, undefined);
            const charges = body.items.map((item, index) => ({ id: `charge-${index}`, teamId: "team", memberId: "member", canvasId: "canvas", nodeId: item.nodeId, taskId: `task-${index}`, kind: "image", modelKey: "fixture::image", status: "reserved", points: index === 0 ? 7 : 9 }));
            canvas = { ...canvas, revision: canvas.revision + 1, nodes: canvas.nodes.map((node) => { const charge = charges.find((item) => item.nodeId === node.id); return charge ? { ...node, metadata: { ...node.metadata, status: "loading", taskStatus: "running", taskId: charge.taskId } } : node; }) };
            receipt = { charges, points: 16 };
            return route.abort("failed");
        }
        if (url.pathname.startsWith("/api/team/generation/task/")) {
            const id = decodeURIComponent(url.pathname.split("/").at(-1));
            const charge = receipt?.charges.find((item) => item.taskId === id);
            return reply({ charge, taskStatus: "running", progress: 10, outcome: { phase: "running", regenerate: "blocked", reason: "task_running" } });
        }
        return route.fulfill({ status: 404, json: { code: 404, msg: "未配置的测试接口" } });
    });
    try {
        await page.goto(`${origin}/team.html`);
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill("team");
        await page.getByLabel("成员账号").fill("fixture");
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        await page.getByRole("listitem").filter({ hasText: "分镜画布" }).getByRole("button", { name: "打开", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        await frame.locator('[data-node-id="script"]').getByRole("button", { name: "全屏编辑" }).click();
        const editor = frame.getByRole("dialog").filter({ hasText: "分镜脚本" });
        await editor.locator(".ant-table-selection-column input[type=checkbox]").first().check();
        await editor.getByRole("button", { name: "生成分镜图", exact: true }).click();
        const quoteError = frame.getByRole("dialog").filter({ hasText: "团队分镜生成提示" });
        await quoteError.getByText("合成报价不可用。本次尚未提交生成。", { exact: true }).waitFor({ state: "visible" });
        assert.equal(submissions.length, 0);
        await quoteError.getByRole("button", { name: "知道了" }).click();
        await editor.getByRole("button", { name: "生成分镜图", exact: true }).click();
        const confirmation = frame.getByRole("dialog").filter({ hasText: "确认团队分镜批量生成" });
        await confirmation.getByText(/生成 2 项.*16 积分/).waitFor();
        await confirmation.getByText("查看第 1 项实际发送的提示词").click();
        await confirmation.getByText("合成提示词：手绘动画中的红伞").waitFor({ state: "visible" });
        const firstIds = quotes[0].items.map((item) => item.nodeId);
        await confirmation.getByRole("button", { name: "取消", exact: true }).click();
        assert.equal(submissions.length, 0);
        await editor.getByRole("button", { name: "生成分镜图", exact: true }).click();
        await confirmation.getByText(/生成 2 项.*16 积分/).waitFor();
        assert.deepEqual(quotes[1].items.map((item) => item.nodeId), firstIds);
        const first = page.waitForRequest((request) => request.method() === "POST" && new URL(request.url()).pathname === "/api/team/generation/batch/submit");
        await confirmation.getByRole("button", { name: "确认生成", exact: true }).click();
        await first;
        await frame.getByText(/团队批量结果尚未确认/).first().waitFor({ state: "visible" });
        assert.equal(submissions.length, 1);
        await frame.getByRole("dialog").filter({ hasText: "团队分镜生成提示" }).getByRole("button", { name: "稍后" }).click();
        await page.locator('iframe[title="团队画布"]').evaluate((element) => element.contentWindow.location.reload());
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        const recovery = frame.getByRole("dialog").filter({ hasText: "原生成操作待核对" });
        await recovery.getByText(/团队批量结果尚未确认/).waitFor();
        assert.equal(submissions.length, 2);
        await recovery.getByRole("button", { name: "核对原操作", exact: true }).click();
        await frame.getByRole("dialog").filter({ hasText: "已核对原生成操作" }).getByText(/本次没有重新生成/).waitFor();
        assert.equal(submissions.length, 3);
        assert.deepEqual(submissions[1], submissions[0]);
        assert.deepEqual(submissions[2], submissions[0]);
        assert.equal(new Set(submissions.map((item) => item.operationId)).size, 1);
        assert.ok(calls.every((call) => call.includes(" /api/team/")));
        assert.deepEqual(errors, []);
    } catch (error) {
        console.error({ calls, submissions, quotes, errors, frame: await page.locator('iframe[title="团队画布"]').count() ? (await page.frameLocator('iframe[title="团队画布"]').locator("body").innerText()).slice(0, 3000) : "" });
        throw error;
    } finally {
        await context.close();
        await browser.close();
    }
});
