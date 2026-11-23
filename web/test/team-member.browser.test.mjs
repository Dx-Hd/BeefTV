import { after, before, test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const viteOrigin = process.env.POINT_RATES_VITE_URL;
const smokeAdmin = process.env.TEAM_ASSET_SMOKE_ADMIN;
const smokeMember = process.env.TEAM_ASSET_SMOKE_MEMBER;
let browser;

function makeWav() {
    const wav = Buffer.alloc(44 + 16000);
    wav.write("RIFF", 0); wav.writeUInt32LE(wav.length - 8, 4); wav.write("WAVEfmt ", 8); wav.writeUInt32LE(16, 16); wav.writeUInt16LE(1, 20); wav.writeUInt16LE(1, 22); wav.writeUInt32LE(8000, 24); wav.writeUInt32LE(16000, 28); wav.writeUInt16LE(2, 32); wav.writeUInt16LE(16, 34); wav.write("data", 36); wav.writeUInt32LE(16000, 40);
    return wav;
}

async function makeVideo(page) {
    return Buffer.from(await page.evaluate(async () => {
        const canvas = document.createElement("canvas"); canvas.width = 64; canvas.height = 64;
        const context = canvas.getContext("2d");
        const stream = canvas.captureStream(10);
        const recorder = new MediaRecorder(stream, { mimeType: "video/webm" });
        const chunks = [];
        recorder.ondataavailable = event => chunks.push(event.data);
        const finished = new Promise(resolve => { recorder.onstop = resolve; });
        recorder.start();
        let frame = 0;
        const timer = setInterval(() => { context.fillStyle = frame++ % 2 ? "red" : "blue"; context.fillRect(0, 0, 64, 64); }, 100);
        await new Promise(resolve => setTimeout(resolve, 1200));
        clearInterval(timer); recorder.stop(); await finished;
        stream.getTracks().forEach(track => track.stop());
        return [...new Uint8Array(await new Blob(chunks, { type: "video/webm" }).arrayBuffer())];
    }));
}
before(async () => { if (viteOrigin) browser = await chromium.launch({ headless: true, args: ["--autoplay-policy=no-user-gesture-required"] }); });
after(async () => { await browser?.close(); });

test("独立团队页可以用滚轮到达视口外的内容并返回顶部", { skip: !viteOrigin }, async () => {
    const page = await browser.newPage({ viewport: { width: 390, height: 220 } });
    try {
        await page.route("**/api/team/account/me", route => route.fulfill({ status: 401, json: { code: 401, msg: "请登录" } }));
        await page.goto(`${viteOrigin}/team.html`);
        const lastAction = page.getByRole("button", { name: "直接用邀请码加入", exact: true });
        await lastAction.waitFor({ state: "attached" });
        const beyondViewport = () => lastAction.evaluate(button => button.getBoundingClientRect().bottom > window.innerHeight);
        assert.equal(await beyondViewport(), true);
        await page.mouse.move(32, 100);
        await page.mouse.wheel(0, 1200);
        await page.waitForFunction(() => {
            const main = document.querySelector("main");
            return main.scrollTop > 0 && main.scrollTop + main.clientHeight >= main.scrollHeight - 1;
        }, undefined, { timeout: 3000 });
        assert.equal(await beyondViewport(), false);
        await page.mouse.wheel(0, -1200);
        await page.waitForFunction(() => document.querySelector("main").scrollTop === 0, undefined, { timeout: 3000 });
        assert.equal(await beyondViewport(), true);
    } finally {
        await page.close();
    }
});

for (const [role, width] of [["editor", 1280], ["viewer", 375]]) {
    test(`团队成员操作 ${role}`, { skip: !viteOrigin, timeout: 30000 }, async () => {
        const page = await browser.newPage({ viewport: { width, height: 900 } });
        page.setDefaultTimeout(5000);
        const errors = [];
        let items = role === "viewer" ? [{ id: "view-asset", kind: "text", title: "只读素材", teamRevision: "r1", data: { content: "只读内容" } }] : [], files = [], loggedOut = false, remoteRevision = 2, remoteText = "团队文字", savedNodes, savedConnections;
        let conflictNextAssetEdit = false, dropNextAssetReceipt = false, timeoutNextAssetReceipt = false, dropNextUploadReceipt = false, failNextAssetsRead = false;
        const calls = [], uploadKeys = [];
        const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=", "base64");
        const wav = makeWav();
        const video = role === "editor" ? await makeVideo(page) : undefined;
        page.on("pageerror", error => errors.push(error.message));
        try {
            await page.route(`${viteOrigin}/api/**`, async route => {
                const request = route.request();
                const path = new URL(request.url()).pathname;
                calls.push(path);
                const response = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
                if (path === "/api/team/join" || path === "/api/team/login") {
                    await response({ member: { id: "member-test", teamId: "team-test", login: "fixture", displayName: "测试成员", role, active: true }, session: "fixture-session" });
                    return;
                }
                assert.equal(request.headers().authorization, "Bearer fixture-session");
                if (path === "/api/team/points") await response({ account: { teamId: "team-test", balance: 500 }, events: [] });
                else if (path === "/api/team/points/usage") await response([{ memberId: "member-test", limit: null, limitRevision: 0, settled: 195, reserved: 405, refunded: 0, settledCapped: false, reservedCapped: false, refundedCapped: false }]);
                else if (path === "/api/team/point-rates") await response([{ modelKey: "fixture::video", resolution: "720p", pointsPerSecond: 27, allowPortrait: true, allowGenerateAudio: true, allowImageReferences: true, allowVideoReferences: true, allowAudioReferences: true }, { modelKey: "fixture::video", resolution: "480p", pointsPerSecond: 13, allowPortrait: false, allowImageReferences: true, allowVideoReferences: true, allowAudioReferences: true }]);
                else if (path === "/api/team/image-point-rates") await response([{ modelKey: "fixture::image", size: "1024x1024", quality: "standard", pointsPerImage: 8 }]);
                else if (path === "/api/team/audio-point-rates") await response([{ modelKey: "fixture::speech", voice: "alloy", format: "wav", pointsPerThousand: 1000 }]);
                else if (path === "/api/team/generation/quote") {
                    const nodeId = request.postDataJSON().nodeId;
                    const kind = savedNodes?.find(node => node.id === nodeId)?.type;
                    const pricing = kind === "image" ? { rateRevision: 1, kind, size: "1024x1024", quality: "standard", points: 8 } : kind === "audio" ? { rateRevision: 1, kind, audioVoice: "alloy", audioFormat: "wav", textCharacters: 3, points: 3 } : { rateRevision: 1, kind: "video", points: 405, durationMs: 15000, resolution: "720p", aspectRatio: savedNodes?.find(node => node.id === nodeId)?.metadata?.size || "16:9" };
                    await response({ canvasId: "canvas-test", nodeId, canvasRevision: remoteRevision, configRevision: 1, pricing });
                }
                else if (path === "/api/team/projects") await response([{ id: "project-test", name: "团队项目", status: "active", revision: 2, canvasCount: 1 }]);
                else if (path === "/api/team/canvases") await response([{ id: "canvas-test", title: "团队画布", projectId: "project-test", revision: remoteRevision, nodes: savedNodes || [] }]);
                else if (path === "/api/team/canvases/canvas-test" && request.method() === "GET") await response({ id: "canvas-test", title: "团队画布", revision: remoteRevision, nodes: savedNodes || [{ id: "text-test", type: "text", title: "文字节点", position: { x: 80, y: 80 }, width: 320, height: 220, metadata: { content: remoteText } }], connections: savedConnections || [] });
                else if (path === "/api/team/canvases/canvas-test" && request.method() === "PUT") { const body = request.postDataJSON(); assert.equal(body.revision, remoteRevision); savedNodes = body.document.nodes; savedConnections = body.document.connections; remoteRevision++; await response({ document: { id: "canvas-test", title: body.document.title, revision: remoteRevision, nodes: savedNodes, connections: savedConnections } }); }
                else if (path === "/api/team/canvases/canvas-test/revision" && request.method() === "GET") await response({ revision: remoteRevision });
                else if (path === "/api/team/assets" && request.method() === "GET") {
                    if (failNextAssetsRead) { failNextAssetsRead = false; await route.fulfill({ status: 503, json: { code: 503, msg: "暂时不可用" } }); }
                    else await response(items);
                }
                else if (path === "/api/team/assets" && request.method() === "POST") { items.push({ ...request.postDataJSON().document, teamRevision: "r1" }); await response({ id: items.at(-1).id }); }
                else if (path.startsWith("/api/team/assets/") && request.method() === "GET") await response(items.find(item => item.id === decodeURIComponent(path.split("/").at(-1))));
                else if (path.startsWith("/api/team/assets/") && request.method() === "PATCH") {
                    const item = items.find(item => item.id === decodeURIComponent(path.split("/").at(-1)));
                    const edit = request.postDataJSON();
                    if (conflictNextAssetEdit) { conflictNextAssetEdit = false; item.title = "其他成员的名称"; item.teamRevision = "remote"; }
                    if (edit.revision !== item.teamRevision) { await route.fulfill({ status: 409, json: { code: 409, msg: "素材已被其他成员修改，请取消编辑并重新打开" } }); return; }
                    item.title = edit.title;
                    if (edit.content !== undefined) item.data.content = edit.content;
                    item.teamRevision += "x";
                    if (dropNextAssetReceipt) { dropNextAssetReceipt = false; await route.abort("failed"); return; }
                    if (timeoutNextAssetReceipt) { timeoutNextAssetReceipt = false; await route.fulfill({ status: 408, json: { code: 408, msg: "请求超时" } }); return; }
                    await response(item);
                }
                else if (path === "/api/team/resources" && request.method() === "GET") await response(files);
                else if (path === "/api/team/resources" && request.method() === "POST") {
                    const key = request.headers()["x-idempotency-key"];
                    assert.ok(key);
                    uploadKeys.push(key);
                    const item = files[0] || { id: "resource-test", kind: "image", mimeType: "image/png", size: png.length, width: 1, height: 1, durationMs: 0, createdAt: new Date().toISOString() };
                    if (!files.length) files.push(item);
                    if (dropNextUploadReceipt) { dropNextUploadReceipt = false; await route.abort("failed"); return; }
                    await response(item);
                } else if (path === "/api/team/resources/resource-test/file") await route.fulfill({ status: 200, contentType: "image/png", body: png });
                else if (path === "/api/team/resources/resource-video/file") await route.fulfill({ status: 200, contentType: "video/webm", body: video });
                else if (path === "/api/team/resources/resource-audio/file") await route.fulfill({ status: 200, contentType: "audio/wav", body: wav });
                else if (path === "/api/team/logout") { loggedOut = true; await response({ loggedOut: true }); }
                else await route.fulfill({ status: 404, json: { code: 404, msg: "unknown endpoint" } });
            });
            await page.goto(`${viteOrigin}/team.html`);
            if (role === "editor") {
                await page.getByRole("button", { name: "直接用邀请码加入", exact: true }).click();
                await page.getByLabel("邀请码").fill("fixture-invite");
                await page.getByLabel("显示名称").fill("测试成员");
            } else {
                await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
                await page.getByLabel("团队编号").fill("team-test");
            }
            await page.getByLabel("成员账号").fill("fixture");
            await page.getByLabel("密码").fill("fixture-password");
            await page.getByRole("button", { name: role === "editor" ? "加入团队" : /^登\s*录$/ }).click();
            await page.locator(".team-member-balance").filter({ hasText: "500" }).waitFor();
            await page.getByRole("listitem").getByText("团队画布", { exact: true }).waitFor();
            await page.getByText("我的生成：已结算 195 · 待结算 405 · 已退还 0 积分").waitFor();
            assert.doesNotMatch(await page.locator("body").innerText(), /[¥￥]|API 成本|0\.55/);
            if (role === "editor") {
                await page.getByLabel("选择文件").setInputFiles({ name: "fixture.png", mimeType: "image/png", buffer: png });
                dropNextUploadReceipt = true;
                await page.getByRole("button", { name: "上传文件" }).click();
                await page.getByText("文件上传结果未确认，请使用“核对并重试”继续原上传。").waitFor();
                await page.getByRole("button", { name: "核对并重试" }).click();
                await page.getByText(/文件已上传/).waitFor();
                assert.equal(uploadKeys.length, 2);
                assert.equal(uploadKeys[0], uploadKeys[1]);
                assert.equal(files.length, 1);
                await page.getByLabel("素材名称").fill("测试图片");
                await page.getByRole("button", { name: "保存为素材" }).click();
                await page.getByText("测试图片", { exact: true }).waitFor();
                await page.getByRole("button", { name: "查看" }).click();
                await page.getByAltText("团队文件预览").waitFor();
                assert.equal(items[0].data.storageKey, "resource:resource-test");
                await page.getByLabel("素材名称").fill("角色设定");
                await page.getByLabel("文字素材内容").fill("一位勇敢的角色");
                await page.getByRole("button", { name: "保存文字素材" }).click();
                await page.getByText("角色设定", { exact: true }).waitFor();
                await page.getByRole("listitem").filter({ hasText: "角色设定" }).getByRole("button", { name: "编辑素材" }).click();
                await page.getByLabel("素材新名称").fill("新的角色设定");
                await page.getByLabel("修改文字内容").fill("角色的新故事");
                dropNextAssetReceipt = true;
                await page.getByRole("button", { name: "保存修改" }).click();
                await page.getByText("新的角色设定", { exact: true }).waitFor();
                assert.equal(items.find(item => item.title === "新的角色设定").data.content, "角色的新故事");
                await page.getByRole("listitem").filter({ hasText: "新的角色设定" }).getByRole("button", { name: "编辑素材" }).click();
                await page.getByLabel("素材新名称").fill("超时后已保存");
                timeoutNextAssetReceipt = true;
                await page.getByRole("button", { name: "保存修改" }).click();
                await page.getByText("超时后已保存", { exact: true }).waitFor();
                await page.getByRole("listitem").filter({ hasText: "超时后已保存" }).getByRole("button", { name: "编辑素材" }).click();
                await page.getByLabel("素材新名称").fill("我的草稿");
                conflictNextAssetEdit = true;
                await page.getByRole("button", { name: "保存修改" }).click();
                await page.getByText("素材已被其他成员修改，请取消编辑并重新打开").waitFor();
                assert.equal(await page.getByLabel("素材新名称").inputValue(), "我的草稿");
                await page.getByRole("button", { name: "取消编辑" }).click();
                await page.getByRole("listitem").filter({ hasText: "其他成员的名称" }).getByRole("button", { name: "编辑素材" }).click();
                await page.getByLabel("素材新名称").fill("冲突后更新");
                await page.getByRole("button", { name: "保存修改" }).click();
                await page.getByText("冲突后更新", { exact: true }).waitFor();
                items.push({ id: "video-asset", kind: "video", title: "团队视频素材", teamRevision: "r1", data: { storageKey: "resource:resource-video", mimeType: "video/webm", width: 64, height: 64 } });
                items.push({ id: "audio-asset", kind: "audio", title: "团队音频素材", teamRevision: "r1", data: { storageKey: "resource:resource-audio", mimeType: "audio/wav" } });
                await page.getByRole("listitem").filter({ hasText: "团队画布" }).getByRole("button", { name: "打开" }).click();
                await page.getByLabel("选择团队文字").click();
                await page.getByTitle("冲突后更新", { exact: true }).last().click();
                await page.getByRole("button", { name: "添加文字素材" }).click();
                const inserted = page.locator(".team-member-node").nth(1);
                assert.equal(await inserted.locator('input[aria-label^="节点名称 "]').inputValue(), "冲突后更新");
                assert.equal(await inserted.locator('textarea[aria-label^="文字内容 "]').inputValue(), "角色的新故事");
                await inserted.locator('textarea[aria-label^="文字内容 "]').fill("画布中的独立内容");
                await page.getByLabel("选择团队文字").click();
                await page.getByTitle("冲突后更新", { exact: true }).last().click();
                items.push({ id: "new-asset", kind: "text", title: "其他成员新增", teamRevision: "r1", data: { content: "团队的新素材" } });
                failNextAssetsRead = true;
                await page.getByRole("button", { name: "刷新团队素材" }).click();
                await page.getByText("团队素材读取失败，请重试。").waitFor();
                assert.equal(await page.getByRole("button", { name: "添加文字素材" }).isEnabled(), true);
                assert.equal(await inserted.locator('textarea[aria-label^="文字内容 "]').inputValue(), "画布中的独立内容");
                const refreshedAssets = page.waitForResponse(response => new URL(response.url()).pathname === "/api/team/assets" && response.request().method() === "GET" && response.ok());
                await page.getByRole("button", { name: "刷新团队素材" }).click();
                await refreshedAssets;
                await page.getByText("团队素材读取失败，请重试。").waitFor({ state: "detached" });
                await page.getByLabel("选择团队文字").click();
                await page.getByTitle("其他成员新增", { exact: true }).last().click();
                await page.getByRole("button", { name: "添加文字素材" }).click();
                const added = page.locator(".team-member-node").filter({ has: page.locator('input[value="其他成员新增"]') });
                assert.equal(await added.locator('textarea[aria-label^="文字内容 "]').inputValue(), "团队的新素材");
                await page.getByLabel("选择团队音视频").click();
                await page.getByTitle("团队视频素材", { exact: true }).last().click();
                await page.getByRole("button", { name: "添加音视频节点" }).click();
                await page.getByLabel("选择团队音视频").click();
                await page.getByTitle("团队音频素材", { exact: true }).last().click();
                await page.getByRole("button", { name: "添加音视频节点" }).click();
                await page.getByRole("button", { name: "添加视频节点" }).click();
                await page.locator('textarea[aria-label^="视频提示词 "]').fill("使用参考素材生成场景");
                await page.locator('[aria-label^="画面比例 "]').click();
                await page.getByTitle("9:16 竖屏", { exact: true }).last().click();
                await page.locator('[aria-label^="模型和清晰度 "]').click();
                await page.getByTitle("fixture::video · 480p · 13 积分/秒", { exact: true }).last().click();
                await page.getByText("该画面比例尚未配置视频积分，请联系管理员。").waitFor();
                await page.getByRole("button", { name: "保存画布" }).click();
                await page.getByText("画布已保存。", { exact: true }).waitFor();
                assert.equal(await page.getByRole("button", { name: "查看积分并生成" }).isDisabled(), true);
                await page.locator('[aria-label^="模型和清晰度 "]').click();
                await page.getByTitle("fixture::video · 720p · 27 积分/秒", { exact: true }).last().click();
                await page.getByText("该画面比例尚未配置视频积分，请联系管理员。").waitFor({ state: "detached" });
                await page.locator('[aria-label^="参考视频 "]').click();
                await page.getByTitle("团队视频素材", { exact: true }).last().click();
                await page.locator('[aria-label^="参考音频 "]').click();
                await page.getByTitle("团队音频素材", { exact: true }).last().click();
                await page.locator('[aria-label^="视频声音 "]').click();
                await page.getByTitle("生成声音", { exact: true }).last().click();
                await page.getByText("该模型尚未配置当前声音与参考素材组合的积分，请联系管理员。").waitFor();
                await page.locator('[aria-label^="视频声音 "]').click();
                await page.getByTitle("无声音", { exact: true }).last().click();
                const board = page.getByRole("region", { name: "团队画布概览" });
                const videoPreview = board.getByLabel("团队视频", { exact: true });
                const audioPreview = board.getByLabel("团队音频", { exact: true });
                await videoPreview.waitFor(); await audioPreview.waitFor();
                await videoPreview.evaluate(async element => { await element.play(); });
                await audioPreview.evaluate(async element => { await element.play(); });
                await page.waitForFunction(() => [...document.querySelectorAll('.team-canvas-board-media video, .team-canvas-board-media audio')].every(element => element.currentTime > 0));
                await page.getByRole("button", { name: "保存画布" }).click();
                await page.getByText("画布已保存。").waitFor();
                assert.equal(savedConnections.length, 2);
                await page.getByRole("button", { name: "查看积分并生成" }).click();
                const confirmation = page.getByRole("dialog");
                await confirmation.getByText(/405 积分.*9:16.*1 个参考视频.*1 个参考音频/).waitFor();
                await confirmation.getByRole("button", { name: "取消" }).click();
                assert.equal(calls.includes("/api/team/generation/submit"), false);
                await page.getByLabel("选择团队图片").click();
                await page.getByTitle("测试图片", { exact: true }).last().click();
                await page.getByRole("button", { name: "添加图片节点" }).click();
                await page.getByRole("button", { name: "添加生成图片节点" }).click();
                const imageNode = page.locator(".team-member-node").filter({ has: page.locator('textarea[aria-label^="图片提示词 "]') });
                await imageNode.locator('textarea[aria-label^="图片提示词 "]').fill("图片场景");
                await imageNode.locator('[aria-label^="图片参考图 "]').click();
                await page.getByTitle("测试图片", { exact: true }).last().click();
                await page.getByText("该模型尚未配置当前参考图数量的生图积分，请联系管理员。").waitFor();
                await page.getByRole("button", { name: "保存画布" }).click();
                await page.getByText("画布已保存。", { exact: true }).waitFor();
                assert.equal(await imageNode.getByRole("button", { name: "查看积分并生成" }).isDisabled(), true);
                await imageNode.locator(".ant-select-clear").click();
                await page.getByRole("button", { name: "保存画布" }).click();
                await page.getByText("画布已保存。").waitFor();
                await page.locator(".team-member-node").filter({ has: page.locator('textarea[aria-label^="图片提示词 "]') }).getByRole("button", { name: "查看积分并生成" }).click();
                await page.getByRole("dialog").getByText(/预留 8 积分.*1024x1024.*standard/).waitFor();
                await page.getByRole("dialog").getByRole("button", { name: "取消" }).click();
                await page.getByRole("button", { name: "添加配音节点" }).click();
                await page.locator('textarea[aria-label^="配音文字 "]').fill("你好🙂");
                await page.getByRole("button", { name: "保存画布" }).click();
                await page.getByText("画布已保存。").waitFor();
                await page.locator(".team-member-node").filter({ has: page.locator('textarea[aria-label^="配音文字 "]') }).getByRole("button", { name: "查看积分并生成" }).click();
                await page.getByRole("dialog").getByText(/预留 3 积分.*3 字符.*alloy/).waitFor();
                await page.getByRole("dialog").getByRole("button", { name: "取消" }).click();
                assert.equal(calls.includes("/api/team/generation/submit"), false);
                assert.equal(items.find(item => item.title === "冲突后更新").data.content, "角色的新故事");
                await page.getByRole("button", { name: "返回团队" }).click();
                await page.getByRole("listitem").filter({ hasText: "团队画布" }).getByRole("button", { name: "打开" }).click();
                assert.equal(await page.locator(".team-member-node").nth(1).locator('textarea[aria-label^="文字内容 "]').inputValue(), "画布中的独立内容");
                assert.equal(savedNodes.find(node => node.type === "video").metadata.storageKey, "resource:resource-video");
                assert.equal(savedNodes.find(node => node.type === "audio").metadata.storageKey, "resource:resource-audio");
                await page.getByRole("button", { name: "返回团队" }).click();
            } else {
                assert.equal(await page.getByRole("button", { name: "编辑素材" }).count(), 0);
                assert.equal(await page.getByLabel("选择文件").count(), 0);
                assert.equal(await page.getByRole("button", { name: "保存文字素材" }).count(), 0);
                assert.equal(await page.getByRole("button", { name: "创建项目" }).count(), 0);
                assert.equal(await page.getByRole("button", { name: "删除画布" }).count(), 0);
                assert.equal(await page.getByLabel("团队画布所属项目").count(), 0);
                await page.getByRole("listitem").filter({ hasText: "团队画布" }).getByText("团队项目", { exact: true }).waitFor();
                await page.getByRole("listitem").filter({ hasText: "团队画布" }).getByRole("button", { name: "打开" }).click();
                const board = page.getByRole("region", { name: "团队画布概览" });
                const node = board.getByRole("button", { name: "画布节点 文字节点" });
                await node.waitFor();
                remoteRevision = 3; remoteText = "其他成员保存的内容";
                await page.getByText("已同步团队成员保存的更改。").waitFor();
                assert.equal(await page.locator('textarea[aria-label^="文字内容 "]').inputValue(), "其他成员保存的内容");
                await node.scrollIntoViewIfNeeded();
                const before = await node.evaluate(element => ({ left: element.parentElement.style.left, top: element.parentElement.style.top }));
                const box = await node.boundingBox();
                assert.ok(box);
                await page.mouse.move(box.x + 30, box.y + 15);
                await page.mouse.down();
                await page.mouse.move(box.x + 90, box.y + 45, { steps: 3 });
                await page.mouse.up();
                assert.deepEqual(await node.evaluate(element => ({ left: element.parentElement.style.left, top: element.parentElement.style.top })), before);
                await board.getByRole("button", { name: "放大团队画布" }).click();
                await board.getByText("96%").waitFor();
                assert.equal(await page.getByRole("button", { name: "保存画布" }).count(), 0);
                await page.getByRole("button", { name: "返回团队" }).click();
            }
            assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
            await page.getByRole("button", { name: "退出" }).click();
            await page.getByRole("button", { name: /^登\s*录$/ }).waitFor();
            assert.equal(loggedOut, true);
            assert.ok(calls.every(path => path.startsWith("/api/team/")));
            assert.deepEqual(errors, []);
        } finally { await page.close(); }
    });
}

test("团队生成状态区分取回、失败和积分结算", { skip: !viteOrigin, timeout: 45000 }, async () => {
    const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
    page.setDefaultTimeout(7000);
    const errors = [];
    page.on("pageerror", error => errors.push(error.message));
    const node = (id, type) => ({ id, type, title: id, position: { x: 0, y: 0 }, width: 320, height: 220, metadata: { taskId: `task-${id}`, model: `fixture::${type}`, prompt: "测试内容", composerContent: "测试内容" } });
    const nodes = [node("图片", "image"), node("视频", "video"), node("配音", "audio"), node("取消", "video")];
    const outcome = (phase, regenerate, reason) => ({ phase, regenerate, reason });
    const status = (id, taskStatus, chargeStatus, result, error) => ({ charge: { id: `charge-${id}`, memberId: "member-test", canvasId: "canvas-test", nodeId: id, taskId: `task-${id}`, status: chargeStatus, points: 8 }, taskStatus, progress: 32, outcome: result, ...(error ? { error } : {}) });
    const statuses = {
        图片: status("图片", "failed", "settled", outcome("retrievable", "blocked", "provider_result_pending"), "模型服务鉴权失败，请联系管理员。"),
        视频: status("视频", "succeeded", "settled", outcome("fetching", "blocked", "result_fetching")),
        配音: status("配音", "failed", "refunded", outcome("failed", "allowed", "task_failed"), "输入内容超出长度限制。"),
        取消: status("取消", "running", "reserved", outcome("running", "blocked", "task_running")),
    };
    let unavailable = false, unauthorized = false, submitted = false, recoveryCalls = 0, revision = 1;
    try {
        await page.route(`${viteOrigin}/api/**`, async route => {
            const request = route.request();
            const path = decodeURIComponent(new URL(request.url()).pathname);
            const response = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
            if (path === "/api/team/login") return response({ member: { id: "member-test", teamId: "team-test", login: "fixture", displayName: "测试成员", role: "editor", active: true }, session: "fixture-session" });
            if (path === "/api/team/points") return response({ account: { teamId: "team-test", balance: 500 }, events: [] });
            if (path === "/api/team/points/usage" || path === "/api/team/assets" || path === "/api/team/resources" || path.endsWith("point-rates")) return response([]);
            if (path === "/api/team/projects") return response([]);
            if (path === "/api/team/canvases") return response([{ id: "canvas-test", title: "状态画布", revision }]);
            if (path === "/api/team/canvases/canvas-test" && request.method() === "PUT") {
                const body = request.postDataJSON();
                assert.equal(body.revision, revision);
                nodes.splice(0, nodes.length, ...body.document.nodes);
                revision++;
                return response({ document: { id: "canvas-test", title: body.document.title, revision, nodes, connections: body.document.connections } });
            }
            if (path === "/api/team/canvases/canvas-test") return response({ id: "canvas-test", title: "状态画布", revision, nodes, connections: [] });
            if (path === "/api/team/canvases/canvas-test/revision") return response({ revision });
            if (path === "/api/team/generation/submit") { submitted = true; return response({}); }
            if (path === "/api/team/generation/task/task-视频/recover-delivery") {
                recoveryCalls++;
                statuses.视频 = status("视频", "succeeded", "settled", outcome("ready", "allowed", "result_ready"));
                return response(statuses.视频);
            }
            if (path === "/api/team/generation/task/task-取消/cancel") {
                statuses.取消 = status("取消", "cancelled", "settled", outcome("failed", "confirm", "task_failed"));
                return response(statuses.取消);
            }
            if (path.startsWith("/api/team/generation/task/")) {
                if (unauthorized) return route.fulfill({ status: 401, json: { code: 401, msg: "登录已失效" } });
                const id = path.split("task-").at(-1);
                if (id === "视频" && unavailable) return route.fulfill({ status: 503, json: { code: 503, msg: "暂时不可用" } });
                return response(statuses[id]);
            }
            return route.fulfill({ status: 404, json: { code: 404, msg: "unknown endpoint" } });
        });
        await page.goto(`${viteOrigin}/team.html`);
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill("team-test");
        await page.getByLabel("成员账号").fill("fixture");
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: "登录", exact: true }).click();
        await page.getByRole("listitem").filter({ hasText: "状态画布" }).getByRole("button", { name: "打开" }).click();
        const image = page.locator(".team-member-node").filter({ has: page.getByLabel("节点名称 图片") });
        const video = page.locator(".team-member-node").filter({ has: page.getByLabel("节点名称 视频") });
        const audio = page.locator(".team-member-node").filter({ has: page.getByLabel("节点名称 配音") });
        const cancelled = page.locator(".team-member-node").filter({ has: page.getByLabel("节点名称 取消") });
        await image.getByText(/生成结果尚未确认/).waitFor();
        await image.getByText(/模型服务鉴权失败/).waitFor();
        assert.equal(await image.getByRole("button", { name: "复制图片配置" }).count(), 0);
        assert.equal(await image.getByRole("button", { name: "删除节点" }).count(), 0);
        assert.equal(await image.getByLabel("节点名称 图片").isDisabled(), true);
        await video.getByText(/正在取回结果.*积分已结算/).waitFor();
        assert.equal(await video.getByRole("button", { name: "复制视频配置" }).count(), 0);
        assert.equal(await video.getByRole("button", { name: "删除节点" }).count(), 0);
        await audio.getByText(/生成未完成.*积分已退还/).waitFor();
        await audio.getByText(/输入内容超出长度限制/).waitFor();
        await audio.getByRole("button", { name: "复制配音配置" }).waitFor();
        await cancelled.getByRole("button", { name: "取消生成" }).click();
        await page.getByRole("dialog").getByRole("button", { name: "取消生成" }).click();
        await page.getByText("任务已取消，积分已结算。", { exact: true }).waitFor();
        statuses.图片 = status("图片", "failed", "settled", outcome("failed", "confirm", "result_unrecoverable"));
        statuses.视频 = status("视频", "succeeded", "settled", outcome("retrievable", "blocked", "delivery_pending"));
        await image.getByRole("button", { name: "复制图片配置" }).waitFor();
        await video.getByText(/生成结果尚未取回/).waitFor();
        await video.getByRole("button", { name: "继续取回" }).click();
        await page.getByRole("dialog").getByText("只尝试保存原任务已生成的结果，不会创建新的生成任务。").waitFor();
        await page.getByRole("dialog").getByRole("button", { name: "暂不取回" }).click();
        assert.equal(recoveryCalls, 0);
        await video.getByRole("button", { name: "继续取回" }).click();
        await page.getByRole("dialog").getByRole("button", { name: "继续取回" }).click();
        await page.getByText("原结果已保存，正在同步画布。", { exact: true }).waitFor();
        assert.equal(recoveryCalls, 1);
        await video.getByRole("button", { name: "复制视频配置" }).waitFor();
        await video.getByText(/结果已生成，正在同步画布/).waitFor();
        unavailable = true;
        await video.getByText("生成状态暂时无法确认，系统会继续查询。").waitFor();
        assert.equal(await video.getByRole("button", { name: "复制视频配置" }).count(), 0);
        unavailable = false;
        await video.getByRole("button", { name: "复制视频配置" }).waitFor();
        await audio.getByLabel("节点名称 配音").fill("已结束配音");
        await page.getByRole("button", { name: "保存画布" }).click();
        await page.getByText("画布已保存。", { exact: true }).waitFor();
        assert.equal(nodes.find(item => item.id === "配音").title, "已结束配音");
        await audio.getByRole("button", { name: "删除节点" }).click();
        await page.getByRole("dialog").getByRole("button", { name: "删除节点" }).click();
        await audio.waitFor({ state: "detached" });
        await page.getByRole("button", { name: "保存画布" }).click();
        await page.getByText("画布已保存。", { exact: true }).waitFor();
        assert.equal(nodes.some(item => item.id === "配音"), false);
        assert.equal(submitted, false);
        assert.doesNotMatch(await page.locator("body").innerText(), /[¥￥]|API 成本/);
        unauthorized = true;
        await page.getByText("登录已失效，请重新登录。").waitFor();
        assert.deepEqual(errors, []);
    } finally { await page.close(); }
});

