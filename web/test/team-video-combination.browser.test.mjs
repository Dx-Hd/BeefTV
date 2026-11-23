import { after, before, test } from "node:test";
import assert from "node:assert/strict";
import { chromium, expect } from "playwright/test";

const origin = process.env.POINT_RATES_VITE_URL;
const browserTest = origin ? test : test.skip;
const canvasId = "video-combination-canvas";
const outputId = "video-output";
const modelKey = "fixture::combination-video";
const title = "合成视频组合测试画布";
const costFields = { apiCostMicros: 876543210987, apiCostMicrosPerSecond: 765432109876 };
const costText = /API\s*成本|人民币|美元|[¥￥$€]|apiCost|876543210987|765432109876/;
const kinds = [
    { type: "image", label: "参考图片", title: "合成参考图", count: "referenceImages", summary: "张参考图" },
    { type: "video", label: "参考视频", title: "合成参考视频", count: "referenceVideos", summary: "个参考视频" },
    { type: "audio", label: "参考音频", title: "合成参考音频", count: "referenceAudios", summary: "个参考音频" },
];
const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8/5+hHgAHggJ/PzWvWQAAAABJRU5ErkJggg==", "base64");
const wav = Buffer.alloc(364);
wav.write("RIFF"); wav.writeUInt32LE(wav.length - 8, 4); wav.write("WAVEfmt ", 8);
wav.writeUInt32LE(16, 16); wav.writeUInt16LE(1, 20); wav.writeUInt16LE(1, 22);
wav.writeUInt32LE(8000, 24); wav.writeUInt32LE(16000, 28); wav.writeUInt16LE(2, 32);
wav.writeUInt16LE(16, 34); wav.write("data", 36); wav.writeUInt32LE(320, 40);
let browser, webm;

before(async () => {
    if (!origin) return;
    browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ serviceWorkers: "block" });
    try {
        await context.route("**/*", route => route.abort("blockedbyclient"));
        const page = await context.newPage();
        webm = Buffer.from(await page.evaluate(async () => {
            const canvas = document.createElement("canvas");
            canvas.width = 16; canvas.height = 16;
            canvas.getContext("2d").fillRect(0, 0, 16, 16);
            const stream = canvas.captureStream(10);
            try {
                const recorder = new MediaRecorder(stream, { mimeType: "video/webm;codecs=vp8" });
                const chunks = [];
                recorder.ondataavailable = event => chunks.push(event.data);
                const stopped = new Promise((resolve, reject) => {
                    recorder.onstop = resolve; recorder.onerror = reject;
                });
                recorder.start();
                await new Promise(resolve => setTimeout(resolve, 160));
                recorder.stop(); await stopped;
                return [...new Uint8Array(await new Blob(chunks).arrayBuffer())];
            } finally { stream.getTracks().forEach(track => track.stop()); }
        }));
        assert.ok(webm.length > 0, "synthetic reference video must contain bytes");
    } finally { await context.close(); }
});
after(async () => { await browser?.close(); });

