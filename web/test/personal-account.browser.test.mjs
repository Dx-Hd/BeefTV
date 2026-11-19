import { test } from "node:test";
import assert from "node:assert/strict";
import { setTimeout as delay } from "node:timers/promises";
import { chromium } from "playwright";

const origin = process.env.PERSONAL_FIXTURE_URL;

function observeResponse(page, predicate) {
    const result = page.waitForResponse(predicate, { timeout: 20000 });
    void result.catch(() => {});
    return result;
}

const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=", "base64");

async function uploadPng(page, name) {
    await page.locator("[data-canvas-editor]").waitFor();
    const upload = page.getByRole("button", { name: "上传", exact: true });
    if (!(await upload.isVisible())) await page.getByRole("button", { name: "添加节点", exact: true }).click();
    await upload.click();
    const dialog = page.getByRole("dialog").filter({ hasText: "添加素材" });
    await dialog.locator('input[type="file"]').setInputFiles({ name, mimeType: "image/png", buffer: png });
    await dialog.getByRole("button", { name: /^添加到画布/ }).click();
}

function trayImage(page, name) {
    return page.locator("[data-canvas-asset-tray]").getByRole("button", { name: `${name}，拖入画布或点击插入`, exact: true });
}

async function decodedImageSource(page, nodeId) {
    const source = await page.waitForFunction(selector => {
        const image = document.querySelector(selector);
        return image?.complete && image.naturalWidth === 1 && image.naturalHeight === 1 && image.currentSrc;
    }, `[data-node-id="${nodeId}"] img`);
    return source.jsonValue();
}

