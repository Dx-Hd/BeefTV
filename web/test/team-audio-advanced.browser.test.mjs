import { after, before, test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.TEAM_AUDIO_VITE_URL;
const referenceAudio = Buffer.from("UklGRiQAAABXQVZFZm10IBAAAAABAAEAQB8AAEAfAAABAAgAZGF0YQAAAAA=", "base64");
let browser;

before(async () => { if (origin) browser = await chromium.launch({ headless: true }); });
after(async () => { await browser?.close(); });

function createFixture({ capabilities = "advanced", withImage = false } = {}) {
    let canvas = {
        id: "audio-canvas", title: "高级配音测试画布", revision: 1, connections: [],
        nodes: [
            { id: "audio-output", type: "audio", title: "测试配音", position: { x: 60, y: 60 }, width: 260, height: 160,
                metadata: { status: "idle", model: "beeftv::speech", prompt: "测试配音", composerContent: "测试配音", audioVoice: "alloy", audioFormat: "mp3", audioSpeed: "1", audioPitch: "0", audioVolume: "1" } },
            { id: "audio-reference", type: "audio", title: "参考人声", position: { x: 400, y: 60 }, width: 260, height: 160,
                metadata: { status: "success", storageKey: "resource:reference-audio" } },
        ],
    };
    if (withImage) canvas.nodes.push({ id: "image-output", type: "image", title: "测试图片", position: { x: 700, y: 60 }, width: 260, height: 160, metadata: { status: "idle", model: "fixture::image", prompt: "测试图片", size: "1024x1024", quality: "standard" } });
    const calls = [], saves = [], quotes = [], forbidden = [];
    const api = async route => {
        const request = route.request();
        const path = new URL(request.url()).pathname;
        calls.push(`${request.method()} ${path}`);
        const reply = data => route.fulfill({ status: 200, json: { code: 0, data, msg: "ok" } });
        const member = { id: "audio-member", teamId: "audio-team", login: "fixture", displayName: "测试成员", role: "editor", active: true };
        if (path === "/api/team/login") return reply({ member, session: "fixture-session" });
        if (path === "/api/team/me") return reply(member);
        if (path === "/api/team/points") return reply({ account: { balance: 1000 }, events: [] });
        if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/resources", "/api/team/point-rates"].includes(path)) return reply([]);
        if (path === "/api/team/image-point-rates") return reply(withImage ? [{ modelKey: "fixture::image", size: "1024x1024", quality: "standard", pointsPerImage: 8 }] : []);
        if (path === "/api/team/audio-point-rates") {
            const rate = { modelKey: "beeftv::speech", voice: "alloy", format: "mp3", pointsPerThousand: 1000 };
            if (capabilities === "advanced") rate.advancedRates = [{ audioSpeed: "1.2", audioPitch: "2", audioVolume: "0.8", referenceAudios: 1, pointsPerThousand: 2200 }];
            return reply([rate]);
        }
        if (path === "/api/team/generation/capabilities") {
            if (capabilities === "missing") return route.fulfill({ status: 404, json: { code: 404, msg: "fixture old service" } });
            return reply(capabilities === "advanced" ? { batch: true, advancedAudio: true, advancedImage: true } : { batch: true });
        }
        if (path === "/api/team/canvases") return reply([canvas]);
        if (path === "/api/team/canvases/audio-canvas/revision") return reply({ revision: canvas.revision });
        if (path === "/api/team/canvases/audio-canvas" && request.method() === "GET") return reply(canvas);
        if (path === "/api/team/canvases/audio-canvas" && request.method() === "PUT") {
            const body = request.postDataJSON();
            saves.push(body);
            if (body.revision !== canvas.revision) return route.fulfill({ status: 409, json: { code: 409, msg: "fixture revision conflict" } });
            canvas = { ...canvas, ...body.document, revision: canvas.revision + 1 };
            return reply({ document: canvas });
        }
        if (path === "/api/team/resources/reference-audio/file") return route.fulfill({ status: 200, contentType: "audio/wav", body: referenceAudio });
        if (path === "/api/team/generation/quote") {
            quotes.push(request.postDataJSON());
            return reply({
                canvasId: canvas.id, nodeId: "audio-output", canvasRevision: canvas.revision, configRevision: 4,
                referenceNodeIds: ["audio-reference"],
                pricing: { kind: "audio", modelKey: "beeftv::speech", rateRevision: 5, points: 7, textCharacters: 4, audioVoice: "alloy", audioFormat: "mp3", audioSpeed: "1.2", audioPitch: "2", audioVolume: "0.8", referenceAudios: 1 },
            });
        }
        if (path.includes("/generation/") && path.endsWith("/submit")) {
            forbidden.push(path);
            return route.fulfill({ status: 403, json: { code: 403, msg: "fixture prevents generation" } });
        }
        return route.fulfill({ status: 404, json: { code: 404, msg: "unknown fixture endpoint" } });
    };
    return { api, calls, saves, quotes, forbidden, currentCanvas: () => canvas };
}

async function openPage(fixture) {
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, serviceWorkers: "block" });
    const page = await context.newPage();
    page.setDefaultTimeout(10000);
    const errors = [], blocked = [];
    page.on("pageerror", error => errors.push(error.message));
    await page.route("**/*", async route => {
        const url = new URL(route.request().url());
        if (url.origin !== origin) { blocked.push(url.origin); return route.abort(); }
        if (url.pathname.startsWith("/api/")) return fixture.api(route);
        const pluginSource = url.pathname.startsWith("/@fs/") && decodeURIComponent(url.pathname).includes("/BeefTV/plugin-packages/") && url.pathname.endsWith(".js");
        const viteDependencies = url.pathname.startsWith("/@fs/") && /\/vite\/deps\/[^/]+\.(?:js|css)$/.test(decodeURIComponent(url.pathname));
        if (route.request().method() === "GET" && (pluginSource || viteDependencies || url.pathname === "/team.html" || /^\/(?:src|node_modules|@id|@vite|test)\//.test(url.pathname) || url.pathname === "/@react-refresh" || url.pathname === "/favicon.ico")) return route.continue();
        blocked.push(url.pathname); return route.abort();
    });
    const editor = page.frameLocator('iframe[title="团队画布"]');
    const loginAndOpen = async () => {
        await page.evaluate(async document => {
            const { APP_STATE_STORE_NAME, localForageInstance } = await import("/src/lib/localforage-storage.ts");
            await localForageInstance(APP_STATE_STORE_NAME).setItem("team-canvas-draft:audio-team:audio-member:audio-canvas", document);
        }, fixture.currentCanvas());
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill("audio-team");
        await page.getByLabel("成员账号").fill("fixture");
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        await page.getByRole("listitem").filter({ hasText: "高级配音测试画布" }).getByRole("button", { name: "打开", exact: true }).click();
        await editor.getByLabel("配音文字 audio-output").waitFor();
    };
    try { await page.goto(origin + "/team.html"); await loginAndOpen(); }
    catch (cause) { console.error("测试页面初始化失败", { errors, blocked }); await context.close(); throw cause; }
    return { page, editor, context, errors, blocked, loginAndOpen };
}

function audioCard(page) {
    return page.locator(".team-member-node").filter({ has: page.getByLabel("配音文字 audio-output") });
}

async function setParameter(card, label, value) {
    const field = card.getByLabel(`${label} audio-output`);
    await field.fill(value);
    await field.blur();
}

async function saveCanvas(page) {
    await page.getByRole("button", { name: "保存画布", exact: true }).click();
    await page.getByText("画布已保存。", { exact: true }).waitFor();
    await page.getByText(/无未保存修改/).waitFor();
}

for (const capabilities of ["missing", "legacy"]) {
    test(`旧服务 ${capabilities} 不显示高级配音控件`, { skip: !origin, timeout: 60000 }, async () => {
        const fixture = createFixture({ capabilities });
        const { editor: page, context, errors, blocked } = await openPage(fixture);
        try {
            const card = audioCard(page);
            await card.getByText("0 个参考音频 · 1000 积分/千字符").waitFor();
            for (const label of ["语速", "音高", "音量", "配音参考音频"]) assert.equal(await card.getByLabel(`${label} audio-output`).count(), 0);
            assert.equal(await card.getByText("查看已配置的配音参数组合").count(), 0);
            await saveCanvas(page);
            assert.equal(await card.getByRole("button", { name: "查看积分并生成" }).isEnabled(), true);
            assert.equal(fixture.quotes.length, 0);
            assert.deepEqual(fixture.forbidden, []);
            assert.deepEqual(errors, []);
            assert.deepEqual(blocked, []);
        } finally { await context.close(); }
    });
}

for (const capabilities of ["missing", "legacy", "advanced"]) {
    test(`图片高级控件遵循服务能力 ${capabilities}`, { skip: !origin, timeout: 60000 }, async () => {
        const fixture = createFixture({ capabilities, withImage: true });
        const { editor: page, context, errors, blocked } = await openPage(fixture);
        try {
            const card = page.locator(".team-member-node").filter({ has: page.getByLabel("图片提示词 image-output") });
            await card.getByText("无参考图 · 8 积分/张输出").waitFor();
            if (capabilities === "advanced") {
                await card.getByLabel("图片蒙版 image-output").waitFor();
                assert.equal(await card.getByLabel("透明背景 image-output").count(), 1);
            } else {
                assert.equal(await card.getByLabel("图片蒙版 image-output").count(), 0);
                assert.equal(await card.getByLabel("透明背景 image-output").count(), 0);
            }
            await saveCanvas(page);
            assert.equal(await card.getByRole("button", { name: "查看积分并生成" }).isEnabled(), true);
            assert.deepEqual(errors, []);
            assert.deepEqual(blocked, []);
        } finally { await context.close(); }
    });
}

test("未配置的语速音高音量与参考音频组合保存后仍禁用生成", { skip: !origin, timeout: 60000 }, async () => {
    const fixture = createFixture();
    const { editor: page, context, errors, blocked } = await openPage(fixture);
    try {
        const card = audioCard(page);
        await card.getByLabel("语速 audio-output").waitFor();
        await setParameter(card, "语速", "1.2");
        await setParameter(card, "音高", "2");
        await setParameter(card, "音量", "0.8");
        await card.getByText("该配音参数与参考音频组合尚未配置积分，请联系管理员。").waitFor();
        await saveCanvas(page);
        assert.equal(await card.getByRole("button", { name: "查看积分并生成" }).isDisabled(), true);
        assert.equal(fixture.saves.length, 1);
        assert.equal(fixture.quotes.length, 0);
        assert.deepEqual(fixture.forbidden, []);
        assert.deepEqual(errors, []);
        assert.deepEqual(blocked, []);
    } finally { await context.close(); }
});

test("已配置组合可保存并重载，确认弹窗仅展示积分与配音参数", { skip: !origin, timeout: 90000 }, async () => {
    const fixture = createFixture();
    const { page: teamPage, editor: page, context, errors, blocked, loginAndOpen } = await openPage(fixture);
    try {
        let card = audioCard(page);
        await card.getByLabel("语速 audio-output").waitFor();
        await setParameter(card, "语速", "1.2");
        await setParameter(card, "音高", "2");
        await setParameter(card, "音量", "0.8");
        await card.getByLabel("配音参考音频 audio-output").click();
        await page.locator(".ant-select-dropdown:visible").getByText("参考人声", { exact: true }).click();
        await card.getByLabel("配音参考音频 audio-output").press("Escape");
        await card.getByText("1 个参考音频 · 2200 积分/千字符", { exact: true }).waitFor();
        await saveCanvas(page);
        assert.equal(fixture.saves.length, 1);
        const saved = fixture.saves[0];
        assert.equal(saved.revision, 1);
        const output = saved.document.nodes.find(node => node.id === "audio-output");
        assert.equal(output.metadata.audioSpeed, "1.2");
        assert.equal(output.metadata.audioPitch, "2");
        assert.equal(output.metadata.audioVolume, "0.8");
        assert.ok(saved.document.connections.some(edge => edge.fromNodeId === "audio-reference" && edge.toNodeId === "audio-output"));
        assert.equal(fixture.currentCanvas().revision, 2);

        await teamPage.reload();
        await loginAndOpen();
        card = audioCard(page);
        assert.equal(Number(await card.getByLabel("语速 audio-output").inputValue()), 1.2);
        assert.equal(Number(await card.getByLabel("音高 audio-output").inputValue()), 2);
        assert.equal(Number(await card.getByLabel("音量 audio-output").inputValue()), 0.8);
        await card.locator(".ant-select-selection-item").getByText("参考人声", { exact: true }).waitFor();
        await card.getByText("1 个参考音频 · 2200 积分/千字符", { exact: true }).waitFor();
        await saveCanvas(page);
        await card.getByRole("button", { name: "查看积分并生成" }).click();
        const dialog = page.getByRole("dialog");
        await dialog.getByText(/预留 7 积分/).waitFor();
        const confirmation = await dialog.innerText();
        for (const value of ["语速 1.2", "音高 2", "音量 0.8", "1 个参考音频", "参考人声", "alloy", "mp3"]) assert.ok(confirmation.includes(value), `确认弹窗缺少 ${value}`);
        assert.doesNotMatch(confirmation, /人民币|美元|[¥￥$€]|成本|费用|余额|元/);
        assert.deepEqual(fixture.quotes, [{ canvasId: "audio-canvas", nodeId: "audio-output" }]);
        await dialog.getByRole("button", { name: "取消" }).click();
        assert.deepEqual(fixture.forbidden, []);
        assert.deepEqual(errors, []);
        assert.deepEqual(blocked, []);
    } finally { await context.close(); }
});
