import assert from "node:assert/strict";
import { chromium } from "playwright";

const [vite, backend, teamId, expectedPointsRaw] = process.argv.slice(2);
const expectedPoints = Number(expectedPointsRaw);
assert.ok(expectedPoints === 18 || expectedPoints === 30);
for (const address of [vite, backend]) {
    const url = new URL(address);
    assert.equal(url.protocol, "http:");
    assert.equal(url.hostname, "127.0.0.1");
}
const browser = await chromium.launch({ headless: true });
const calls = [], submissions = [], quotes = [], quoteResponses = [], singleQuotes = [], singleQuoteResponses = [], singleSubmissions = [], taskStatuses = [], errors = [];
let holdRecovery = false, recoveryReads = 0, markRecoveryHeld, releaseRecovery;
const recoveryHeld = new Promise((resolve) => { markRecoveryHeld = resolve; });
const recoveryGate = new Promise((resolve) => { releaseRecovery = resolve; });
async function open(role, canvasTitle = "首帧视频画布") {
    const context = await browser.newContext({ viewport: { width: 1440, height: 960 }, serviceWorkers: "block" });
    const page = await context.newPage();
    page.setDefaultTimeout(30000);
    page.on("pageerror", (error) => errors.push(error.message));
    await context.route("**/*", async (route) => {
        const request = route.request(), url = new URL(request.url());
        if (url.origin !== vite) return route.abort();
        if (!url.pathname.startsWith("/api/")) return route.continue();
        calls.push(`${request.method()} ${url.pathname}`);
        if (!url.pathname.startsWith("/api/team/")) {
            errors.push(`unexpected personal call ${url.pathname}`);
            return route.abort();
        }
        if (url.pathname === "/api/team/generation/batch/quote" && request.method() === "POST") quotes.push(request.postDataJSON());
        if (url.pathname === "/api/team/generation/quote" && request.method() === "POST") singleQuotes.push(request.postDataJSON());
        if (url.pathname === "/api/team/generation/submit" && request.method() === "POST") singleSubmissions.push(request.postDataJSON());
        if (url.pathname === "/api/team/generation/batch/submit" && request.method() === "POST") {
            submissions.push(request.postDataJSON());
            if (submissions.length <= 2) {
                const response = await route.fetch({ url: `${backend}${url.pathname}${url.search}` });
                assert.equal(response.status(), 200);
                return route.abort("connectionreset");
            }
            if (submissions.length === 3) holdRecovery = true;
        }
        if (url.pathname === "/api/team/canvases/video-canvas" && request.method() === "GET" && holdRecovery && ++recoveryReads === 2) {
            holdRecovery = false;
            markRecoveryHeld();
            await recoveryGate;
        }
        const response = await route.fetch({ url: `${backend}${url.pathname}${url.search}` });
        if (url.pathname === "/api/team/generation/batch/quote" && request.method() === "POST") quoteResponses.push((await response.json()).data);
        if (url.pathname === "/api/team/generation/quote" && request.method() === "POST") singleQuoteResponses.push((await response.json()).data);
        if (url.pathname.startsWith("/api/team/generation/task/") && request.method() === "GET") taskStatuses.push((await response.json()).data);
        return route.fulfill({ response });
    });
    await page.goto(`${vite}/team.html`, { waitUntil: "domcontentloaded", timeout: 60000 });
    await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
    await page.getByLabel("团队编号").fill(teamId);
    await page.getByLabel("成员账号").fill(role);
    await page.getByLabel("密码").fill("fixture-password");
    const login = page.waitForResponse(response => response.request().method() === "POST" && new URL(response.url()).pathname === "/api/team/login", { timeout: 60_000 });
    void login.catch(() => {});
    await page.getByRole("button", { name: /^登\s*录$/ }).click();
    assert.equal((await login).status(), 200, `登录测试成员 ${role}`);
    await page.getByRole("listitem").filter({ hasText: canvasTitle }).getByRole("button", { name: "打开", exact: true }).click({ timeout: 60_000 });
    const frame = page.frameLocator('iframe[title="团队画布"]');
    await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
    if (role === "editor") {
        const editor = await (await page.locator('iframe[title="团队画布"]').elementHandle()).contentFrame();
        await editor.waitForFunction(async () => {
            const { getTeamCanvasSession } = await import("/src/services/team-canvas-session.ts");
            const { teamCanvasCatalog } = await import("/src/services/team-canvas-models.ts");
            const session = getTeamCanvasSession();
            return Boolean(session && teamCanvasCatalog(session).status === "ready");
        }, null, { timeout: 60000 });
    }
    return { context, page, frame };
}
async function personalRegression() {
    const context = await browser.newContext({ viewport: { width: 1440, height: 960 }, serviceWorkers: "block" });
    const page = await context.newPage();
    const requests = [], tasks = [];
    const image = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=", "base64");
    let project = { id: "personal-video", title: "个人首帧视频", revision: 0, createdAt: "2026-01-01T00:00:00Z", updatedAt: "2026-01-01T00:00:00Z", viewport: { x: 0, y: 0, k: 1 }, backgroundMode: "grid", nodes: [
        { id: "script", type: "script", title: "分镜", position: { x: 80, y: 60 }, width: 1000, height: 620, metadata: { storyboardVideoInputMode: "keyframe", storyboard: { rows: [{ id: "row", shotNumber: 1, durationSeconds: 6, plotDescription: "个人小船", videoMotionPrompt: "个人小船", imageNodeId: "frame", characters: [], assetBindings: [] }], visibleColumns: ["shotNumber", "durationSeconds", "videoMotionPrompt"], referenceNodeIds: [] } } },
        { id: "frame", type: "image", title: "个人首帧", position: { x: 1200, y: 60 }, width: 320, height: 180, metadata: { content: `data:image/png;base64,${image.toString("base64")}`, storageKey: "resource:frame", status: "success" } },
    ], connections: [] };
    page.on("pageerror", (error) => errors.push(error.message));
    await context.route("**/*", async (route) => {
        const request = route.request(), url = new URL(request.url());
        if (url.origin !== vite) return route.abort();
        if (url.pathname === "/personal-first-frame-fixture") return route.fulfill({ contentType: "text/html", body: '<meta charset="utf-8"><div id="root"></div><script type="module" src="/test/fixtures/personal-first-frame-canvas.tsx"></script>' });
        if (!url.pathname.startsWith("/api/")) return route.continue();
        requests.push(`${request.method()} ${url.pathname}`);
        const reply = (data) => route.fulfill({ json: { code: 0, msg: "ok", data } });
        if (url.pathname.startsWith("/api/team/")) { errors.push(`unexpected personal team call ${url.pathname}`); return route.abort(); }
        if (url.pathname === "/api/canvas-projects/personal-video") return reply({ project });
        if (url.pathname === "/api/ops/canvas.document.commit" && request.method() === "POST") {
            const body = request.postDataJSON();
            assert.equal(body.params.expectedRevision, project.revision);
            project = { ...body.params.document, revision: project.revision + 1 };
            return reply({ revision: project.revision, result: { canvasId: project.id, revision: project.revision, title: project.title, updatedAt: project.updatedAt } });
        }
        if (url.pathname === "/api/points/estimate" && request.method() === "POST") return reply({ items: [], summary: { amount: 6, priced: 1, unknown: 0, text: "预计使用 6 积分" } });
        if (url.pathname === "/api/resources/frame/file") return route.fulfill({ contentType: "image/png", body: image });
        if (url.pathname === "/api/resources/frame") return reply({ resource: { id: "frame", status: "ready", userId: "personal-first-frame", kind: "image", mimeType: "image/png", width: 1, height: 1, size: image.length, objectKey: "frame" } });
        if (url.pathname === "/api/tasks" && request.method() === "POST") {
            const input = request.postDataJSON();
            const task = { id: "personal-video-task", projectId: input.projectId, type: input.type, prompt: input.prompt, clientOperationId: input.input?.metadata?.clientOperationId, status: "running", stage: "假任务处理中", progress: 10, attempts: 1, createdAt: "2026-01-01T00:00:00Z", updatedAt: "2026-01-01T00:00:00Z", inputJson: JSON.stringify({ mode: input.input?.mode, metadata: input.input?.metadata }) };
            tasks.push({ input, task });
            return reply(task);
        }
        if (url.pathname === "/api/tasks") return reply(tasks.map(({ task }) => task));
        if (url.pathname === "/api/tasks/personal-video-task") return reply(tasks[0]?.task);
        if (url.pathname === "/api/assets") return reply({ assets: [], page: 1, pageSize: 100, total: 0, hasMore: false });
        return reply([]);
    });
    try {
        await page.goto(`${vite}/personal-first-frame-fixture`);
        await page.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        await page.locator('[data-node-id="script"]').getByRole("button", { name: "全屏编辑" }).click();
        const storyboard = page.getByRole("dialog").filter({ hasText: "分镜" });
        await storyboard.locator('.ant-table-selection-column input[type="checkbox"]').first().check();
        const generate = storyboard.getByRole("button", { name: "确认首帧并生成", exact: true });
        await generate.click();
        const confirmation = page.getByRole("dialog").filter({ hasText: "确认提交 1 个视频生成任务" });
        await confirmation.getByText("预计使用 6 积分", { exact: false }).waitFor();
        await confirmation.getByRole("button", { name: /^取\s*消$/ }).click();
        assert.equal(tasks.length, 0);
        await generate.click();
        await confirmation.getByText("预计使用 6 积分", { exact: false }).waitFor();
        await confirmation.getByRole("button", { name: "确认生成", exact: true }).click();
        await page.evaluate(async () => { window.personalVideoStore = (await import("/src/stores/canvas/use-canvas-store.ts")).useCanvasStore; });
        await page.waitForFunction(() => (window.personalVideoStore.getState().openProject("personal-video")?.nodes || []).some((node) => node.type === "video" && node.metadata?.taskId === "personal-video-task"), null, { timeout: 60000 });
        assert.equal(tasks.length, 1);
        assert.equal(tasks[0].input.input.mode, "video");
        assert.equal(tasks[0].input.input.metadata.videoEditOperation, "image_to_video");
        assert.equal(tasks[0].input.input.metadata.videoStartFrameNodeId, "frame");
        assert.ok(tasks[0].input.input.referenceImages.some((item) => item.id === "frame"));
        assert.equal(requests.some((call) => call.includes("/api/team/")), false);
    } catch (error) {
        console.error({ personalRequests: requests, personalTasks: tasks.length, body: await page.locator("body").innerText().catch(() => "") });
        throw error;
    } finally {
        await context.unrouteAll({ behavior: "ignoreErrors" });
        await context.close();
    }
}
async function chatRegression() {
    const context = await browser.newContext({ viewport: { width: 1200, height: 800 }, serviceWorkers: "block" });
    const page = await context.newPage();
    const sent = [], calls = [];
    let canvas, receipt, lost = false, holdSync = false, syncReads = 0, markHeld, held, gate, release = () => {};
    const holdNextSync = () => {
        holdSync = true;
        syncReads = 0;
        held = new Promise((resolve) => { markHeld = resolve; });
        gate = new Promise((resolve) => { release = resolve; });
    };
    page.on("pageerror", (error) => errors.push(error.message));
    await context.route("**/*", async (route) => {
        const request = route.request(), url = new URL(request.url());
        if (url.origin !== vite) return route.abort();
        if (url.pathname === "/chat-first-frame-fixture") return route.fulfill({ contentType: "text/html", body: '<meta charset="utf-8"><button id="generate">生成</button><output id="status"></output><script type="module" src="/test/fixtures/team-first-frame-chat-harness.ts"></script>' });
        if (!url.pathname.startsWith("/api/")) return route.continue();
        calls.push(`${request.method()} ${url.pathname}`);
        const reply = (data) => route.fulfill({ json: { code: 0, msg: "ok", data } });
        if (!url.pathname.startsWith("/api/team/")) { errors.push(`unexpected chat personal call ${url.pathname}`); return route.abort(); }
        if (url.pathname === "/api/team/models") return reply({ models: [{ modelKey: "beeftv::fixture-video", displayName: "Video", capability: "video", protocol: "newapi", capabilityConfig: { video: { operations: ["text_to_video", "image_to_video"], references: { maxImages: 4, maxVideos: 0, maxAudios: 0 }, duration: { min: 1, max: 15, default: 6 }, ratios: ["16:9"], defaultRatio: "16:9", resolutions: ["720p"], defaultResolution: "720p" } } }] });
        if (url.pathname === "/api/team/point-rates") return reply([{ modelKey: "beeftv::fixture-video", resolution: "720p", pointsPerSecond: 3, allowImageReferences: true }]);
        if (["/api/team/image-point-rates", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
        if (url.pathname === "/api/team/generation/capabilities") return reply({ batch: true });
        if (url.pathname === "/api/team/canvases/chat-canvas" && request.method() === "PUT") {
            const body = request.postDataJSON();
            assert.equal(body.revision, canvas.revision);
            canvas = { ...canvas, ...body.document, revision: canvas.revision + 1 };
            return reply({ document: canvas });
        }
        if (url.pathname === "/api/team/canvases/chat-canvas" && request.method() === "GET") {
            if (holdSync && ++syncReads === 2) { holdSync = false; markHeld(); await gate; }
            return reply(canvas);
        }
        if (url.pathname === "/api/team/generation/batch/quote") {
            const body = request.postDataJSON();
            const node = canvas.nodes.find((item) => item.id === body.items[0].nodeId);
            const referenceNodeIds = canvas.connections.filter((edge) => edge.toNodeId === node.id && edge.fromNodeId === "frame").map((edge) => edge.fromNodeId);
            return reply({ canvasId: "chat-canvas", canvasRevision: canvas.revision, totalTasks: 1, totalPoints: 18, items: [{ count: 1, quote: { canvasId: "chat-canvas", nodeId: node.id, canvasRevision: canvas.revision, configRevision: 1, firstFrameNodeId: "frame", referenceNodeIds, pricing: { rateRevision: 1, modelKey: "beeftv::fixture-video", kind: "video", referenceImages: 1, generateAudio: node.metadata.generateAudio === "true", points: 18 } } }] });
        }
        if (url.pathname === "/api/team/generation/batch/submit") {
            const body = request.postDataJSON();
            sent.push(body);
            if (!receipt) {
                const charge = { id: "chat-charge", teamId: "team", memberId: "member", canvasId: "chat-canvas", nodeId: body.items[0].nodeId, taskId: "chat-task", kind: "video", modelKey: "beeftv::fixture-video", status: "reserved", points: 18 };
                canvas = { ...canvas, revision: canvas.revision + 1, nodes: canvas.nodes.map((node) => node.id === charge.nodeId ? { ...node, metadata: { ...node.metadata, taskId: charge.taskId, status: "loading", taskStatus: "queued" } } : node) };
                receipt = { charges: [charge], points: 18 };
            }
            if (!lost) { lost = true; return route.abort("connectionreset"); }
            return reply({ ...receipt, replayed: true });
        }
        return reply([]);
    });
    try {
        await page.goto(`${vite}/chat-first-frame-fixture`);
        await page.locator("#status").getByText("ready", { exact: true }).waitFor();
        canvas = await page.evaluate(() => window.storeCanvas());
        await page.getByRole("button", { name: "生成", exact: true }).click();
        await page.locator("#status").getByText("quote", { exact: true }).waitFor();
        await page.evaluate(() => { window.editChat("确认期间聊天", "chat-confirm"); window.answerFirstFrameQuote(true); });
        await page.locator("#status").getByText(/error:.*画布已变化/).waitFor();
        assert.equal(sent.length, 0);
        await page.getByRole("button", { name: "生成", exact: true }).click();
        await page.locator("#status").getByText("quote", { exact: true }).waitFor();
        assert.equal(canvas.chatSessions[0].title, "确认期间聊天");
        assert.equal(canvas.activeChatId, "chat-confirm");
        await page.evaluate(() => window.answerFirstFrameQuote(true));
        await page.locator("#status").getByText(/error:.*尚未确认/).waitFor();
        assert.equal(sent.length, 1);
        await page.evaluate(() => window.editChat("恢复前聊天", "chat-recovery"));
        const waitForHeld = async () => {
            let timeout;
            try { await Promise.race([held, new Promise((_, reject) => { timeout = setTimeout(() => reject(new Error("恢复回读未开始")), 15000); })]); }
            finally { clearTimeout(timeout); }
        };
        holdNextSync();
        await page.getByRole("button", { name: "生成", exact: true }).click();
        await waitForHeld();
        const before = await page.evaluate(() => window.storeCanvas());
        assert.equal(before.chatSessions[0].title, "恢复前聊天");
        assert.equal(before.activeChatId, "chat-recovery");
        await page.evaluate(() => window.editGraph());
        release();
        await page.locator("#status").getByText(/error:.*尚未确认/).waitFor();
        const draft = await page.evaluate(() => window.liveGraph());
        assert.equal(draft.nodes.find((node) => node.id === "script").title, "恢复期间节点草稿");
        assert.ok(draft.connections.some((edge) => edge.id === "draft-edge"));
        holdNextSync();
        await page.getByRole("button", { name: "生成", exact: true }).click();
        await waitForHeld();
        await page.evaluate(() => window.switchChatScope());
        release();
        await page.locator("#status").getByText(/error:.*尚未确认/).waitFor();
        const other = await page.evaluate(() => window.storeCanvas());
        assert.equal(other.title, "其他团队同编号画布");
        assert.equal(other.chatSessions[0].title, "其他团队草稿");
        assert.equal(other.activeChatId, "other");
        await page.evaluate(() => window.restoreChatScope());
        await page.getByRole("button", { name: "生成", exact: true }).click();
        await page.locator("#status").getByText("recovered", { exact: true }).waitFor();
        const after = await page.evaluate(() => window.storeCanvas());
        assert.equal(after.chatSessions[0].title, "恢复前聊天");
        assert.equal(after.activeChatId, "chat-recovery");
        assert.equal(after.nodes.find((node) => node.id === "script").title, "恢复期间节点草稿");
        assert.ok(after.connections.some((edge) => edge.id === "draft-edge"));
        assert.equal(sent.length, 4);
        for (const replay of sent.slice(1)) assert.deepEqual(replay, sent[0]);
    } catch (error) {
        console.error({ chatCalls: calls, chatSubmissions: sent });
        throw error;
    } finally {
        release();
        await context.unrouteAll({ behavior: "ignoreErrors" });
        await context.close();
    }
}
try {
    const editor = await open("editor");
    await editor.frame.locator('[data-node-id="script"]').getByRole("button", { name: "全屏编辑" }).click();
    const storyboard = editor.frame.getByRole("dialog").filter({ hasText: "分镜" });
    await storyboard.locator('.ant-table-selection-column input[type="checkbox"]').first().check();
    const generate = storyboard.getByRole("button", { name: "确认首帧并生成", exact: true });
    await generate.click();
    const confirmation = editor.frame.getByRole("dialog").filter({ hasText: "确认团队首帧视频生成" });
    await confirmation.getByText(new RegExp(`指定首帧生成 2 个视频.*${expectedPoints * 2} 积分`)).waitFor();
    await confirmation.getByRole("button", { name: "取消", exact: true }).click();
    assert.equal(submissions.length, 0);
    const firstIds = quotes[0].items.map((item) => item.nodeId);
    await generate.click();
    await confirmation.getByText(new RegExp(`指定首帧生成 2 个视频.*${expectedPoints * 2} 积分`)).waitFor();
    assert.deepEqual(quotes[1].items.map((item) => item.nodeId), firstIds);
    await confirmation.getByRole("button", { name: "确认生成", exact: true }).click();
    const uncertain = editor.frame.getByRole("dialog").filter({ hasText: "团队首帧视频提示" });
    await uncertain.getByText(/尚未确认/).waitFor();
    assert.equal(submissions.length, 1);
    const frame = await (await editor.page.locator('iframe[title="团队画布"]').elementHandle()).contentFrame();
    await Promise.all([
        frame.waitForNavigation({ waitUntil: "domcontentloaded", timeout: 60000 }),
        frame.evaluate(() => window.location.reload()),
    ]);
    await editor.frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
    assert.equal(await editor.frame.getByText("发现之前未处理的团队草稿或生成记录，请先核对并保存后重新打开画布。").count(), 0);
    const startupNotice = editor.frame.getByRole("dialog").filter({ hasText: "原生成操作待核对" });
    await startupNotice.getByText(/尚未确认/).waitFor({ timeout: 60000 });
    assert.equal(submissions.length, 2);
    assert.deepEqual(submissions[1], submissions[0]);
    await frame.evaluate(() => {
        window.firstFrameEditLive();
        const button = [...document.querySelectorAll(".ant-modal button")].find((item) => item.textContent?.replace(/\s/g, "") === "核对原操作");
        if (!button) throw new Error("未找到核对原操作按钮");
        button.click();
    });
    let heldTimeout;
    try { await Promise.race([recoveryHeld, new Promise((_, reject) => { heldTimeout = setTimeout(() => reject(new Error("手动核对回读未开始")), 30000); })]); }
    finally { clearTimeout(heldTimeout); }
    await frame.evaluate(async () => {
        const scope = await import("/src/lib/user-scope.ts");
        const original = scope.getActiveUserScope();
        scope.setActiveUserScope(`${original}:other`, { persist: false });
        scope.setActiveUserScope(original, { persist: false });
    });
    releaseRecovery();
    const retry = editor.frame.getByRole("dialog").filter({ hasText: "原生成操作待核对" });
    await retry.getByText(/尚未确认/).waitFor();
    const draft = await frame.evaluate(() => window.firstFrameReadLive());
    assert.equal(draft.chatSessions[0].title, "手动核对的聊天草稿");
    assert.equal(draft.activeChatId, "chat-manual");
    assert.equal(draft.nodes.find((node) => node.id === "script").title, "手动核对的节点草稿");
    assert.ok(draft.connections.some((edge) => edge.id === "manual-draft-edge"));
    const restored = editor.frame.getByRole("dialog").filter({ hasText: "已核对原生成操作" });
    try {
        await restored.getByText(/没有重新生成/).waitFor();
    } catch (error) {
        console.error("recovery result:", await editor.frame.locator("body").innerText().catch(() => "unavailable"));
        throw error;
    }
    await restored.getByRole("button", { name: "知道了" }).click();
    await retry.waitFor({ state: "hidden", timeout: 10000 });
    assert.equal(submissions.length, 4);
    for (const replay of submissions.slice(1)) assert.deepEqual(replay, submissions[0]);
    await frame.evaluate(async () => { window.firstFrameStore = (await import("/src/stores/canvas/use-canvas-store.ts")).useCanvasStore; });
    await frame.waitForFunction(() => {
        const project = window.firstFrameStore.getState().openProject("video-canvas");
        return project?.nodes.filter((node) => node.type === "video" && node.metadata?.taskId && node.metadata?.videoStartFrameNodeId).length === 2
            && project.nodes.find((node) => node.id === "script")?.title === "手动核对的节点草稿"
            && project.connections.some((edge) => edge.id === "manual-draft-edge")
            && project.chatSessions[0]?.title === "手动核对的聊天草稿" && project.activeChatId === "chat-manual";
    }, null, { timeout: 30000 });
    await editor.context.unrouteAll({ behavior: "ignoreErrors" });
    await editor.context.close();
    const success = await open("editor", "首帧视频成功画布");
    await success.frame.locator('[data-node-id="script"]').getByRole("button", { name: "全屏编辑" }).click();
    const successStoryboard = success.frame.getByRole("dialog").filter({ hasText: "分镜" });
    await successStoryboard.locator('.ant-table-selection-column input[type="checkbox"]').first().check();
    await successStoryboard.getByRole("button", { name: "确认首帧并生成", exact: true }).click();
    const successConfirmation = success.frame.getByRole("dialog").filter({ hasText: "确认团队首帧视频生成" });
    try {
        await successConfirmation.getByText(new RegExp(`指定首帧生成 1 个视频.*${expectedPoints} 积分`)).waitFor();
    } catch (error) {
        console.error("success canvas:", await success.frame.locator("body").innerText().catch(() => "unavailable"));
        throw error;
    }
    await successConfirmation.getByRole("button", { name: "确认生成", exact: true }).click();
    const submitted = success.frame.getByRole("dialog").filter({ hasText: "首帧视频任务已提交" });
    try {
        await submitted.getByText(/请在画布中查看生成状态/).waitFor();
    } catch (error) {
        console.error("success result:", await success.frame.locator("body").innerText().catch(() => "unavailable"));
        throw error;
    }
    await submitted.getByRole("button", { name: "知道了" }).click();
    await successStoryboard.locator(".ant-modal-close").click();
    await successStoryboard.waitFor({ state: "hidden" });
    assert.equal(submissions.length, 5);
    const successFrame = await (await success.page.locator('iframe[title="团队画布"]').elementHandle()).contentFrame();
    await successFrame.evaluate(async () => { window.firstFrameStore = (await import("/src/stores/canvas/use-canvas-store.ts")).useCanvasStore; });
    await successFrame.waitForFunction(() => {
        const project = window.firstFrameStore.getState().openProject("video-success-canvas");
        return project?.nodes.some((node) => node.type === "video" && node.metadata?.taskStatus === "failed" && node.metadata?.taskOutcome?.phase === "failed");
    }, null, { timeout: 60000 });
    const failed = await successFrame.evaluate(() => {
        const project = window.firstFrameStore.getState().openProject("video-success-canvas");
        const node = project.nodes.find((item) => item.type === "video");
        return { nodeId: node.id, taskId: node.metadata.taskId, row: project.nodes.find((item) => item.id === "script").metadata.storyboard.rows[0], connections: project.connections };
    });
    assert.equal(failed.row.videoNodeId, failed.nodeId);
    assert.ok(failed.connections.some((edge) => edge.fromNodeId === "frame-a" && edge.toNodeId === failed.nodeId));
    assert.ok(failed.connections.some((edge) => edge.fromNodeId === "script" && edge.toNodeId === failed.nodeId && edge.fromHandleId === "row:row-a"));
    await success.frame.getByRole("button", { name: "适合屏幕", exact: true }).click();
    const retryButton = success.frame.locator(`[data-node-id="${failed.nodeId}"]`).getByRole("button", { name: "重新生成", exact: true });
    await retryButton.hover();
    await retryButton.click();
    const retryConfirmation = success.frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
    try {
        await retryConfirmation.getByText(new RegExp(`预计使用 ${expectedPoints} 积分`)).waitFor({ timeout: 12000 });
    } catch (error) {
        const liveNode = await successFrame.evaluate((id) => window.firstFrameReadLive().nodes.find((node) => node.id === id), failed.nodeId);
        console.error("failed retry state:", JSON.stringify({ nodeStatus: liveNode?.metadata?.status, nodeOutcome: liveNode?.metadata?.taskOutcome, singleQuotes, singleQuoteResponses, singleSubmissions, taskStatuses: taskStatuses.slice(-1).map((item) => ({ status: item?.status, outcome: item?.outcome, chargeStatus: item?.charge?.status })), calls: calls.slice(-12) }, null, 2));
        console.error("failed retry dialogs:", await success.frame.getByRole("dialog").allTextContents());
        throw error;
    }
    await retryConfirmation.getByRole("button", { name: "取消", exact: true }).click();
    assert.equal(singleSubmissions.length, 0);
    await retryButton.click();
    await retryConfirmation.getByRole("button", { name: "确认生成", exact: true }).click();
    await successFrame.waitForFunction(({ nodeId, taskId }) => {
        const project = window.firstFrameStore.getState().openProject("video-success-canvas");
        const node = project?.nodes.find((item) => item.id === nodeId);
        return node?.metadata?.taskId && node.metadata.taskId !== taskId;
    }, { nodeId: failed.nodeId, taskId: failed.taskId }, { timeout: 60000 });
    const retried = await successFrame.evaluate((nodeId) => {
        const project = window.firstFrameStore.getState().openProject("video-success-canvas");
        return { node: project.nodes.find((item) => item.id === nodeId), row: project.nodes.find((item) => item.id === "script").metadata.storyboard.rows[0], connections: project.connections };
    }, failed.nodeId);
    assert.equal(retried.row.videoNodeId, failed.nodeId);
    assert.equal(retried.node.metadata.videoStartFrameNodeId, "frame-a");
    assert.ok(retried.connections.some((edge) => edge.fromNodeId === "frame-a" && edge.toNodeId === failed.nodeId));
    assert.ok(retried.connections.some((edge) => edge.fromNodeId === "script" && edge.toNodeId === failed.nodeId && edge.fromHandleId === "row:row-a"));
    assert.equal(singleSubmissions.length, 1);
    assert.equal(singleSubmissions[0].nodeId, failed.nodeId);
    assert.equal(singleQuotes.length, 2);
    assert.ok(singleQuoteResponses.every((quote) => quote.firstFrameNodeId === "frame-a" && quote.pricing.points === expectedPoints));
    assert.equal(quoteResponses.length, 3);
    for (const response of quoteResponses) for (const item of response.items) {
        assert.equal(item.quote.pricing.generateAudio, expectedPoints === 30);
        assert.equal(item.quote.pricing.points, expectedPoints);
    }
    await success.context.unrouteAll({ behavior: "ignoreErrors" });
    await success.context.close();
    const ordinary = await open("editor", "普通视频生成画布");
    await ordinary.frame.locator('[data-node-id="ordinary-video"]').click();
    await ordinary.frame.getByRole("textbox", { name: "视频提示词" }).waitFor();
    await ordinary.frame.getByRole("button", { name: "生成", exact: true }).click();
    const ordinaryConfirmation = ordinary.frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
    await ordinaryConfirmation.getByText(new RegExp(`预计使用 ${expectedPoints} 积分`)).waitFor();
    await ordinaryConfirmation.getByRole("button", { name: "取消", exact: true }).click();
    assert.equal(singleSubmissions.length, 1);
    await ordinary.frame.getByRole("button", { name: "生成", exact: true }).click();
    await ordinaryConfirmation.getByRole("button", { name: "确认生成", exact: true }).click();
    const ordinaryFrame = await (await ordinary.page.locator('iframe[title="团队画布"]').elementHandle()).contentFrame();
    await ordinaryFrame.evaluate(async () => { window.firstFrameStore = (await import("/src/stores/canvas/use-canvas-store.ts")).useCanvasStore; });
    await ordinaryFrame.waitForFunction(() => {
        const project = window.firstFrameStore.getState().openProject("ordinary-frame-canvas");
        const video = project?.nodes.find((node) => node.id === "ordinary-video");
        return video?.metadata?.taskId && video.metadata.videoEditOperation === "image_to_video" && video.metadata.videoStartFrameNodeId === "frame-a";
    }, null, { timeout: 60000 });
    assert.equal(singleSubmissions.length, 2);
    assert.equal(singleSubmissions[1].nodeId, "ordinary-video");
    assert.ok(singleQuoteResponses.slice(2).every((quote) => quote.firstFrameNodeId === "frame-a" && quote.pricing.points === expectedPoints));
    await ordinary.context.unrouteAll({ behavior: "ignoreErrors" });
    await ordinary.context.close();
    const advanced = await open("editor", "多关键帧视频画布");
    await advanced.frame.locator('[data-node-id="advanced-video"]').click();
    await advanced.frame.getByRole("textbox", { name: "视频提示词" }).waitFor();
    const advancedQuote = advanced.page.waitForResponse(response => new URL(response.url()).pathname === "/api/team/generation/quote" && response.request().method() === "POST", { timeout: 60_000 });
    void advancedQuote.catch(() => {});
    await advanced.frame.getByRole("button", { name: "生成", exact: true }).click();
    const quoteResponse = await advancedQuote;
    const quoteBody = await quoteResponse.json();
    const advancedConfirmation = advanced.frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
    const advancedPoints = expectedPoints === 30 ? 36 : 24;
    assert.ok(quoteResponse.ok() && quoteBody.code === 0, `多关键帧报价失败 ${quoteResponse.status()}: ${quoteBody.msg}`);
    assert.equal(quoteBody.data.pricing.points, advancedPoints);
    await advancedConfirmation.getByText(new RegExp(`预计使用 ${advancedPoints} 积分`)).waitFor({ timeout: 60_000 });
    await advancedConfirmation.getByText("首帧：共用画面", { exact: false }).waitFor();
    await advancedConfirmation.getByText("尾帧：共用画面", { exact: false }).waitFor();
    await advancedConfirmation.getByText("中间帧：共用画面（1.5 秒）", { exact: false }).waitFor();
    await advancedConfirmation.getByRole("button", { name: "取消", exact: true }).click();
    assert.equal(singleSubmissions.length, 2);
    await advanced.frame.getByRole("button", { name: "生成", exact: true }).click();
    await advancedConfirmation.getByRole("button", { name: "确认生成", exact: true }).click();
    const advancedFrame = await (await advanced.page.locator('iframe[title="团队画布"]').elementHandle()).contentFrame();
    await advancedFrame.evaluate(async () => { window.firstFrameStore = (await import("/src/stores/canvas/use-canvas-store.ts")).useCanvasStore; });
    await advancedFrame.waitForFunction(() => {
        const project = window.firstFrameStore.getState().openProject("advanced-frame-canvas");
        const video = project?.nodes.find((node) => node.id === "advanced-video");
        return video?.metadata?.taskId && video.metadata.videoEndFrameNodeId === "frame-a" && video.metadata.videoMiddleFrameNodeId === "frame-a" && video.metadata.videoMiddleFrameTime === 1.5;
    }, null, { timeout: 60000 });
    assert.equal(singleSubmissions.length, 3);
    assert.equal(singleSubmissions[2].nodeId, "advanced-video");
    assert.ok(singleQuoteResponses.slice(4).every((quote) => quote.videoFramePlan?.references.length === 3 && quote.pricing.points === advancedPoints));
    await advanced.context.unrouteAll({ behavior: "ignoreErrors" });
    await advanced.context.close();
    const frameStoryboard = await open("editor", "多关键帧分镜画布");
    await frameStoryboard.frame.locator('[data-node-id="script"]').getByRole("button", { name: "全屏编辑" }).click();
    const frameStoryboardDialog = frameStoryboard.frame.getByRole("dialog").filter({ hasText: "分镜" });
    await frameStoryboardDialog.locator('.ant-table-selection-column input[type="checkbox"]').first().check();
    const frameStoryboardGenerate = frameStoryboardDialog.getByRole("button", { name: "确认首帧并生成", exact: true });
    await frameStoryboardGenerate.click();
    const frameStoryboardConfirmation = frameStoryboard.frame.getByRole("dialog").filter({ hasText: "确认团队首帧视频生成" });
    await frameStoryboardConfirmation.getByText(new RegExp(`预计使用 ${advancedPoints} 积分`)).waitFor();
    await frameStoryboardConfirmation.getByText("首帧：分镜共用画面", { exact: false }).waitFor();
    await frameStoryboardConfirmation.getByText("尾帧：分镜共用画面", { exact: false }).waitFor();
    await frameStoryboardConfirmation.getByText("中间帧：分镜共用画面（1.5 秒）", { exact: false }).waitFor();
    await frameStoryboardConfirmation.getByRole("button", { name: "取消", exact: true }).click();
    assert.equal(submissions.length, 5);
    await frameStoryboardGenerate.click();
    await frameStoryboardConfirmation.getByRole("button", { name: "确认生成", exact: true }).click();
    await frameStoryboard.frame.getByRole("dialog").filter({ hasText: "首帧视频任务已提交" }).waitFor();
    assert.equal(submissions.length, 6);
    assert.equal(submissions[5].items[0].nodeId, "advanced-shot");
    await frameStoryboard.context.unrouteAll({ behavior: "ignoreErrors" });
    await frameStoryboard.context.close();
    const ordered = await open("editor", "参考顺序视频画布");
    await ordered.frame.locator('[data-node-id="ordered-video"]').click();
    await ordered.frame.getByRole("textbox", { name: "视频提示词" }).waitFor();
    await ordered.frame.getByRole("button", { name: "生成", exact: true }).click();
    const orderedConfirmation = ordered.frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
    await orderedConfirmation.getByText(new RegExp(`预计使用 ${advancedPoints} 积分`)).waitFor();
    await orderedConfirmation.getByText("参考顺序：1. 蓝色参考，2. 红色参考", { exact: false }).waitFor();
    await orderedConfirmation.getByText("参考排序 @图片2 与 @图片1", { exact: false }).waitFor();
    await orderedConfirmation.getByRole("button", { name: "取消", exact: true }).click();
    assert.equal(singleSubmissions.length, 3);
    await ordered.frame.getByRole("button", { name: "生成", exact: true }).click();
    await orderedConfirmation.getByRole("button", { name: "确认生成", exact: true }).click();
    const orderedFrame = await (await ordered.page.locator('iframe[title="团队画布"]').elementHandle()).contentFrame();
    await orderedFrame.evaluate(async () => { window.firstFrameStore = (await import("/src/stores/canvas/use-canvas-store.ts")).useCanvasStore; });
    await orderedFrame.waitForFunction(() => window.firstFrameStore.getState().openProject("ordered-reference-canvas")?.nodes.some((node) => node.id === "ordered-video" && node.metadata?.taskId), null, { timeout: 60000 });
    assert.equal(singleSubmissions.length, 4);
    assert.equal(singleSubmissions[3].nodeId, "ordered-video");
    assert.ok(singleQuoteResponses.slice(-2).every((quote) => quote.videoFramePlan?.frameRoles === "" && quote.pricing.points === advancedPoints));
    await ordered.context.unrouteAll({ behavior: "ignoreErrors" });
    await ordered.context.close();
    const viewer = await open("viewer");
    assert.equal(await viewer.frame.locator('[data-node-id="script"]').getByRole("button", { name: "全屏编辑" }).count(), 0);
    assert.equal(submissions.length, 6);
    await viewer.context.unrouteAll({ behavior: "ignoreErrors" });
    await viewer.context.close();
    await personalRegression();
    await chatRegression();
    assert.deepEqual(errors, []);
    process.stdout.write("real first frame canvas passed\n");
} catch (error) {
    console.error({ calls, submissions, quotes, errors });
    throw error;
} finally {
    releaseRecovery();
    await Promise.all(browser.contexts().map((context) => context.unrouteAll({ behavior: "ignoreErrors" })));
    await browser.close();
}
