import { after, before, test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.TEAM_VIDEO_VITE_URL;
const browserTest = origin ? test : test.skip;
const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=", "base64");
const wav = Buffer.from("UklGRiQAAABXQVZFZm10IBAAAAABAAEAQB8AAEAfAAABAAgAZGF0YQAAAAA=", "base64");
let browser;

before(async () => { if (origin) browser = await chromium.launch({ headless: true }); });
after(async () => { await browser?.close(); });

function fixture(audio, { soundRate = true, withReferences = true } = {}) {
    const videoMetadata = { status: "idle", model: "fixture::video", prompt: "测试视频", composerContent: "测试视频", size: "16:9", seconds: "6", vquality: "720p", generateAudio: audio };
    let canvas = {
        id: "boolean-audio-canvas", title: "声音状态测试画布", revision: 1,
        nodes: [
            { id: "output", type: "video", title: "待生成视频", position: { x: 60, y: 60 }, width: 260, height: 160, metadata: { ...videoMetadata } },
            { id: "completed", type: "video", title: "已完成视频", position: { x: 400, y: 60 }, width: 260, height: 160, metadata: { ...videoMetadata, taskId: "fixture-task" } },
            { id: "image-ref", type: "image", title: "参考图片", position: { x: 740, y: 60 }, width: 260, height: 160, metadata: { status: "success", storageKey: "resource:fixture-image" } },
            { id: "video-ref", type: "video", title: "参考视频", position: { x: 1080, y: 60 }, width: 260, height: 160, metadata: { status: "success", storageKey: "resource:fixture-video" } },
            { id: "audio-ref", type: "audio", title: "参考音频", position: { x: 1420, y: 60 }, width: 260, height: 160, metadata: { status: "success", storageKey: "resource:fixture-audio" } },
        ],
        connections: withReferences ? ["output", "completed"].flatMap(toNodeId => ["image-ref", "video-ref", "audio-ref"].map(fromNodeId => ({ id: `${fromNodeId}-${toNodeId}`, fromNodeId, toNodeId }))) : [],
    };
    const saves = [], unexpected = [];
    const api = async route => {
        const request = route.request(), path = new URL(request.url()).pathname;
        const reply = data => route.fulfill({ status: 200, json: { code: 0, data, msg: "ok" } });
        if (path === "/api/team/login" && request.method() === "POST") return reply({ member: { id: "fixture-member", teamId: "fixture-team", login: "fixture", displayName: "测试成员", role: "editor", active: true }, session: "fixture-session" });
        if (path === "/api/team/points") return reply({ account: { balance: 1000 }, events: [] });
        if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/resources", "/api/team/image-point-rates", "/api/team/audio-point-rates"].includes(path)) return reply([]);
        if (path === "/api/team/point-rates") return reply([{
            modelKey: "fixture::video", resolution: "720p", pointsPerSecond: 3,
            allowPortrait: true, allowGenerateAudio: soundRate, allowImageReferences: true, allowVideoReferences: true, allowAudioReferences: true,
            referenceRates: [
                { referenceImages: 1, referenceVideos: 1, referenceAudios: 1, generateAudio: false, pointsPerSecond: 11 },
                ...(soundRate ? [{ referenceImages: 1, referenceVideos: 1, referenceAudios: 1, generateAudio: true, pointsPerSecond: 29 }] : []),
            ],
        }]);
        if (path === "/api/team/generation/capabilities") return reply({ batch: false });
        if (path === "/api/team/generation/task/fixture-task" && request.method() === "GET") return reply({ taskStatus: "succeeded", progress: 100, charge: { memberId: "fixture-member", status: "settled" }, outcome: { phase: "ready" } });
        if (path === "/api/team/canvases") return reply([canvas]);
        if (path === "/api/team/canvases/boolean-audio-canvas/revision") return reply({ revision: canvas.revision });
        if (path === "/api/team/canvases/boolean-audio-canvas" && request.method() === "GET") return reply(canvas);
        if (path === "/api/team/canvases/boolean-audio-canvas" && request.method() === "PUT") {
            const body = request.postDataJSON();
            assert.equal(body.revision, canvas.revision);
            saves.push(body);
            canvas = { ...canvas, ...body.document, revision: canvas.revision + 1 };
            return reply({ document: canvas });
        }
        if (path === "/api/team/resources/fixture-image/file") return route.fulfill({ status: 200, contentType: "image/png", body: png });
        if (path === "/api/team/resources/fixture-video/file") return route.fulfill({ status: 200, contentType: "video/mp4", body: Buffer.alloc(0) });
        if (path === "/api/team/resources/fixture-audio/file") return route.fulfill({ status: 200, contentType: "audio/wav", body: wav });
        unexpected.push(`${request.method()} ${path}`);
        return route.fulfill({ status: 403, json: { code: 403, msg: "fixture forbids this endpoint" } });
    };
    return { api, saves, unexpected };
}

async function openFixture(data) {
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, serviceWorkers: "block" });
    const errors = [], blocked = [];
    await context.route("**/*", async route => {
        const request = route.request(), url = new URL(request.url());
        if (url.origin !== origin) { blocked.push(url.origin); return route.abort(); }
        if (url.pathname.startsWith("/api/")) return data.api(route);
        const pluginSource = url.pathname.startsWith("/@fs/") && decodeURIComponent(url.pathname).includes("/BeefTV/plugin-packages/") && url.pathname.endsWith(".js");
        if (request.method() === "GET" && (pluginSource || url.pathname === "/team.html" || /^\/(?:src|node_modules|@id|@vite|test)\//.test(url.pathname) || url.pathname === "/@react-refresh" || url.pathname === "/favicon.ico")) return route.continue();
        blocked.push(url.pathname); return route.abort();
    });
    const page = await context.newPage();
    page.setDefaultTimeout(10000);
    page.on("pageerror", error => errors.push(error.message));
    const loginAndOpen = async () => {
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill("fixture-team");
        await page.getByLabel("成员账号").fill("fixture");
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        await page.getByRole("listitem").filter({ hasText: "声音状态测试画布" }).getByRole("button", { name: "打开", exact: true }).click();
        await page.getByLabel("视频声音 output").waitFor();
    };
    try { await page.goto(origin + "/team.html"); await loginAndOpen(); }
    catch (error) { console.error({ errors, blocked, unexpected: data.unexpected }); await context.close(); throw error; }
    return { context, page, errors, blocked, loginAndOpen };
}

function cardFor(page, nodeId) {
    return page.locator(".team-member-node").filter({ has: page.getByLabel(`视频声音 ${nodeId}`) });
}

async function assertSound(card, enabled) {
    const sound = card.getByLabel(/^视频声音 /).locator("..");
    assert.equal(await sound.innerText(), enabled ? "生成声音" : "无声音");
    await card.getByText(`1 张参考图 · 1 个参考视频 · 1 个参考音频 · ${enabled ? "生成声音 · 29" : "无声音 · 11"} 积分/秒`, { exact: true }).waitFor();
}

async function save(page) {
    await page.getByRole("button", { name: "保存画布", exact: true }).click();
    await page.getByText(/无未保存修改/).waitFor();
}

for (const [name, value, enabled] of [["布尔 true", true, true], ["布尔 false", false, false], ["字符串 true", "true", true], ["字符串 false", "false", false]]) {
    browserTest(`${name} 显示混合参考定价并在两种复制、保存和重载后保持声音状态`, { timeout: 90000 }, async () => {
        const data = fixture(value);
        const { context, page, errors, blocked, loginAndOpen } = await openFixture(data);
        try {
            await assertSound(cardFor(page, "output"), enabled);
            await page.getByRole("button", { name: "复制视频配置", exact: true }).click();
            await page.getByLabel("选择节点 output").check();
            await page.getByRole("button", { name: "复制所选节点", exact: true }).click();
            await save(page);
            assert.equal(data.saves.length, 1);
            const saved = data.saves[0].document;
            const original = saved.nodes.find(node => node.id === "output");
            const configCopy = saved.nodes.find(node => node.title === "已完成视频 副本");
            const selectedCopy = saved.nodes.find(node => node.title === "待生成视频 副本");
            assert.ok(configCopy && selectedCopy);
            assert.equal(original.metadata.generateAudio, value);
            assert.equal(selectedCopy.metadata.generateAudio, value);
            assert.equal(configCopy.metadata.generateAudio, enabled ? "true" : "false");
            for (const node of [original, configCopy, selectedCopy]) {
                assert.deepEqual(saved.connections.filter(edge => edge.toNodeId === node.id).map(edge => edge.fromNodeId).sort(), ["audio-ref", "image-ref", "video-ref"]);
                await assertSound(cardFor(page, node.id), enabled);
            }
            await page.reload();
            await loginAndOpen();
            for (const node of [original, configCopy, selectedCopy]) await assertSound(cardFor(page, node.id), enabled);
            assert.deepEqual(data.unexpected, []);
            assert.deepEqual(errors, []);
            assert.deepEqual(blocked, []);
        } finally { await context.close(); }
    });
}

browserTest("切换声音后按新状态展示混合参考价格并保存重载", { timeout: 90000 }, async () => {
    const data = fixture(true);
    const { context, page, errors, blocked, loginAndOpen } = await openFixture(data);
    try {
        for (const enabled of [false, true]) {
            const card = cardFor(page, "output");
            await card.getByLabel("视频声音 output").click();
            await page.locator(".ant-select-dropdown:visible").getByText(enabled ? "生成声音" : "无声音", { exact: true }).click();
            await assertSound(card, enabled);
            await save(page);
            assert.equal(data.saves.at(-1).document.nodes.find(node => node.id === "output").metadata.generateAudio, String(enabled));
            await page.reload();
            await loginAndOpen();
            await assertSound(cardFor(page, "output"), enabled);
        }
        assert.equal(data.saves.length, 2);
        assert.deepEqual(data.unexpected, []);
        assert.deepEqual(errors, []);
        assert.deepEqual(blocked, []);
    } finally { await context.close(); }
});

for (const withReferences of [true, false]) {
    browserTest(`布尔 true 在${withReferences ? "混合参考" : "无参考"}且无有声定价时提示并禁用生成`, { timeout: 60000 }, async () => {
        const data = fixture(true, { soundRate: false, withReferences });
        const { context, page, errors, blocked } = await openFixture(data);
        try {
            const card = cardFor(page, "output");
            const sound = card.getByLabel("视频声音 output").locator("..");
            assert.equal(await sound.innerText(), "生成声音");
            await card.getByText(withReferences ? "该模型尚未配置当前声音与参考素材组合的积分，请联系管理员。" : "该模型尚未配置有声视频积分，请联系管理员。", { exact: true }).waitFor();
            assert.equal(await card.getByRole("button", { name: "查看积分并生成" }).isDisabled(), true);
            assert.equal(await card.getByText(/无声音 · 11 积分\/秒/).count(), 0);
            assert.deepEqual(data.unexpected, []);
            assert.deepEqual(errors, []);
            assert.deepEqual(blocked, []);
        } finally { await context.close(); }
    });
}