test("个人账号工作台在同一浏览器中隔离画布和素材", { skip: !origin, timeout: 150000 }, async () => {
    const browser = await chromium.launch({ headless: true, executablePath: process.env.PERSONAL_BROWSER || undefined });
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, serviceWorkers: "block" });
    const errors = [];
    await context.route("**/*", route => {
        const url = new URL(route.request().url());
        return url.origin === origin ? route.continue() : route.abort();
    });
    const page = await context.newPage();
    page.setDefaultTimeout(15000);
    page.on("pageerror", error => errors.push(error.message));
    const register = async (target, login, name) => {
        await target.getByRole("button", { name: "注册账号", exact: true }).click();
        await target.getByLabel("账号", { exact: true }).fill(login);
        await target.getByLabel("显示名称", { exact: true }).fill(name);
        await target.getByLabel("密码", { exact: true }).fill("fixture-password-123");
        await target.getByRole("button", { name: "注册并登录", exact: true }).click();
        await target.getByRole("heading", { name: `你好，${name}` }).waitFor();
    };
    const personal = async target => {
        await target.getByRole("link", { name: "进入个人工作台" }).click();
        await target.getByRole("main", { name: "DXTV 首页" }).waitFor({ timeout: 40000 });
        const dialog = target.locator(".ant-modal-wrap:visible").first();
        await dialog.waitFor({ timeout: 3000 }).catch(() => {});
        if (await dialog.isVisible()) {
            const later = dialog.getByRole("button", { name: /^稍\s*后$/ });
            if (!await later.isVisible()) throw new Error(`未预期的启动对话框：${await dialog.innerText()}`);
            await later.click();
        }
    };
    try {
        await page.goto(`${origin}/team`);
        await register(page, "browser-alice", "浏览器甲");
        await personal(page);
        const alice = await page.locator('meta[name="dxtv-personal-account"]').getAttribute("content");
        assert.match(alice, /^[a-f0-9]{32}$/);
        await page.getByRole("button", { name: "新建画布创作" }).click();
        await page.waitForURL(/\/canvas\/[^/?#]+/, { timeout: 40000 });
        const canvasPath = new URL(page.url()).pathname;
        const aliceCanvas = canvasPath.split("/").at(-1);
        const observeCommit = matchesDocument => observeResponse(page, response => {
            const request = response.request();
            if (request.method() !== "POST" || new URL(response.url()).pathname !== "/api/ops/canvas.document.commit" || !response.ok()) return false;
            const params = request.postDataJSON()?.params;
            return params?.canvasId === aliceCanvas && matchesDocument(params.document);
        });
        await page.getByTitle("点击修改画布名称").click();
        await page.getByLabel("画布名称").fill("甲的私有画布");
        const saved = observeCommit(document => document.title === "甲的私有画布");
        await page.getByLabel("画布名称").press("Enter");
        await saved;
        const aliceRead = await page.evaluate(async id => {
            const account = document.querySelector('meta[name="dxtv-personal-account"]').content;
            const response = await fetch(`/api/canvas-projects/${encodeURIComponent(id)}`, { headers: { "X-DXTV-Personal-Account": account } });
            return response.status;
        }, aliceCanvas);
        assert.equal(aliceRead, 200);

        const filename = "alice-personal-fixture.png";
        const isUploadedImage = node => node.type === "image" && node.title === filename
            && node.metadata?.storageKey && node.metadata?.assetId;
        const imageSaved = observeCommit(document => document.nodes.some(isUploadedImage));
        await uploadPng(page, filename);
        const imageCommit = await imageSaved;
        assert.equal((await imageCommit.json()).code, 0);
        const savedImage = imageCommit.request().postDataJSON().params.document.nodes.find(isUploadedImage);
        const { storageKey, assetId } = savedImage.metadata;

        const initialSource = await decodedImageSource(page, savedImage.id);
        await page.reload();
        // The personal web runtime restores IndexedDB media with a fresh object URL.
        const restoredSource = await decodedImageSource(page, savedImage.id);
        assert.match(restoredSource, /^blob:/);
        assert.notEqual(restoredSource, initialSource);

        const referencesUpload = node => node.type === "image" && node.metadata?.storageKey === storageKey && node.metadata?.assetId === assetId;
        await page.getByRole("button", { name: /^打开素材空间/ }).click();
        const inserted = observeCommit(document => document.nodes.filter(referencesUpload).length === 2);
        await trayImage(page, filename).click();
        assert.equal((await (await inserted).json()).code, 0);

        const staleTeam = await context.newPage();
        staleTeam.setDefaultTimeout(15000);
        await staleTeam.goto(`${origin}/team`);
        await staleTeam.getByRole("heading", { name: "你好，浏览器甲" }).waitFor();
        const other = await context.newPage();
        other.setDefaultTimeout(15000);
        other.on("pageerror", error => errors.push(error.message));
        await other.goto(`${origin}/team`);
        await other.getByRole("heading", { name: "你好，浏览器甲" }).waitFor();
        await other.getByRole("button", { name: "退出登录", exact: true }).click();
        await other.getByRole("heading", { name: "登录", exact: true }).waitFor();
        await register(other, "browser-bob", "浏览器乙");
        await staleTeam.getByLabel("新团队名称").fill("不能跨账号创建");
        await staleTeam.getByRole("button", { name: "创建团队", exact: true }).click();
        await staleTeam.getByText("账号已切换，请刷新页面", { exact: true }).waitFor();
        await staleTeam.getByRole("button", { name: "退出登录", exact: true }).click();
        await staleTeam.getByText("退出结果未确认，请重新登录后核对。", { exact: true }).waitFor();
        await personal(other);
        const bob = await other.locator('meta[name="dxtv-personal-account"]').getAttribute("content");
        assert.notEqual(alice, bob);
        const staleRead = await page.evaluate(async id => {
            const account = document.querySelector('meta[name="dxtv-personal-account"]').content;
            const response = await fetch(`/api/canvas-projects/${encodeURIComponent(id)}`, { headers: { "X-DXTV-Personal-Account": account } });
            return response.status;
        }, aliceCanvas);
        assert.equal(staleRead, 409);
        const foreignRead = await other.evaluate(async id => {
            const account = document.querySelector('meta[name="dxtv-personal-account"]').content;
            const response = await fetch(`/api/canvas-projects/${encodeURIComponent(id)}`, { headers: { "X-DXTV-Personal-Account": account } });
            return response.status;
        }, aliceCanvas);
        assert.equal(foreignRead, 404);
        assert.doesNotMatch(await other.locator("body").innerText(), /[¥￥]|API 成本|人民币/);
        await other.getByRole("button", { name: "新建画布创作" }).click();
        await other.waitForURL(/\/canvas\/[^/?#]+/, { timeout: 40000 });
        assert.notEqual(new URL(other.url()).pathname, canvasPath);
        const bobFilename = "bob-personal-fixture.png";
        await uploadPng(other, bobFilename);
        await other.getByRole("button", { name: /^打开素材空间/ }).click();
        await trayImage(other, bobFilename).waitFor();
        assert.equal(await trayImage(other, filename).count(), 0);
        await other.goto(`${origin}/team`);
        await other.getByRole("heading", { name: "你好，浏览器乙" }).waitFor();
        await other.getByRole("button", { name: "退出登录", exact: true }).click();
        await other.getByLabel("账号", { exact: true }).fill("browser-alice");
        await other.getByLabel("密码", { exact: true }).fill("fixture-password-123");
        await other.getByRole("button", { name: "登录", exact: true }).click();
        await other.getByRole("heading", { name: "你好，浏览器甲" }).waitFor();
        await personal(other);
        const restored = await other.evaluate(async id => {
            const account = document.querySelector('meta[name="dxtv-personal-account"]').content;
            const response = await fetch(`/api/canvas-projects/${encodeURIComponent(id)}`, { headers: { "X-DXTV-Personal-Account": account } });
            return { status: response.status, body: await response.json() };
        }, aliceCanvas);
        assert.equal(restored.status, 200);
        assert.equal(restored.body.data.project.title, "甲的私有画布");
        const restoredImages = restored.body.data.project.nodes.filter(referencesUpload);
        assert.equal(restoredImages.length, 2);
        assert.ok(restoredImages.some(node => node.id === savedImage.id));
        assert.equal(new Set(restoredImages.map(node => node.id)).size, 2);
        assert.deepEqual(errors, []);
    } finally {
        await context.close();
        await browser.close();
    }
});

const critiqueOrigin = process.env.PERSONAL_CRITIQUE_ORIGIN;

test("个人画布审美批改恢复已提交阶段并保存九阶段报告", { skip: !critiqueOrigin, timeout: 120000 }, async () => {
    assert.match(critiqueOrigin, /^http:\/\/127\.0\.0\.1:\d+$/);
    const browser = await chromium.launch({ headless: true, executablePath: process.env.PERSONAL_BROWSER || undefined });
    const context = await browser.newContext({ viewport: { width: 1440, height: 960 }, serviceWorkers: "block" });
    const launchToken = process.env.PERSONAL_CRITIQUE_LAUNCH_TOKEN;
    await context.addInitScript(config => {
        window.go = { main: { DesktopApp: { RuntimeConfig: async () => config } } };
    }, { baseURL: `${critiqueOrigin}/api`, launchToken, uiBootstrapToken: process.env.PERSONAL_CRITIQUE_UI_TOKEN });
    await context.route("**/*", route => {
        const url = new URL(route.request().url());
        if (url.origin !== critiqueOrigin || url.pathname === "/api/plugins/updates") return route.abort();
        return route.continue();
    });
    const page = await context.newPage();
    const errors = [], apiWrites = [], submitted = [];
    page.on("pageerror", error => errors.push(error.message));
    page.on("request", request => {
        const pathname = new URL(request.url()).pathname;
        if (!pathname.startsWith("/api/") || request.method() !== "POST") return;
        apiWrites.push(pathname);
        if (pathname === "/api/tasks") submitted.push(request.postDataJSON());
    });
    const api = async (pathname, options) => {
        const response = await context.request.fetch(critiqueOrigin + pathname, { ...options, maxRedirects: 0, headers: { "X-Desktop-Token": launchToken } });
        const body = await response.json();
        assert.ok(response.ok() && body.code === 0, `${pathname}: ${response.status()} ${body.msg}`);
        return body.data;
    };
    const canvasId = "personal-critique-fixture";
    const canvasApi = `/api/canvas-projects/${canvasId}`;
    try {
        const file = Buffer.from(process.env.PERSONAL_CRITIQUE_PNG, "base64");
        const { resource } = await api("/api/resources", { method: "POST", multipart: {
            kind: "image", width: "2", height: "2", file: { name: "critique-source.png", mimeType: "image/png", buffer: file },
        } });
        const content = `/api/resources/${resource.id}/file`;
        const storageKey = `resource:${resource.id}`;
        const assetId = "critique-source-asset";
        await api(`/api/assets/${assetId}`, { method: "PUT", data: { asset: {
            id: assetId, kind: "image", title: "合成输入图片", coverUrl: content, tags: [],
            data: { url: content, storageKey, width: 2, height: 2, bytes: file.length, mimeType: "image/png" },
        } } });
        await api(canvasApi, { method: "PUT", data: { project: {
            id: canvasId, title: "个人审美批改回归", revision: 0,
            nodes: [
                { id: "source", type: "image", title: "合成输入图片", position: { x: 100, y: 150 }, width: 240, height: 220, metadata: { status: "success", storageKey, assetId, content } },
                { id: "critique", type: "ai-art-critique", title: "审美批改", position: { x: 450, y: 150 }, width: 480, height: 380, metadata: {} },
            ],
            connections: [{ id: "edge", fromNodeId: "source", toNodeId: "critique" }],
        } } });
        await page.goto(`${critiqueOrigin}/plugins`);
        const later = page.getByRole("button", { name: /^稍\s*后$/ });
        if (await later.waitFor({ timeout: 3000 }).then(() => true, () => false)) await later.click();
        const activation = observeResponse(page, response => new URL(response.url()).pathname === "/api/plugins/ai-art-critique/activation" && response.request().method() === "PUT");
        await page.getByRole("switch", { name: "AI 审美批改，当前已停用，点击启用" }).click();
        assert.equal((await (await activation).json()).data.state.effectiveEnabled, true);
        await page.getByRole("switch", { name: "AI 审美批改，当前已启用，点击停用" }).waitFor();

        let lostOperation;
        let confirmedTask;
        let hiddenLookup = false;
        await page.route("**/api/tasks", async route => {
            if (route.request().method() !== "POST" || lostOperation) return route.continue();
            const { input, projectId } = route.request().postDataJSON();
            if (input.metadata.stage !== "analyze_art_scene") return route.continue();
            lostOperation = input.metadata.clientOperationId;
            assert.equal(projectId, canvasId);
            const { project } = await api(canvasApi);
            const checkpoint = project.nodes.find(node => node.id === "critique").metadata.artCritique;
            assert.equal(checkpoint.status, "running");
            assert.equal(checkpoint.lastRunId, input.metadata.runId);
            const accepted = await route.fetch({ maxRedirects: 0, maxRetries: 0 });
            assert.ok(accepted.ok(), `First stage returned ${accepted.status()} ${(await accepted.json()).msg}`);
            confirmedTask = (await accepted.json()).data.id;
            await route.abort("failed");
        });
        await page.route("**/api/tasks/by-operation/**", async route => {
            if (lostOperation && !hiddenLookup && decodeURIComponent(new URL(route.request().url()).pathname).endsWith(`/${lostOperation}`)) {
                hiddenLookup = true;
                return route.fulfill({ status: 503, json: { code: 503, msg: "Synthetic unavailable receipt" } });
            }
            return route.continue();
        });
        const media = observeResponse(page, response => new URL(response.url()).pathname === content && response.ok());
        await page.goto(`${critiqueOrigin}/canvas/${canvasId}`);
        const openCritique = () => page.getByRole("button", { name: "开始 AI 批改", exact: true }).click();
        await openCritique();
        const dialog = page.getByRole("dialog").filter({ hasText: "AI 审美批改" });
        await dialog.getByRole("button", { name: "开始批改", exact: true }).click();
        await dialog.getByText("分析失败", { exact: true }).waitFor();
        assert.ok(confirmedTask && hiddenLookup);
        assert.deepEqual(await (await media).body(), file);
        const waitForSavedState = async status => {
            const deadline = Date.now() + 20000;
            while (Date.now() < deadline) {
                const { project } = await api(canvasApi);
                const critique = project.nodes.find(node => node.id === "critique").metadata.artCritique;
                if (critique?.status === status) return critique;
                await delay(250);
            }
            assert.fail(`The canvas did not persist ${status}`);
        };
        const interrupted = await waitForSavedState("failed");
        assert.equal(lostOperation, `critique:${interrupted.lastRunId}:analyze_art_scene`);
        assert.equal(interrupted.stageTaskIds.analyze_art_scene, undefined);

        await page.reload();
        await openCritique();
        const recovered = observeResponse(page, response => decodeURIComponent(new URL(response.url()).pathname).endsWith(`/by-operation/${lostOperation}`) && response.ok());
        await dialog.getByRole("button", { name: "继续上次分析", exact: true }).click();
        assert.equal((await (await recovered).json()).data.id, confirmedTask);
        await dialog.getByText("分析完成", { exact: true }).waitFor({ timeout: 60000 });
        const state = await waitForSavedState("completed");
        assert.equal(state.lastRunId, interrupted.lastRunId);
        assert.equal(state.stageTaskIds.analyze_art_scene, confirmedTask);
        assert.deepEqual(state.report.pipelineWarnings ?? [], []);
        assert.deepEqual(state.report.verificationSummary, { checked: 2, confirmed: 1, uncertain: 1, rejected: 0 });
        const issue = state.report.issues.find(item => item.id === "i1");
        assert.equal(issue.targetSource, "model");
        assert.equal(issue.editPrompt, "只调整左侧布局并保留主体。");
        assert.equal(Object.keys(state.stageTaskIds).length, 9);
        assert.equal(new Set(Object.values(state.stageTaskIds)).size, 9);
        assert.equal(submitted.length, 9);
        assert.ok(apiWrites.every(path => !/^\/api\/(?:team\/|ai\/|creation-runs)/.test(path)), apiWrites.join("\n"));
        for (const request of submitted) {
            const { source, runId, stage, clientOperationId } = request.input.metadata;
            assert.equal(source, "art-critique");
            assert.equal(runId, state.lastRunId);
            assert.equal(clientOperationId, `critique:${runId}:${stage}`);
            assert.deepEqual(request.input.referenceImages, [{ storageKey }]);
            const task = await api(`/api/tasks/${state.stageTaskIds[stage]}`);
            assert.equal(task.type, "canvas_text");
            assert.equal(task.status, "succeeded");
            assert.equal(task.projectId, canvasId);
            assert.equal(task.clientOperationId, clientOperationId);
            assert.equal(JSON.parse(task.resultJson).toolCalls[0].function.name, stage);
        }
        assert.deepEqual(errors, []);
    } catch (error) {
        console.error({ apiWrites, errors, visibleText: await page.locator("body").innerText({ timeout: 3000 }).catch(() => "unavailable") });
        throw error;
    } finally {
        await context.close();
        await browser.close();
    }
});