test("隔离构建中的团队素材协作", { skip: !smokeAdmin || !smokeMember, timeout: 90000 }, async () => {
    const post = async (path, data) => {
        const response = await fetch(`${smokeAdmin}/api${path}`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(data) });
        assert.equal(response.status, 200, `fixture setup ${path}`);
        const body = await response.json();
        assert.equal(body.code, 0);
        return body.data;
    };
    const team = await post("/teams", { name: "隔离验收团队" });
    const firstInvite = await post(`/teams/${encodeURIComponent(team.id)}/invitations`, { role: "editor", hours: 1 });
    const secondInvite = await post(`/teams/${encodeURIComponent(team.id)}/invitations`, { role: "editor", hours: 1 });
    const adminInvite = await post(`/teams/${encodeURIComponent(team.id)}/invitations`, { role: "admin", hours: 1 });
    const liveBrowser = await chromium.launch({ headless: true, args: ["--autoplay-policy=no-user-gesture-required"] });
    const first = await liveBrowser.newPage({ viewport: { width: 1280, height: 900 } });
    const second = await liveBrowser.newPage({ viewport: { width: 1280, height: 900 } });
    const admin = await liveBrowser.newPage({ viewport: { width: 1280, height: 900 } });
    first.setDefaultTimeout(10000); second.setDefaultTimeout(10000); admin.setDefaultTimeout(10000);
    const errors = [];
    first.on("pageerror", error => errors.push(error.message));
    second.on("pageerror", error => errors.push(error.message));
    admin.on("pageerror", error => errors.push(error.message));
    const join = async (page, invitation, login) => {
        await page.goto(`${smokeMember}/team`);
        await page.getByRole("button", { name: "直接用邀请码加入", exact: true }).click();
        await page.getByLabel("邀请码").fill(invitation);
        await page.getByLabel("成员账号").fill(login);
        await page.getByLabel("显示名称").fill(login);
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: "加入团队" }).click();
        await page.locator(".team-member-balance").waitFor();
    };
    try {
        const video = await makeVideo(first);
        await join(first, firstInvite.code, "first-editor");
        await first.getByLabel("素材名称").fill("共享设定");
        await first.getByLabel("文字素材内容").fill("初始内容");
        await first.getByRole("button", { name: "保存文字素材" }).click();
        await first.getByText("共享设定", { exact: true }).waitFor();
        await join(second, secondInvite.code, "second-editor");
        await second.getByText("共享设定", { exact: true }).waitFor();
        await first.getByRole("listitem").filter({ hasText: "共享设定" }).getByRole("button", { name: "编辑素材" }).click();
        await first.getByLabel("素材新名称").fill("未保存的草稿");
        await second.getByRole("listitem").filter({ hasText: "共享设定" }).getByRole("button", { name: "编辑素材" }).click();
        await second.getByLabel("素材新名称").fill("第二位成员的名称");
        await second.getByLabel("修改文字内容").fill("第二位成员的内容");
        await second.getByRole("button", { name: "保存修改" }).click();
        await second.getByText("第二位成员的名称", { exact: true }).waitFor();
        await first.getByRole("button", { name: "保存修改" }).click();
        await first.getByText("素材已被其他成员修改，请取消编辑并重新打开").waitFor();
        assert.equal(await first.getByLabel("素材新名称").inputValue(), "未保存的草稿");
        await first.getByRole("button", { name: "取消编辑" }).click();
        await first.getByRole("listitem").filter({ hasText: "第二位成员的名称" }).getByRole("button", { name: "编辑素材" }).click();
        await first.getByLabel("素材新名称").fill("最终文字素材");
        await first.getByRole("button", { name: "保存修改" }).click();
        await first.getByText("最终文字素材", { exact: true }).waitFor();
        let droppedUpload = false;
        const liveUploadKeys = [];
        await first.route("**/api/team/resources", async route => {
            if (route.request().method() !== "POST") { await route.continue(); return; }
            liveUploadKeys.push(route.request().headers()["x-idempotency-key"]);
            if (!droppedUpload) {
                const response = await route.fetch();
                assert.equal(response.status(), 200);
                droppedUpload = true;
                await route.abort("failed");
            } else await route.continue();
        });
        for (const [name, mimeType, buffer, title] of [["audio.wav", "audio/wav", makeWav(), "音频素材"], ["video.webm", "video/webm", video, "视频素材"]]) {
            await first.getByLabel("选择文件").setInputFiles({ name, mimeType, buffer });
            await first.getByRole("button", { name: "上传文件" }).click();
            if (title === "音频素材") {
                await first.getByText("文件上传结果未确认，请使用“核对并重试”继续原上传。").waitFor();
                await first.getByRole("button", { name: "核对并重试" }).click();
            }
            await first.getByText(/文件已上传/).waitFor();
            await first.getByLabel("素材名称").fill(title);
            await first.getByRole("button", { name: "保存为素材" }).click();
            await first.getByText(title, { exact: true }).waitFor();
        }
        assert.equal(liveUploadKeys.length, 3);
        assert.equal(liveUploadKeys[0], liveUploadKeys[1]);
        assert.notEqual(liveUploadKeys[1], liveUploadKeys[2]);
        await first.getByLabel("新画布名称").fill("素材协作画布");
        await first.getByRole("button", { name: "创建画布" }).click();
        await first.getByLabel("选择团队文字").click();
        await first.getByTitle("最终文字素材", { exact: true }).last().click();
        await first.getByRole("button", { name: "添加文字素材" }).click();
        assert.equal(await first.locator('textarea[aria-label^="文字内容 "]').inputValue(), "第二位成员的内容");
        await first.locator('textarea[aria-label^="文字内容 "]').fill("画布独立副本");
        for (const title of ["音频素材", "视频素材"]) {
            await first.getByLabel("选择团队音视频").click();
            await first.getByTitle(title, { exact: true }).last().click();
            await first.getByRole("button", { name: "添加音视频节点" }).click();
        }
        const board = first.getByRole("region", { name: "团队画布概览" });
        const audio = board.getByLabel("团队音频", { exact: true });
        const videoPlayer = board.getByLabel("团队视频", { exact: true });
        await audio.waitFor(); await videoPlayer.waitFor();
        await audio.evaluate(async element => { await element.play(); });
        await videoPlayer.evaluate(async element => { await element.play(); });
        await first.getByRole("button", { name: "保存画布" }).click();
        await first.getByText("画布已保存。", { exact: true }).waitFor();
        await first.getByRole("button", { name: "返回团队" }).click();
        await first.getByRole("listitem").filter({ hasText: "素材协作画布" }).getByRole("button", { name: "打开" }).click();
        assert.equal(await first.locator('textarea[aria-label^="文字内容 "]').inputValue(), "画布独立副本");
        await first.getByRole("region", { name: "团队画布概览" }).getByLabel("团队音频", { exact: true }).waitFor();
        await first.getByRole("region", { name: "团队画布概览" }).getByLabel("团队视频", { exact: true }).waitFor();
        await first.getByRole("button", { name: "返回团队" }).click();
        assert.equal(await first.getByRole("button", { name: "删除画布" }).count(), 0);
        await join(admin, adminInvite.code, "team-admin");
        const adminCanvas = admin.getByRole("listitem").filter({ hasText: "素材协作画布" });
        await adminCanvas.getByRole("button", { name: "删除画布" }).waitFor();
        await first.getByRole("listitem").filter({ hasText: "素材协作画布" }).getByRole("button", { name: "打开" }).click();
        await first.locator('textarea[aria-label^="文字内容 "]').fill("删除前的更新");
        await first.getByRole("button", { name: "保存画布" }).click();
        await first.getByText("画布已保存。", { exact: true }).waitFor();
        await first.getByRole("button", { name: "返回团队" }).click();
        await adminCanvas.getByRole("button", { name: "删除画布" }).click();
        await admin.getByRole("dialog").getByRole("button", { name: "删除画布" }).click();
        await admin.getByText("画布已被其他成员修改，请刷新后重试").waitFor();
        let droppedDeletion = false;
        await admin.route("**/api/team/canvases/**", async route => {
            if (route.request().method() === "DELETE" && !droppedDeletion) {
                const response = await route.fetch();
                assert.equal(response.status(), 200);
                droppedDeletion = true;
                await route.abort("failed");
            } else await route.continue();
        });
        await adminCanvas.getByRole("button", { name: "删除画布" }).click();
        await admin.getByRole("dialog").getByRole("button", { name: "删除画布" }).click();
        await admin.getByText("画布已删除，团队素材和任务记录已保留。").waitFor();
        assert.equal(droppedDeletion, true);
        await adminCanvas.waitFor({ state: "detached" });
        await admin.getByText("最终文字素材", { exact: true }).waitFor();
        await admin.getByText("音频素材", { exact: true }).waitFor();
        await admin.getByText("视频素材", { exact: true }).waitFor();
        assert.deepEqual(errors, []);
    } finally {
        await liveBrowser.close();
    }
});