function createFixture({ legacy = false, capabilitiesMissing = false, sound = true, baseSound = true, legacyReferences = true } = {}) {
    const rate = {
        modelKey, resolution: "720p", pointsPerSecond: 9, allowPortrait: true,
        allowGenerateAudio: baseSound, allowImageReferences: legacyReferences, allowVideoReferences: legacyReferences,
        allowAudioReferences: legacyReferences, ...costFields,
        ...(legacy ? {} : { referenceRates: [{
            referenceImages: 1, referenceVideos: 1, referenceAudios: 1,
            generateAudio: sound, pointsPerSecond: sound ? 23 : 17, ...costFields,
        }] }),
    };
    let canvas = {
        id: canvasId, title, revision: 1,
        nodes: [{ id: outputId, type: "video", title: "合成生成目标", position: { x: 40, y: 40 }, width: 260, height: 160,
            metadata: { status: "idle", model: modelKey, prompt: "合成色块移动", composerContent: "合成色块移动", vquality: "720p", seconds: "5", size: "16:9", generateAudio: String(sound) } },
        ...kinds.flatMap((kind, index) => [1, 2].map(number => ({
            id: `${kind.type}-${number}`, type: kind.type, title: `${kind.title}${number}`,
            position: { x: 400 + index * 320, y: 40 + (number - 1) * 280 }, width: 260, height: 160,
            metadata: { status: "success", storageKey: `resource:${kind.type}-${number}` },
        })))],
        connections: kinds.map(kind => ({ id: `edge-${kind.type}`, fromNodeId: `${kind.type}-1`, toNodeId: outputId })),
    };
    const calls = [], saves = [], quotes = [], submissions = [], rejected = [], unexpected = [];
    let lastQuote, charge;
    const selection = () => {
        const output = canvas.nodes.find(node => node.id === outputId);
        const ids = new Set(canvas.connections.filter(edge => edge.toNodeId === outputId).map(edge => edge.fromNodeId));
        return {
            ...Object.fromEntries(kinds.map(kind => [kind.count, canvas.nodes.filter(node => ids.has(node.id) && node.type === kind.type).length])),
            generateAudio: output.metadata.generateAudio === "true",
        };
    };
    const api = async route => {
        const request = route.request();
        const path = new URL(request.url()).pathname;
        const method = request.method();
        calls.push(`${method} ${path}`);
        const reply = data => route.fulfill({ status: 200, json: { code: 0, data, msg: "ok" } });
        const fail = (status, reason, msg) => route.fulfill({ status, json: { code: status, data: null, reason, msg } });
        if (path === "/api/team/login" && method === "POST") {
            assert.deepEqual(request.postDataJSON(), { teamId: "fixture-video-team", login: "fixture", password: "fixture-password" });
            return reply({ member: { id: "fixture-video-member", teamId: "fixture-video-team", login: "fixture", displayName: "合成测试成员", role: "editor", active: true }, session: "synthetic-video-session" });
        }
        if (request.headers().authorization !== "Bearer synthetic-video-session") {
            unexpected.push(`${method} ${path}: missing fixture session`);
            return fail(401, "fixture_session_required", "仅限合成测试会话");
        }
        if (method === "GET") {
            if (path === "/api/team/points") return reply({ account: { balance: 1000 }, events: [], ...costFields });
            if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/resources", "/api/team/image-point-rates", "/api/team/audio-point-rates"].includes(path)) return reply([]);
            if (path === "/api/team/point-rates") return reply([rate]);
            if (path === "/api/team/generation/capabilities") return capabilitiesMissing
                ? fail(404, "fixture_legacy_capabilities", "旧服务无能力接口") : reply({ batch: false });
            if (path === "/api/team/canvases") return reply([{ id: canvasId, title, revision: canvas.revision }]);
            if (path === `/api/team/canvases/${canvasId}`) return reply(canvas);
            if (path === `/api/team/canvases/${canvasId}/revision`) return reply({ revision: canvas.revision });
            if (/^\/api\/team\/resources\/(image|video|audio)-[12]\/file$/.test(path)) {
                const kind = path.split("/")[4].split("-")[0];
                return route.fulfill({ status: 200, contentType: { image: "image/png", video: "video/webm", audio: "audio/wav" }[kind], body: { image: png, video: webm, audio: wav }[kind] });
            }
            if (charge && path === `/api/team/generation/task/${charge.taskId}`) return reply({ charge, taskStatus: "queued", progress: 0 });
        }
        if (path === `/api/team/canvases/${canvasId}` && method === "PUT") {
            const body = request.postDataJSON();
            saves.push(structuredClone(body));
            if (body.revision !== canvas.revision) return fail(409, "fixture_revision_conflict", "合成画布版本冲突");
            canvas = { ...structuredClone(body.document), id: canvasId, revision: canvas.revision + 1 };
            return reply({ document: canvas });
        }
        if (path === "/api/team/generation/quote" && method === "POST") {
            const body = request.postDataJSON();
            quotes.push(structuredClone(body));
            assert.deepEqual(body, { canvasId, nodeId: outputId });
            const selected = selection();
            const hasReferences = kinds.some(kind => selected[kind.count] > 0);
            const combination = rate.referenceRates?.find(item => kinds.every(kind => item[kind.count] === selected[kind.count]) && item.generateAudio === selected.generateAudio);
            const samePriceReferences = !selected.generateAudio && (!selected.referenceImages || rate.allowImageReferences) && (!selected.referenceVideos || rate.allowVideoReferences) && (!selected.referenceAudios || rate.allowAudioReferences);
            if (hasReferences && !combination && !samePriceReferences || !hasReferences && selected.generateAudio && !rate.allowGenerateAudio) {
                rejected.push(selected);
                return fail(400, "fixture_unpriced_combination", "该合成组合没有积分报价");
            }
            const pointsPerSecond = combination?.pointsPerSecond ?? rate.pointsPerSecond;
            lastQuote = {
                canvasId, nodeId: outputId, canvasRevision: canvas.revision, configRevision: 4,
                referenceNodeIds: canvas.connections.filter(edge => edge.toNodeId === outputId).map(edge => edge.fromNodeId),
                pricing: { kind: "video", modelKey, rateRevision: 7, resolution: "720p", aspectRatio: "16:9",
                    durationMs: 5000, ...selected, pointsPerSecond, points: pointsPerSecond * 5, ...costFields },
            };
            return reply(lastQuote);
        }
        if (path === "/api/team/generation/submit" && method === "POST") {
            const body = request.postDataJSON();
            submissions.push(structuredClone(body));
            if (!lastQuote || body.canvasRevision !== canvas.revision) return fail(409, "team_generation_changed", "合成报价已失效");
            assert.deepEqual(body, { operationId: body.operationId, canvasId, nodeId: outputId, canvasRevision: lastQuote.canvasRevision, configRevision: 4, rateRevision: 7 });
            assert.match(body.operationId, /^[0-9a-f-]{36}$/i);
            charge = { id: "synthetic-charge", taskId: "synthetic-task", memberId: "fixture-video-member", canvasId, nodeId: outputId, status: "reserved", points: lastQuote.pricing.points, ...costFields };
            canvas = { ...canvas, revision: canvas.revision + 1, nodes: canvas.nodes.map(node => node.id === outputId ? { ...node, metadata: { ...node.metadata, taskId: charge.taskId, status: "pending" } } : node) };
            return reply({ charge, replayed: false });
        }
        unexpected.push(`${method} ${path}`);
        return route.abort("blockedbyclient");
    };
    return { api, calls, saves, quotes, submissions, rejected, unexpected, selection, canvas: () => canvas };
}

