import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { chromium } from "playwright";

const origin = process.env.TEAM_UNIFIED_FIXTURE_URL;
const jpeg = await readFile(new URL("../public/short-drama-styles/urban-live-action.jpg", import.meta.url));

function publicBrandOrTeamCover(route, request, url) {
    if (request.method() !== "GET") return;
    if (url.pathname === "/api/public/appearance") {
        assert.equal(request.headers().authorization, undefined);
        return route.fulfill({ json: { code: 0, data: {}, msg: "ok" } });
    }
    if (/^\/api\/team\/resources\/[^/]+\/thumbnail$/.test(url.pathname)) {
        assert.equal(request.headers().authorization, "Bearer fixture-session");
        return route.fulfill({ contentType: "image/jpeg", body: jpeg });
    }
}
const pixel = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO7cpssAAAAASUVORK5CYII=", "base64");

test("团队批量创作表按行确认积分并在断线后恢复原操作", { skip: !origin, timeout: 150000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1440, height: 960 } });
    const page = await context.newPage();
    page.setDefaultTimeout(20000);
    const calls = [], errors = [], quotes = [], submissions = [];
    const member = { id: "member", teamId: "team", login: "fixture", displayName: "测试成员", role: "editor", active: true };
    const image = (id, x) => ({ id, type: "image", title: id, position: { x, y: 760 }, width: 300, height: 240, metadata: { status: "success", content: `data:image/png;base64,${pixel.toString("base64")}`, storageKey: `resource:${id}` } });
    const now = "2026-01-01T00:00:00.000Z";
    let canvas = { id: "canvas", title: "批量画布", revision: 1, createdAt: now, updatedAt: now, nodes: [
        { id: "table", type: "batch-table", title: "批量创作表", position: { x: 20, y: 40 }, width: 1280, height: 560, metadata: { batchTable: { operation: "try_on", concurrency: 5, referenceColumns: [{ id: "reference-1", label: "参考图 1" }, { id: "reference-2", label: "参考图 2" }], rows: [
            { id: "row-a", enabled: true, inputNodeIds: ["person-a", "garment"], prompt: "为@参考图1换上@参考图2" },
            { id: "row-b", enabled: true, inputNodeIds: ["person-b", "garment"], prompt: "保留人物并替换服装" },
        ] } } }, image("person-a", 20), image("person-b", 350), image("garment", 680),
    ], connections: [] };
    let receipt;
    let quoteFails = true;
    page.on("pageerror", (error) => errors.push(error.message));
    await context.route("**/*", async (route) => {
        const request = route.request(), url = new URL(request.url());
        if (url.origin !== origin) return route.abort();
        if (!url.pathname.startsWith("/api/")) return route.continue();
        const cover = publicBrandOrTeamCover(route, request, url);
        if (cover) return cover;
        calls.push(`${request.method()} ${url.pathname}`);
        const reply = (data) => route.fulfill({ json: { code: 0, data, msg: "ok" } });
        if (url.pathname === "/api/team/login") return reply({ member, session: "fixture-session" });
        if (url.pathname === "/api/team/me") return reply(member);
        if (url.pathname === "/api/team/points") return reply({ account: { balance: 100 }, events: [] });
        if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/resources", "/api/team/point-rates", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
        if (/^\/api\/team\/resources\/[^/]+\/file$/.test(url.pathname)) return route.fulfill({ contentType: "image/png", body: pixel });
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
            const rows = canvas.nodes.find((node) => node.id === "table").metadata.batchTable.rows;
            const items = body.items.map((item, index) => {
                const row = rows[index], node = canvas.nodes.find((value) => value.id === item.nodeId);
                assert.equal(row.outputNodeId, node.id);
                assert.equal(node.metadata.composerContent, row.prompt);
                assert.equal(item.count, 1);
                const edges = canvas.connections.filter((edge) => edge.toNodeId === node.id);
                const refs = edges.filter((edge) => edge.relation !== "batch-output").map((edge) => edge.fromNodeId);
                assert.deepEqual(refs, row.inputNodeIds);
                assert.ok(edges.some((edge) => edge.fromNodeId === "table" && edge.storyboardRowId === row.id));
                return { count: 1, quote: { canvasId: "canvas", nodeId: node.id, canvasRevision: canvas.revision, configRevision: 4, referenceNodeIds: refs, pricing: { rateRevision: 5, modelKey: "fixture::image", kind: "image", resolution: "1024x1024", durationMs: 0, points: 8, pointsPerSecond: 0 } } };
            });
            quotes.push(body);
            return reply({ canvasId: "canvas", canvasRevision: canvas.revision, totalTasks: 2, totalPoints: 16, items });
        }
        if (url.pathname === "/api/team/generation/batch/submit") {
            const body = request.postDataJSON();
            submissions.push(body);
            if (receipt) { assert.deepEqual(body, submissions[0]); return reply({ ...receipt, replayed: true }); }
            assert.equal(body.canvasRevision, canvas.revision);
            const charges = body.items.map((item, index) => ({ id: `charge-${index}`, teamId: "team", memberId: "member", canvasId: "canvas", nodeId: item.nodeId, taskId: `task-${index}`, kind: "image", modelKey: "fixture::image", status: "reserved", points: 8 }));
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
        await page.getByRole("listitem").filter({ hasText: "批量画布" }).getByRole("button", { name: "打开", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        const table = frame.locator('[data-node-id="table"]');
        const generate = table.getByRole("button", { name: /生成未完成项/ });
        await table.click({ position: { x: 20, y: 20 } });
        await generate.click();
        const quoteError = frame.getByRole("dialog").filter({ hasText: "团队批量生成提示" });
        await quoteError.getByText("合成报价不可用。本次尚未提交生成。", { exact: true }).waitFor({ state: "visible" });
        assert.equal(submissions.length, 0);
        await quoteError.getByRole("button", { name: "知道了" }).click();
        await generate.click();
        const confirmation = frame.getByRole("dialog").filter({ hasText: "确认团队批量生成" });
        await confirmation.getByText(/生成 2 项.*16 积分/).waitFor();
        const ids = quotes[0].items.map((item) => item.nodeId);
        const visibleDialogs = await frame.getByRole("dialog").allTextContents();
        assert.equal(visibleDialogs.length, 1, JSON.stringify(visibleDialogs));
        await confirmation.getByRole("button", { name: "取消", exact: true }).boundingBox();
        await confirmation.getByRole("button", { name: "取消", exact: true }).click();
        assert.equal(submissions.length, 0);
        await generate.click();
        await confirmation.getByText(/生成 2 项.*16 积分/).waitFor();
        assert.deepEqual(quotes[1].items.map((item) => item.nodeId), ids);
        const submitted = page.waitForRequest((request) => request.method() === "POST" && new URL(request.url()).pathname === "/api/team/generation/batch/submit");
        await confirmation.getByRole("button", { name: "确认生成", exact: true }).click();
        await submitted;
        await frame.getByText(/批量结果尚未确认/).first().waitFor({ state: "visible" });
        assert.equal(submissions.length, 1);
        await frame.getByRole("dialog").filter({ hasText: "团队批量生成提示" }).getByRole("button", { name: "核对原操作" }).click();
        const recovery = frame.getByRole("dialog").filter({ hasText: "已核对原生成操作" });
        await recovery.getByText(/本次没有重新生成/).waitFor({ state: "visible" });
        await recovery.getByRole("button", { name: "知道了" }).click();
        assert.equal(submissions.length, 2);
        assert.deepEqual(submissions[1], submissions[0]);
        assert.equal(new Set(submissions.map((item) => item.operationId)).size, 1);
        assert.ok(calls.every((call) => call.includes(" /api/team/")));
        assert.deepEqual(errors, []);
    } catch (error) {
        console.error({ calls, quotes, submissions, errors, frame: await page.locator('iframe[title="团队画布"]').count() ? (await page.frameLocator('iframe[title="团队画布"]').locator("body").innerText()).slice(0, 3000) : "" });
        throw error;
    } finally {
        await context.close();
        await browser.close();
    }
});

test("团队批量创作表展示任务状态并阻止重复生成", { skip: !origin, timeout: 90000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1440, height: 960 } });
    const page = await context.newPage();
    const calls = [];
    const member = { id: "member", teamId: "team", login: "fixture", displayName: "测试成员", role: "editor", active: true };
    const image = (id, y, metadata) => ({ id, type: "image", title: id, position: { x: 1000, y }, width: 240, height: 180, metadata });
    const canvas = { id: "status-canvas", title: "任务状态画布", revision: 1, createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z", nodes: [
        { id: "table", type: "batch-table", title: "批量创作表", position: { x: 20, y: 40 }, width: 1280, height: 560, metadata: { batchTable: { operation: "creative", concurrency: 5, referenceColumns: [{ id: "reference-1", label: "参考图 1" }], rows: [
            { id: "running-row", enabled: true, inputNodeIds: ["reference"], outputNodeId: "running-output", prompt: "生成图片" },
            { id: "review-row", enabled: true, inputNodeIds: ["reference"], outputNodeId: "review-output", prompt: "另一张图片" },
        ] } } },
        image("reference", 700, { status: "success", content: `data:image/png;base64,${pixel.toString("base64")}`, storageKey: "resource:reference" }),
        image("running-output", 900, { status: "loading", taskId: "running-task", taskStatus: "running", taskOutcome: { phase: "running", regenerate: "blocked", reason: "task_running" } }),
        image("review-output", 1100, { status: "error", taskId: "review-task", taskStatus: "failed", taskOutcome: { phase: "retrievable", regenerate: "blocked", reason: "submission_unknown" } }),
    ], connections: [] };
    await context.route("**/*", async route => {
        const request = route.request(), url = new URL(request.url());
        if (url.origin !== origin) return route.abort();
        if (!url.pathname.startsWith("/api/")) return route.continue();
        const cover = publicBrandOrTeamCover(route, request, url);
        if (cover) return cover;
        calls.push(`${request.method()} ${url.pathname}`);
        const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
        if (url.pathname === "/api/team/login") return reply({ member, session: "fixture-session" });
        if (url.pathname === "/api/team/me") return reply(member);
        if (url.pathname === "/api/team/points") return reply({ account: { balance: 100 }, events: [] });
        if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/resources", "/api/team/point-rates", "/api/team/image-point-rates", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
        if (["/api/team/models", "/api/team/text-models"].includes(url.pathname)) return reply({ models: [] });
        if (url.pathname === "/api/team/resources/reference/file") return route.fulfill({ contentType: "image/png", body: pixel });
        if (url.pathname === "/api/team/canvases") return reply([canvas]);
        if (url.pathname === "/api/team/canvases/status-canvas/revision") return reply({ revision: canvas.revision });
        if (url.pathname === "/api/team/canvases/status-canvas" && request.method() === "GET") return reply(canvas);
        if (url.pathname.startsWith("/api/team/generation/task/")) {
            const running = url.pathname.endsWith("running-task");
            const taskId = running ? "running-task" : "review-task";
            return reply({ charge: { id: taskId, teamId: "team", memberId: "member", canvasId: "status-canvas", nodeId: running ? "running-output" : "review-output", taskId, kind: "image", status: "reserved", points: 8 }, taskStatus: running ? "running" : "failed", progress: 10, outcome: running ? { phase: "running", regenerate: "blocked", reason: "task_running" } : { phase: "retrievable", regenerate: "blocked", reason: "submission_unknown" } });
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
        await page.getByRole("listitem").filter({ hasText: "任务状态画布" }).getByRole("button", { name: "打开", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        const table = frame.locator('[data-node-id="table"]');
        await table.getByRole("button", { name: "生成中", exact: true }).waitFor();
        await table.getByRole("button", { name: "结果待核对", exact: true }).waitFor();
        assert.equal(await table.getByRole("button", { name: "生成未完成项", exact: true }).isDisabled(), true);
        assert.equal(calls.some(call => call.includes("/generation/batch/submit")), false);
        assert.ok(calls.every(call => call.includes(" /api/team/")));
    } finally {
        await context.close();
        await browser.close();
    }
});
