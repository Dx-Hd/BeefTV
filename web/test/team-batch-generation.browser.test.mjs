import { after, before, test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.POINT_RATES_VITE_URL;
const browserTest = origin ? test : test.skip;
let browser;
before(async () => { if (origin) browser = await chromium.launch({ headless: true }); });
after(async () => { await browser?.close(); });

function fixture({ capabilities = true, role = "editor", loseReceipt = false, lagCanvas = false } = {}) {
    let canvas = {
        id: "batch-canvas", title: "测试批量画布", revision: 3, connections: [], nodes: [
            { id: "image-a", type: "image", title: "测试图片", position: { x: 50, y: 80 }, width: 240, height: 160, metadata: { status: "idle", model: "fixture::image", prompt: "fixture", size: "1024x1024", quality: "standard" } },
            { id: "video-b", type: "video", title: "测试视频", position: { x: 400, y: 80 }, width: 240, height: 160, metadata: { status: "idle", model: "fixture::video", prompt: "fixture", vquality: "720p", size: "16:9", seconds: "1" } },
            { id: "text-c", type: "text", title: "测试文字", position: { x: 750, y: 80 }, width: 240, height: 160, metadata: { content: "fixture" } },
        ],
    };
    const calls = [], quotes = [], submits = [], operations = new Map(), statuses = new Map();
    let drop = loseReceipt, rejectReplay = false, malformedQuote = false, wrongTotal = false, staleCanvas;
    let configRevision = 5, rateRevision = 7;
    const failures = [];
    const api = async route => {
        const request = route.request(), path = new URL(request.url()).pathname;
        calls.push(`${request.method()} ${path}`);
        const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
        if (path === "/api/team/login") return reply({ member: { id: "batch-member", teamId: "batch-team", login: "fixture", displayName: "测试成员", role, active: true }, session: "fixture-session" });
        if (path === "/api/team/points") return reply({ account: { balance: 500 }, events: [] });
        if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/resources", "/api/team/audio-point-rates"].includes(path)) return reply([]);
        if (path === "/api/team/point-rates") return reply([{ modelKey: "fixture::video", resolution: "720p", pointsPerSecond: 12, allowPortrait: true }]);
        if (path === "/api/team/image-point-rates") return reply([{ modelKey: "fixture::image", size: "1024x1024", quality: "standard", pointsPerImage: 8 }]);
        if (path === "/api/team/generation/capabilities") return capabilities ? reply({ batch: true }) : route.fulfill({ status: 404, json: { code: 404, msg: "not found" } });
        if (path === "/api/team/canvases") return reply([canvas]);
        if (path === "/api/team/canvases/batch-canvas/revision") return reply({ revision: canvas.revision });
        if (path === "/api/team/canvases/batch-canvas") {
            if (staleCanvas) { const previous = staleCanvas; staleCanvas = undefined; return reply(previous); }
            return reply(canvas);
        }
        if (path === "/api/team/generation/quote") return reply({ canvasId: canvas.id, nodeId: "image-a", canvasRevision: canvas.revision, configRevision, pricing: { kind: "image", rateRevision, points: 8, size: "1024x1024", quality: "standard" } });
        if (path === "/api/team/generation/batch/quote") {
            const body = request.postDataJSON();
            quotes.push(body);
            const items = body.items.map(item => ({ count: item.count, quote: { nodeId: item.nodeId, canvasRevision: canvas.revision, configRevision: item.nodeId === "image-a" ? configRevision : configRevision + 1, pricing: { kind: item.nodeId === "image-a" ? "image" : "video", rateRevision: item.nodeId === "image-a" ? rateRevision : rateRevision + 1, points: item.nodeId === "image-a" ? 8 : 12 } } }));
            return reply({ canvasId: canvas.id, canvasRevision: canvas.revision, totalTasks: body.items.reduce((sum, item) => sum + item.count, 0), totalPoints: body.items.reduce((sum, item) => sum + item.count * (item.nodeId === "image-a" ? 8 : 12), 0) + (wrongTotal ? 1 : 0), items: malformedQuote ? items.slice(0, -1) : items });
        }
        if (path === "/api/team/generation/batch/submit" || path === "/api/team/generation/submit") {
            const body = request.postDataJSON(), batch = path.includes("/batch/");
            const items = batch ? body.items : [{ ...body, count: 1 }];
            submits.push(body);
            const failure = failures.shift();
            if (failure === "timeout") return; // Leave unanswered until the client's request timeout.
            if (failure === "network") return route.abort("failed"); // No admission took place.
            if (failure === "malformed") return reply({ charge: { points: 8 }, charges: [], points: 8, replayed: true });
            if (failure || rejectReplay) {
                rejectReplay = false;
                const status = failure || 400;
                return route.fulfill({ status, json: { code: status, msg: "fixture rejection", reason: "fixture_unknown" } });
            }
            // Match the real receipt-first contract: a stale request still replays an admitted operation.
            if (operations.has(body.operationId)) {
                assert.deepEqual(body, submits.find(item => item.operationId === body.operationId));
                return reply({ ...operations.get(body.operationId), replayed: true });
            }
            if (body.canvasRevision !== canvas.revision || items.some(item => item.configRevision !== (item.nodeId === "image-a" ? configRevision : configRevision + 1) || item.rateRevision !== (item.nodeId === "image-a" ? rateRevision : rateRevision + 1))) {
                return route.fulfill({ status: 409, json: { code: 409, msg: "fixture changed", reason: "team_generation_changed" } });
            }
            const added = [], charges = [];
            for (const item of items) {
                const source = canvas.nodes.find(node => node.id === item.nodeId);
                for (let index = 0; index < item.count; index++) {
                    const nodeId = index ? `${item.nodeId}-copy-${index}` : item.nodeId;
                    const taskId = `task-${nodeId}`;
                    const charge = { id: `charge-${nodeId}`, canvasId: canvas.id, nodeId, taskId, memberId: "batch-member", status: item.nodeId === "video-b" ? "refunded" : "reserved", points: item.nodeId === "image-a" ? 8 : 12 };
                    charges.push(charge);
                    added.push({ ...source, id: nodeId, title: index ? `${source.title} · ${index + 1}` : source.title, metadata: { ...source.metadata, taskId } });
                    statuses.set(taskId, item.nodeId === "video-b"
                        ? { charge, taskStatus: "failed", progress: 0, outcome: { phase: "failed", regenerate: "blocked" } }
                        : index ? { charge, taskStatus: "succeeded", progress: 100, outcome: { phase: "retrievable", reason: "delivery_pending" } }
                            : { charge, taskStatus: "running", progress: 35, outcome: { phase: "running" } });
                }
            }
            const ids = new Set(items.map(item => item.nodeId));
            if (lagCanvas) staleCanvas = canvas;
            canvas = { ...canvas, revision: canvas.revision + 1, nodes: [...canvas.nodes.filter(node => !ids.has(node.id)), ...added] };
            const result = batch ? { charges, points: charges.reduce((sum, charge) => sum + charge.points, 0), replayed: false } : { charge: charges[0], replayed: false };
            operations.set(body.operationId, result);
            if (drop) { drop = false; return route.abort("failed"); }
            return reply(result);
        }
        if (path.startsWith("/api/team/generation/task/")) return reply(statuses.get(decodeURIComponent(path.split("/").at(-1))));
        return route.fulfill({ status: 404, json: { code: 404, msg: "unknown fixture endpoint" } });
    };
    return {
        api, calls, quotes, submits, operations,
        rejectNextReplay: () => { rejectReplay = true; }, breakQuote: () => { malformedQuote = true; }, breakTotal: () => { wrongTotal = true; },
        failNextSubmit: failure => failures.push(failure),
        advanceRevisions: () => {
            configRevision += 10; rateRevision += 10;
            canvas = { ...canvas, revision: canvas.revision + 1, nodes: canvas.nodes.map(node => node.id === "image-a" ? { ...node, metadata: { ...node.metadata, prompt: "远端修订" } } : node) };
        },
    };
}

async function openPage(data, viewport = { width: 1280, height: 900 }, dark = false) {
    const page = await browser.newPage({ viewport });
    page.setDefaultTimeout(10000);
    const errors = [], blocked = [];
    page.on("pageerror", error => errors.push(error.message));
    if (dark) await page.addInitScript(() => document.addEventListener("readystatechange", () => document.documentElement?.classList.add("dark")));
    await page.route("**/*", async route => {
        const url = new URL(route.request().url());
        if (url.origin !== origin) { blocked.push(url.origin); return route.abort(); }
        if (url.pathname.startsWith("/api/")) return data.api(route);
        const pluginSource = url.pathname.startsWith("/@fs/") && decodeURIComponent(url.pathname).includes("/BeefTV/plugin-packages/") && url.pathname.endsWith(".js");
        if (route.request().method() === "GET" && (pluginSource || url.pathname === "/team.html" || /^\/(?:src|node_modules|@id|@vite|@react-refresh|test)\//.test(url.pathname) || url.pathname === "/@react-refresh" || url.pathname === "/favicon.ico")) return route.continue();
        blocked.push(url.pathname); return route.abort();
    });
    const login = async () => {
        await page.evaluate(async () => {
            const { configureApiRuntime } = await import("/src/services/api/request.ts");
            configureApiRuntime("/api"); // Keep every API call under the isolated route mock.
        });
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill("batch-team");
        await page.getByLabel("成员账号").fill("fixture");
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        await page.getByRole("listitem").filter({ hasText: "测试批量画布" }).getByRole("button", { name: "打开", exact: true }).click();
        await page.getByLabel("画布名称", { exact: true }).waitFor();
    };
    await page.goto(origin + "/team.html");
    try { await login(); }
    catch (cause) { console.error("浏览器初始化失败", { errors, blocked }); await page.close(); throw cause; }
    return { page, login, errors, blocked };
}

browserTest("旧服务隐藏批量入口并保留单次报价", { timeout: 60000 }, async () => {
    const data = fixture({ capabilities: false });
    const { page, errors, blocked } = await openPage(data);
    try {
        assert.ok(data.calls.includes("GET /api/team/generation/capabilities"));
        assert.equal(await page.getByRole("button", { name: "生成所选节点" }).count(), 0);
        assert.equal(await page.getByRole("button", { name: "生成多个结果" }).count(), 0);
        const image = page.locator(".team-member-node").filter({ has: page.getByLabel("图片提示词 image-a") });
        await image.getByRole("button", { name: "查看积分并生成" }).click();
        await page.getByRole("dialog").getByText(/预留 8 积分/).waitFor();
        await page.getByRole("dialog").getByRole("button", { name: "取消" }).click();
        assert.equal(data.submits.length, 0);
        assert.deepEqual(errors, []);
        assert.deepEqual(blocked, []);
    } finally { await page.close(); }
});

browserTest("多选和单节点数量按整批报价，24 个结果为上限", { timeout: 60000 }, async () => {
    const data = fixture();
    const { page, errors, blocked } = await openPage(data, { width: 390, height: 844 }, true);
    try {
        assert.equal(await page.evaluate(() => document.documentElement.classList.contains("dark")), true);
        await page.getByRole("button", { name: "生成所选节点" }).waitFor();
        await page.getByLabel("选择节点 image-a").check();
        await page.getByLabel("选择节点 video-b").check();
        await page.getByRole("button", { name: "生成所选节点" }).click();
        let dialog = page.getByRole("dialog");
        await dialog.getByLabel("生成数量 image-a").fill("24");
        await dialog.getByLabel("生成数量 image-a").blur();
        await dialog.getByText("结果总数不能超过 24 个。").waitFor();
        assert.equal(await dialog.getByRole("button", { name: "查看总积分" }).isDisabled(), true);
        await dialog.getByLabel("生成数量 image-a").fill("2");
        await dialog.getByLabel("生成数量 image-a").blur();
        await dialog.getByRole("button", { name: "查看总积分" }).click();
        await dialog.getByText("共 3 个结果，将预留 28 积分。").waitFor();
        assert.deepEqual(data.quotes[0], { canvasId: "batch-canvas", items: [{ nodeId: "image-a", count: 2 }, { nodeId: "video-b", count: 1 }] });
        assert.equal(await dialog.getByText(/人民币|元|美元|成本/).count(), 0);
        await dialog.getByRole("button", { name: "取消" }).click();
        const image = page.locator(".team-member-node").filter({ has: page.getByLabel("图片提示词 image-a") });
        await image.getByRole("button", { name: "生成多个结果" }).click();
        dialog = page.getByRole("dialog");
        await dialog.getByLabel("生成数量 image-a").fill("24");
        await dialog.getByLabel("生成数量 image-a").blur();
        await dialog.getByRole("button", { name: "查看总积分" }).click();
        await dialog.getByText("共 24 个结果，将预留 192 积分。").waitFor();
        await dialog.getByRole("button", { name: "取消" }).click();
        await page.getByLabel("选择节点 text-c").check();
        await page.getByRole("button", { name: "生成所选节点" }).click();
        await page.getByText("请选择最多 24 个尚未生成的图片、视频或配音节点。").waitFor();
        assert.equal(data.quotes.length, 2);
        assert.equal(data.submits.length, 0);
        assert.deepEqual(errors, []);
        assert.deepEqual(blocked, []);
    } finally { await page.close(); }
});

browserTest("回执丢失后跨刷新保留操作，核对始终重放相同编号并展示各任务 outcome", { timeout: 90000 }, async () => {
    const data = fixture({ loseReceipt: true });
    const { page, login, errors, blocked } = await openPage(data);
    try {
        await page.getByRole("button", { name: "生成所选节点" }).waitFor();
        await page.getByLabel("选择节点 image-a").check();
        await page.getByLabel("选择节点 video-b").check();
        await page.getByRole("button", { name: "生成所选节点" }).click();
        const dialog = page.getByRole("dialog");
        await dialog.getByLabel("生成数量 image-a").fill("2");
        await dialog.getByLabel("生成数量 image-a").blur();
        await dialog.getByRole("button", { name: "查看总积分" }).click();
        await dialog.getByText("共 3 个结果，将预留 28 积分。").waitFor();
        await dialog.getByRole("button", { name: "确认生成" }).click();
        await page.getByText(/上次生成结果待确认（28 积分）/).waitFor();
        assert.equal(data.submits.length, 1);
        assert.ok(data.submits[0].operationId);
        assert.deepEqual(data.submits[0].items, [
            { nodeId: "image-a", count: 2, configRevision: 5, rateRevision: 7 },
            { nodeId: "video-b", count: 1, configRevision: 6, rateRevision: 8 },
        ]);
        await page.reload();
        await login();
        await page.getByText(/上次生成结果待确认（28 积分）/).waitFor();
        data.rejectNextReplay();
        await page.getByRole("button", { name: "核对生成" }).click();
        await page.getByText(/生成结果尚未确认/).waitFor();
        assert.equal(await page.getByRole("button", { name: "核对生成" }).count(), 1);
        await page.getByRole("button", { name: "核对生成" }).click();
        await page.getByText("生成任务已提交，共 28 积分；请查看各任务状态。").waitFor();
        assert.equal(data.submits.length, 3);
        assert.deepEqual(data.submits[1], data.submits[0]);
        assert.deepEqual(data.submits[2], data.submits[0]);
        assert.equal(data.operations.size, 1);
        await page.getByText(/生成中 · 35% · 积分已预留/).waitFor();
        await page.getByText(/生成结果尚未取回，可继续取回原结果/).waitFor();
        await page.getByText(/生成未完成 · 积分已退还/).waitFor();
        assert.deepEqual(errors, []);
        assert.deepEqual(blocked, []);
    } finally { await page.close(); }
});

browserTest("报价不完整时不允许确认", { timeout: 60000 }, async () => {
    const data = fixture();
    data.breakQuote();
    const { page, errors, blocked } = await openPage(data);
    try {
        const image = page.locator(".team-member-node").filter({ has: page.getByLabel("图片提示词 image-a") });
        await image.getByRole("button", { name: "生成多个结果" }).click();
        const dialog = page.getByRole("dialog");
        await dialog.getByRole("button", { name: "查看总积分" }).click();
        await dialog.getByText("批量报价不完整或画布已变化，请重新报价。").waitFor();
        assert.equal(await dialog.getByRole("button", { name: "确认生成" }).count(), 0);
        assert.equal(data.submits.length, 0);
        assert.deepEqual(errors, []);
        assert.deepEqual(blocked, []);
    } finally { await page.close(); }
});

browserTest("总积分与各结果报价不一致时不允许确认", { timeout: 60000 }, async () => {
    const data = fixture();
    data.breakTotal();
    const { page, errors, blocked } = await openPage(data);
    try {
        const image = page.locator(".team-member-node").filter({ has: page.getByLabel("图片提示词 image-a") });
        await image.getByRole("button", { name: "生成多个结果" }).click();
        const dialog = page.getByRole("dialog");
        await dialog.getByRole("button", { name: "查看总积分" }).click();
        await dialog.getByText("批量报价不完整或画布已变化，请重新报价。").waitFor();
        assert.equal(await dialog.getByRole("button", { name: "确认生成" }).count(), 0);
        assert.equal(data.submits.length, 0);
        assert.deepEqual(errors, []);
        assert.deepEqual(blocked, []);
    } finally { await page.close(); }
});

browserTest("回执已到但画布尚未同步时保留原操作", { timeout: 60000 }, async () => {
    const data = fixture({ lagCanvas: true });
    const { page, errors, blocked } = await openPage(data);
    try {
        const image = page.locator(".team-member-node").filter({ has: page.getByLabel("图片提示词 image-a") });
        await image.getByRole("button", { name: "生成多个结果" }).click();
        const dialog = page.getByRole("dialog");
        await dialog.getByRole("button", { name: "查看总积分" }).click();
        await dialog.getByText("共 1 个结果，将预留 8 积分。").waitFor();
        await dialog.getByRole("button", { name: "确认生成" }).click();
        await page.getByText(/上次生成结果待确认（8 积分）/).waitFor();
        assert.equal(data.submits.length, 1);
        await page.getByRole("button", { name: "核对生成" }).click();
        await page.getByText("生成任务已提交，共 8 积分；请查看各任务状态。").waitFor();
        assert.deepEqual(data.submits[1], data.submits[0]);
        assert.equal(data.operations.size, 1);
        assert.deepEqual(errors, []);
        assert.deepEqual(blocked, []);
    } finally { await page.close(); }
});

async function confirmGeneration(page, mode) {
    const image = page.locator(".team-member-node").filter({ has: page.getByLabel("图片提示词 image-a") });
    await image.getByRole("button", { name: mode === "batch" ? "生成多个结果" : "查看积分并生成" }).click();
    const dialog = page.getByRole("dialog");
    if (mode === "batch") {
        await dialog.getByRole("button", { name: "查看总积分" }).click();
        await dialog.getByText("共 1 个结果，将预留 8 积分。").waitFor();
    } else await dialog.getByText(/预留 8 积分/).waitFor();
    await dialog.getByRole("button", { name: "确认生成" }).click();
}

async function storedIntent(page) {
    return page.evaluate(async () => {
        const { localForageInstance, APP_STATE_STORE_NAME } = await import("/src/lib/localforage-storage.ts");
        return localForageInstance(APP_STATE_STORE_NAME).getItem("team-generation-intent:batch-team:batch-member:batch-canvas");
    });
}

async function waitForReconcile(page) {
    await page.getByRole("button", { name: "核对生成" }).waitFor();
    await page.waitForFunction(() => [...document.querySelectorAll("button")].some(button => button.textContent === "核对生成" && !button.disabled));
}

for (const mode of ["single", "batch"]) {
    browserTest(`${mode} 未送达后版本变化：核对 changed 刷新旧画布并允许重新报价`, { timeout: 60000 }, async () => {
        const data = fixture();
        data.failNextSubmit("network");
        const { page, login, errors, blocked } = await openPage(data);
        try {
            await confirmGeneration(page, mode);
            await waitForReconcile(page);
            const original = await storedIntent(page);
            assert.deepEqual(original.request, data.submits[0]);
            assert.equal(data.operations.size, 0);
            data.advanceRevisions();
            await page.reload(); await login();
            await waitForReconcile(page);
            await page.getByRole("button", { name: "核对生成" }).click();
            await page.getByText("原生成操作未受理，画布已刷新；请核对画布后重新报价。", { exact: true }).waitFor();
            assert.equal(await storedIntent(page), null);
            assert.equal(await page.getByRole("button", { name: "核对生成" }).count(), 0);
            assert.equal(await page.getByLabel("图片提示词 image-a").inputValue(), "远端修订");
            assert.equal(await page.getByLabel("图片提示词 image-a").isDisabled(), false);
            assert.deepEqual(data.submits[1], original.request);
            await confirmGeneration(page, mode);
            await page.getByText(mode === "batch" ? "生成任务已提交，共 8 积分；请查看各任务状态。" : "生成任务已提交，预留 8 积分。", { exact: true }).waitFor();
            const next = data.submits[2], item = mode === "batch" ? next.items[0] : next;
            assert.notEqual(next.operationId, original.request.operationId);
            assert.equal(next.canvasRevision, 4); assert.equal(item.configRevision, 15); assert.equal(item.rateRevision, 17);
            assert.equal(data.operations.size, 1);
            assert.deepEqual(errors, []); assert.deepEqual(blocked, []);
        } finally { await page.close(); }
    });

    browserTest(`${mode} 已受理丢回执：版本变化仍重放原结果而非 changed`, { timeout: 60000 }, async () => {
        const data = fixture({ loseReceipt: true });
        const { page, login, errors, blocked } = await openPage(data);
        try {
            await confirmGeneration(page, mode); await waitForReconcile(page);
            const original = await storedIntent(page);
            data.advanceRevisions();
            await page.reload(); await login(); await waitForReconcile(page);
            await page.getByRole("button", { name: "核对生成" }).click();
            await page.getByText(mode === "batch" ? "生成任务已提交，共 8 积分；请查看各任务状态。" : "生成任务已提交，预留 8 积分。", { exact: true }).waitFor();
            assert.deepEqual(data.submits[1], original.request);
            assert.equal(data.operations.size, 1); assert.equal(await storedIntent(page), null);
            assert.equal(await page.getByLabel("图片提示词 image-a").inputValue(), "远端修订");
            assert.deepEqual(errors, []); assert.deepEqual(blocked, []);
        } finally { await page.close(); }
    });

    browserTest(`${mode} 首次明确 400 解锁，重放 400 和其他未知结果保留原操作`, { timeout: 90000 }, async () => {
        const data = fixture();
        data.failNextSubmit(400);
        const { page, login, errors, blocked } = await openPage(data);
        try {
            await confirmGeneration(page, mode);
            await page.getByText("fixture rejection", { exact: true }).waitFor();
            assert.equal(await storedIntent(page), null);
            assert.equal(await page.getByLabel("图片提示词 image-a").isDisabled(), false);
            data.failNextSubmit("network");
            await confirmGeneration(page, mode); await waitForReconcile(page);
            const original = await storedIntent(page);
            assert.notEqual(original.request.operationId, data.submits[0].operationId);
            for (const failure of [400, 409, 403, "malformed", "timeout", 401]) {
                data.failNextSubmit(failure);
                await page.getByRole("button", { name: "核对生成" }).click();
                if (failure === 401) {
                    await page.getByLabel("团队编号").waitFor();
                    await page.reload(); await login();
                }
                await waitForReconcile(page);
                assert.deepEqual(await storedIntent(page), original);
                assert.deepEqual(data.submits.at(-1), original.request);
                assert.equal(await page.getByLabel("图片提示词 image-a").isEditable(), false);
                assert.equal(await page.getByRole("button", { name: "添加生成图片节点", exact: true }).isDisabled(), true);
                assert.equal(data.operations.size, 0);
            }
            assert.deepEqual(errors, []); assert.deepEqual(blocked, []);
        } finally { await page.close(); }
    });

    browserTest(`${mode} 明确 changed 但删除本地意图失败仍锁定，重试后解锁`, { timeout: 60000 }, async () => {
        const data = fixture();
        data.failNextSubmit("network");
        const { page, errors, blocked } = await openPage(data);
        try {
            await confirmGeneration(page, mode); await waitForReconcile(page);
            const original = await storedIntent(page);
            data.advanceRevisions();
            await page.evaluate(() => {
                const remove = IDBObjectStore.prototype.delete;
                IDBObjectStore.prototype.delete = function (key) {
                    if (typeof key === "string" && key.startsWith("team-generation-intent:")) throw new Error("fixture deletion failure");
                    return remove.call(this, key);
                };
                window.restoreIntentDelete = () => { IDBObjectStore.prototype.delete = remove; };
            });
            await page.getByRole("button", { name: "核对生成" }).click();
            await page.getByText(/生成操作记录尚未清理或画布刷新失败/).waitFor();
            await waitForReconcile(page);
            assert.deepEqual(await storedIntent(page), original);
            assert.equal(await page.getByLabel("图片提示词 image-a").isEditable(), false);
            await page.evaluate(() => window.restoreIntentDelete());
            await page.getByRole("button", { name: "核对生成" }).click();
            await page.getByText("原生成操作未受理，画布已刷新；请核对画布后重新报价。", { exact: true }).waitFor();
            assert.equal(await storedIntent(page), null);
            assert.equal(await page.getByLabel("图片提示词 image-a").isDisabled(), false);
            assert.deepEqual(data.submits[1], original.request); assert.deepEqual(data.submits[2], original.request);
            assert.equal(data.operations.size, 0);
            assert.deepEqual(errors, []); assert.deepEqual(blocked, []);
        } finally { await page.close(); }
    });
}

browserTest("本地操作记录写入失败时不会提交", { timeout: 60000 }, async () => {
    const data = fixture();
    const { page, errors, blocked } = await openPage(data);
    try {
        const image = page.locator(".team-member-node").filter({ has: page.getByLabel("图片提示词 image-a") });
        await image.getByRole("button", { name: "生成多个结果" }).click();
        const dialog = page.getByRole("dialog");
        await dialog.getByRole("button", { name: "查看总积分" }).click();
        await dialog.getByText("共 1 个结果，将预留 8 积分。").waitFor();
        await page.evaluate(() => {
            const put = IDBObjectStore.prototype.put;
            IDBObjectStore.prototype.put = function (value, key) {
                if (typeof key === "string" && key.startsWith("team-generation-intent:")) throw new Error("fixture storage failure");
                return put.call(this, value, key);
            };
        });
        await dialog.getByRole("button", { name: "确认生成" }).click();
        await dialog.getByText("无法保存生成操作记录，未提交生成。请检查本地存储。").waitFor();
        assert.equal(data.submits.length, 0);
        assert.deepEqual(errors, []);
        assert.deepEqual(blocked, []);
    } finally { await page.close(); }
});