async function openPage(t, fixture) {
    const context = await browser.newContext({ viewport: { width: 1440, height: 1000 }, serviceWorkers: "block", reducedMotion: "reduce" });
    const blocked = [], errors = [];
    const page = await context.newPage();
    page.setDefaultTimeout(10000);
    page.on("pageerror", error => errors.push(error.message));
    await context.route("**/*", async route => {
        const request = route.request();
        const url = new URL(request.url());
        if (url.origin !== origin) { blocked.push(`${request.method()} ${url.href}`); return route.abort("blockedbyclient"); }
        if (url.pathname === "/api" || url.pathname.startsWith("/api/")) return fixture.api(route);
        const path = decodeURIComponent(url.pathname).replaceAll("\\", "/");
        const staticPath = ["/team.html", "/@react-refresh", "/favicon.ico"].includes(path)
            || /^\/(src|node_modules|@id|@vite|test)\//.test(path)
            || path.startsWith("/@fs/") && path.includes("/BeefTV/plugin-packages/") && path.endsWith(".js");
        if (request.method() === "GET" && staticPath) return route.continue();
        blocked.push(`${request.method()} ${url.href}`);
        return route.abort("blockedbyclient");
    });
    await context.routeWebSocket("**/*", socket => {
        const url = new URL(socket.url());
        if (url.protocol === "ws:" && url.host === new URL(origin).host && url.pathname === "/") socket.connectToServer();
        else { blocked.push(`WebSocket ${url.href}`); socket.close(); }
    });
    t.after(async () => {
        try {
            if (!page.isClosed()) await assertNoCosts(page);
        } finally {
            await context.close();
            assert.deepEqual(fixture.unexpected, [], "all APIs must be handled by the fixture");
            assert.deepEqual(blocked, [], "no external or non-static request may pass through");
            assert.deepEqual(errors, [], "no uncaught browser errors");
        }
    });
    await page.goto(`${origin}/team.html`);
    await assertNoCosts(page);
    await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
    await page.getByLabel("团队编号", { exact: true }).fill("fixture-video-team");
    await page.getByLabel("成员账号", { exact: true }).fill("fixture");
    await page.getByLabel("密码", { exact: true }).fill("fixture-password");
    await page.getByRole("button", { name: /^登\s*录$/ }).click();
    await page.getByRole("listitem").filter({ hasText: title }).waitFor();
    await assertNoCosts(page);
    const loaded = Promise.all(["point-rates", "generation/capabilities"].map(endpoint => page.waitForResponse(response => response.url() === `${origin}/api/team/${endpoint}`)));
    await page.getByRole("listitem").filter({ hasText: title }).getByRole("button", { name: "打开", exact: true }).click();
    await loaded;
    await page.getByLabel(`视频声音 ${outputId}`, { exact: true }).waitFor();
    await page.getByText(/无未保存修改/).waitFor();
    return page;
}

function outputCard(page) {
    return page.locator("article.team-member-node").filter({ has: page.getByLabel(`视频提示词 ${outputId}`, { exact: true }) });
}

async function assertNoCosts(page) {
    assert.doesNotMatch(await page.locator("body").innerText(), costText, "member UI must show credits, never API costs");
}

async function choose(page, label, option) {
    const control = page.getByRole("combobox", { name: `${label} ${outputId}`, exact: true });
    await control.click();
    const listId = await control.getAttribute("aria-controls");
    assert.ok(listId, "AntD select must identify its own option list");
    const dropdown = page.locator(".ant-select-dropdown:visible").filter({ has: page.locator(`[id="${listId}"]`) });
    await dropdown.locator(".ant-select-item-option-content").getByText(option, { exact: true }).click();
    await page.keyboard.press("Escape");
}

async function saveCanvas(page, fixture) {
    const before = fixture.saves.length;
    const button = page.getByRole("button", { name: "保存画布", exact: true });
    await expect(button).toBeEnabled();
    await button.click();
    await page.getByText("画布已保存。", { exact: true }).waitFor();
    await page.getByText(/无未保存修改/).waitFor();
    assert.equal(fixture.saves.length, before + 1);
    await assertNoCosts(page);
}

async function confirmGeneration(page, fixture, points, { sound, mixed }) {
    const card = outputCard(page);
    await expect(card.getByRole("button", { name: "查看积分并生成", exact: true })).toBeEnabled();
    await card.getByRole("button", { name: "查看积分并生成", exact: true }).click();
    const dialog = page.getByRole("dialog");
    await expect(dialog).toContainText(`预留 ${points} 积分`);
    await expect(dialog).toContainText("5 秒，720p，16:9");
    await expect(dialog).toContainText(sound ? "生成声音" : "无声音");
    for (const kind of kinds) {
        if (mixed) await expect(dialog).toContainText(`1 ${kind.summary}`);
        else assert.doesNotMatch(await dialog.innerText(), /参考图|参考视频|参考音频/);
    }
    await assertNoCosts(page);
    assert.deepEqual(fixture.quotes, [{ canvasId, nodeId: outputId }]);
    assert.equal(fixture.submissions.length, 0, "opening the quote must not submit a task");
    await dialog.getByRole("button", { name: "确认生成", exact: true }).click();
    await page.getByText(`生成任务已提交，预留 ${points} 积分。`, { exact: true }).waitFor();
    assert.equal(fixture.submissions.length, 1);
    assert.deepEqual(fixture.rejected, []);
    assert.equal(fixture.submissions[0].canvasRevision, fixture.canvas().revision - 1);
    await assertNoCosts(page);
}

for (const capabilitiesMissing of [true, false]) {
    browserTest(`旧服务无组合价（能力接口${capabilitiesMissing ? "缺失" : "存在"}）：有声混合参考被禁用，普通视频仍可生成`, { timeout: 90000 }, async t => {
        const fixture = createFixture({ legacy: true, capabilitiesMissing });
        const page = await openPage(t, fixture);
        const card = outputCard(page);
        await expect(card.getByText("该模型尚未配置当前声音与参考素材组合的积分，请联系管理员。", { exact: true })).toBeVisible();
        await expect(card.getByRole("button", { name: "查看积分并生成", exact: true })).toBeDisabled();
        assert.equal(await page.getByRole("dialog").count(), 0);
        assert.equal(fixture.quotes.length, 0);
        assert.equal(fixture.submissions.length, 0);
        for (const kind of kinds) await choose(page, kind.label, `${kind.title}1`);
        await choose(page, "视频声音", "无声音");
        await saveCanvas(page, fixture);
        assert.deepEqual(fixture.selection(), { referenceImages: 0, referenceVideos: 0, referenceAudios: 0, generateAudio: false });
        await confirmGeneration(page, fixture, 45, { sound: false, mixed: false });
    });
}

for (const sound of [true, false]) {
    browserTest(`新服务精确匹配三类参考与${sound ? "有声" : "无声"}：展示组合积分并仅在确认后提交`, { timeout: 90000 }, async t => {
        const fixture = createFixture({ sound, baseSound: false });
        const page = await openPage(t, fixture);
        const price = sound ? 23 : 17;
        await expect(outputCard(page).getByText(`1 张参考图 · 1 个参考视频 · 1 个参考音频 · ${sound ? "生成声音" : "无声音"} · ${price} 积分/秒`, { exact: true })).toBeVisible();
        // With base sound disabled, only the configured combination authorizes sound.
        if (sound) {
            await choose(page, "视频声音", "无声音");
            await choose(page, "视频声音", "生成声音");
        }
        await confirmGeneration(page, fixture, price * 5, { sound, mixed: true });
    });
}

const mutations = [
    ...kinds.flatMap(kind => [
        { name: `${kind.label}从 1 减为 0`, label: kind.label, option: `${kind.title}1`, change: { [kind.count]: 0 } },
        { name: `${kind.label}从 1 增为 2`, label: kind.label, option: `${kind.title}2`, change: { [kind.count]: 2 } },
    ]),
];

for (const mutation of mutations) {
    browserTest(`新服务未命中组合：${mutation.name}，保存后不能确认生成`, { timeout: 90000 }, async t => {
        const fixture = createFixture();
        const page = await openPage(t, fixture);
        const card = outputCard(page);
        const generate = card.getByRole("button", { name: "查看积分并生成", exact: true });
        await expect(card.getByText("1 张参考图 · 1 个参考视频 · 1 个参考音频 · 生成声音 · 23 积分/秒", { exact: true })).toBeVisible();
        await expect(generate).toBeEnabled();
        await choose(page, mutation.label, mutation.option);
        await expect(generate).toBeDisabled();
        await saveCanvas(page, fixture);
        assert.deepEqual(fixture.selection(), { referenceImages: 1, referenceVideos: 1, referenceAudios: 1, generateAudio: true, ...mutation.change });
        await expect(generate, `${mutation.name}: a saved, unpriced tuple must stay disabled`).toBeDisabled();
        assert.equal(await page.getByRole("dialog").count(), 0, "unpriced combinations must not reach confirmation");
        assert.deepEqual(fixture.quotes, [], "do not rely on backend rejection to hide an enabled UI");
        assert.deepEqual(fixture.submissions, []);
        assert.deepEqual(fixture.rejected, []);
        await choose(page, mutation.label, mutation.option === "无声音" ? "生成声音" : mutation.option);
        await saveCanvas(page, fixture);
        await expect(card.getByText("1 张参考图 · 1 个参考视频 · 1 个参考音频 · 生成声音 · 23 积分/秒", { exact: true })).toBeVisible();
        await expect(generate).toBeEnabled();
    });
}

browserTest("无声混合参考使用管理员确认的同价设置", { timeout: 90000 }, async t => {
    const fixture = createFixture();
    const page = await openPage(t, fixture);
    await choose(page, "视频声音", "无声音");
    await saveCanvas(page, fixture);
    assert.deepEqual(fixture.selection(), { referenceImages: 1, referenceVideos: 1, referenceAudios: 1, generateAudio: false });
    await confirmGeneration(page, fixture, 45, { sound: false, mixed: true });
});

browserTest("无声参考素材未确认同价时不允许生成", { timeout: 90000 }, async t => {
    const fixture = createFixture({ legacyReferences: false });
    const page = await openPage(t, fixture);
    await choose(page, "视频声音", "无声音");
    await saveCanvas(page, fixture);
    const card = outputCard(page);
    await expect(card.getByText("该模型尚未配置参考图视频积分，请联系管理员。", { exact: true })).toBeVisible();
    await expect(card.getByRole("button", { name: "查看积分并生成", exact: true })).toBeDisabled();
    assert.deepEqual(fixture.quotes, []);
    assert.deepEqual(fixture.submissions, []);
});
