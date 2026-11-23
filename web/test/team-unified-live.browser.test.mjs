import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { chromium } from "playwright";

const origin = process.env.TEAM_UNIFIED_REAL_URL;

function observeResponse(page, predicate) {
    const result = page.waitForResponse(predicate);
    void result.catch(() => {});
    return result;
}

test("真实团队后端保存并重开完整画布", { skip: !origin, timeout: 150000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
    const page = await context.newPage();
    const errors = [];
    page.setDefaultTimeout(20000);
    page.on("pageerror", error => errors.push(error.message));
    await context.route("**/*", route => {
        const url = new URL(route.request().url());
        if (url.origin !== origin || url.pathname.startsWith("/api/team/generation/")) return route.abort();
        return route.continue();
    });
    try {
        await page.goto(`${origin}/team`);
        await page.getByRole("button", { name: "注册账号", exact: true }).click();
        await page.getByLabel("账号", { exact: true }).fill("canvas-fixture");
        await page.getByLabel("显示名称", { exact: true }).fill("画布测试");
        await page.getByLabel("密码", { exact: true }).fill("fixture-password-123");
        await page.getByRole("button", { name: "注册并登录", exact: true }).click();
        await page.getByLabel("新团队名称").fill("隔离团队");
        await page.getByRole("button", { name: "创建团队", exact: true }).click();
        await page.getByLabel("新画布名称").fill("初始团队画布");
        await page.getByRole("button", { name: "创建画布", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        const nodeSaved = observeResponse(page, response => response.request().method() === "PUT" && /\/api\/team\/canvases\/[^/]+$/.test(new URL(response.url()).pathname) && response.ok());
        await frame.getByRole("button", { name: "文本", exact: true }).click();
        assert.equal((await (await nodeSaved).json()).data.document.nodes[0].type, "text");
        const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=", "base64");
        const uploaded = observeResponse(page, response => response.request().method() === "POST" && new URL(response.url()).pathname === "/api/team/resources" && response.ok());
        const assetSaved = observeResponse(page, response => response.request().method() === "POST" && new URL(response.url()).pathname === "/api/team/assets" && response.ok());
        const imageSaved = observeResponse(page, response => {
            const request = response.request();
            if (request.method() !== "PUT" || !/\/api\/team\/canvases\/[^/]+$/.test(new URL(response.url()).pathname) || !response.ok()) return false;
            return request.postDataJSON()?.document?.nodes?.some(node => node.type === "image" && node.metadata?.storageKey?.startsWith("resource:"));
        });
        const upload = frame.getByRole("button", { name: "上传", exact: true });
        if (!(await upload.isVisible())) await frame.getByRole("button", { name: "添加节点", exact: true }).click();
        await upload.click();
        const uploadDialog = frame.getByRole("dialog").filter({ hasText: "添加素材" });
        await uploadDialog.locator('input[type="file"]').setInputFiles({ name: "team-fixture.png", mimeType: "image/png", buffer: png });
        await uploadDialog.getByRole("button", { name: /^添加到画布/ }).click();
        const resource = (await (await uploaded).json()).data;
        await assetSaved;
        const savedImage = (await (await imageSaved).json()).data.document.nodes.find(node => node.metadata?.storageKey === `resource:${resource.id}`);
        assert.ok(savedImage);
        assert.doesNotMatch(JSON.stringify(savedImage), /blob:/);
        await frame.locator(`[data-node-id="${savedImage.id}"] img`).first().waitFor();
        await frame.getByTitle("点击修改画布名称").click();
        await frame.getByLabel("画布名称", { exact: true }).fill("真实后端保存");
        const saved = observeResponse(page, response => response.request().method() === "PUT" && /\/api\/team\/canvases\/[^/]+$/.test(new URL(response.url()).pathname) && response.ok());
        await frame.getByLabel("画布名称", { exact: true }).press("Enter");
        const response = await saved;
        assert.equal((await response.json()).data.document.title, "真实后端保存");
        await frame.getByRole("button", { name: "打开画布菜单" }).click();
        await frame.getByRole("menuitem", { name: "返回团队" }).click();
        const downloaded = observeResponse(page, response => response.request().method() === "GET" && new URL(response.url()).pathname === `/api/team/resources/${resource.id}/file` && response.ok());
        await page.getByRole("listitem").filter({ hasText: "真实后端保存" }).getByRole("button", { name: "打开", exact: true }).click();
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        await frame.getByText("真实后端保存", { exact: true }).first().waitFor();
        assert.equal((await downloaded).request().headers().authorization.startsWith("Bearer "), true);
        const image = frame.locator(`[data-node-id="${savedImage.id}"] img`).first();
        await image.waitFor();
        assert.equal(await image.evaluate(element => element.complete && element.naturalWidth > 0 || new Promise(resolve => {
            element.addEventListener("load", () => resolve(element.naturalWidth > 0), { once: true });
            element.addEventListener("error", () => resolve(false), { once: true });
        })), true);
        const inserted = observeResponse(page, response => {
            const request = response.request();
            if (request.method() !== "PUT" || !/\/api\/team\/canvases\/[^/]+$/.test(new URL(response.url()).pathname) || !response.ok()) return false;
            return request.postDataJSON()?.document?.nodes?.filter(node => node.metadata?.storageKey === `resource:${resource.id}`).length >= 2;
        });
        await frame.getByRole("button", { name: /^打开素材空间/ }).click();
        await frame.locator('[data-canvas-asset-tray] button[data-canvas-asset-row][draggable="true"]').first().click();
        const insertedDocument = (await (await inserted).json()).data.document;
        assert.equal(insertedDocument.nodes.filter(node => node.metadata?.storageKey === `resource:${resource.id}`).length, 2);
        const dragged = observeResponse(page, response => {
            const request = response.request();
            if (request.method() !== "PUT" || !/\/api\/team\/canvases\/[^/]+$/.test(new URL(response.url()).pathname) || !response.ok()) return false;
            return request.postDataJSON()?.document?.nodes?.filter(node => node.metadata?.storageKey === `resource:${resource.id}`).length >= 3;
        });
        await frame.locator('[data-canvas-asset-tray] button[data-canvas-asset-row][draggable="true"]').first().dragTo(frame.locator('[data-canvas-viewport="true"]'), { targetPosition: { x: 700, y: 400 } });
        const draggedDocument = (await (await dragged).json()).data.document;
        assert.equal(draggedDocument.nodes.filter(node => node.metadata?.storageKey === `resource:${resource.id}`).length, 3);
        await frame.getByRole("button", { name: "收起素材空间" }).first().click();
        const historyResponse = observeResponse(page, response => response.request().method() === "GET" && /\/api\/team\/canvases\/[^/]+\/history$/.test(new URL(response.url()).pathname) && response.ok());
        await frame.getByRole("button", { name: "版本记录", exact: true }).click();
        assert.ok((await (await historyResponse).json()).data.snapshots.length > 0);
        await frame.locator(".canvas-version-item").first().click();
        await frame.getByRole("button", { name: "恢复此版本", exact: true }).click();
        await frame.getByRole("dialog").getByRole("button", { name: "恢复此版本", exact: true }).click();
        await frame.getByText("初始团队画布", { exact: true }).first().waitFor();
        assert.doesNotMatch(await frame.locator("body").innerText(), /[¥￥]|API 成本|人民币/);
        assert.deepEqual(errors, []);
    } finally {
        await context.close();
        await browser.close();
    }
});

test("嵌套背板在团队画布中自动保存折叠和层级", { skip: !origin, timeout: 120000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, serviceWorkers: "block" });
    const page = await context.newPage();
    const errors = [];
    page.on("pageerror", error => errors.push(error.message));
    const nodes = [
        { id: "note", type: "text", title: "内层文本", parentId: "inner", position: { x: 205, y: 225 }, width: 180, height: 120 },
        { id: "inner", type: "frame", title: "内层背板", parentId: "outer", position: { x: 155, y: 155 }, width: 340, height: 265 },
        { id: "outer", type: "frame", title: "外层背板", position: { x: 75, y: 70 }, width: 570, height: 430 },
    ];
    const connections = [{ id: "nested-edge", fromNodeId: "note", toNodeId: "external" }];
    nodes.push({ id: "external", type: "text", title: "外部文本", position: { x: 720, y: 180 }, width: 170, height: 110 });
    await context.route("**/*", async route => {
        const request = route.request();
        const url = new URL(request.url());
        if (url.origin !== origin || url.pathname.startsWith("/api/team/generation/")) return route.abort();
        if (request.method() === "POST" && url.pathname === "/api/team/canvases") {
            const { document } = request.postDataJSON();
            return route.continue({ postData: JSON.stringify({ document: { ...document, nodes, connections } }) });
        }
        return route.continue();
    });
    try {
        await page.goto(`${origin}/team`);
        await page.getByRole("button", { name: "注册账号", exact: true }).click();
        await page.getByLabel("账号", { exact: true }).fill("nested-owner");
        await page.getByLabel("显示名称", { exact: true }).fill("分组测试");
        await page.getByLabel("密码", { exact: true }).fill("fixture-password-123");
        await page.getByRole("button", { name: "注册并登录", exact: true }).click();
        await page.getByLabel("新团队名称").fill("隔离分组团队");
        await page.getByRole("button", { name: "创建团队", exact: true }).click();
        await page.getByLabel("新画布名称").fill("嵌套分组保存");
        await page.getByRole("button", { name: "创建画布", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        const inner = frame.locator('[data-node-id="inner"]');
        const note = frame.locator('[data-node-id="note"]');
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        await note.waitFor();
        const saved = observeResponse(page, response => {
            const request = response.request();
            return request.method() === "PUT" && /\/api\/team\/canvases\/[^/]+$/.test(new URL(response.url()).pathname)
                && response.ok() && request.postDataJSON()?.document?.nodes?.some(node => node.id === "inner" && node.metadata?.frame?.collapsed);
        });
        await inner.getByRole("button", { name: "折叠背板" }).click();
        const { document } = (await (await saved).json()).data;
        assert.equal(document.nodes.find(node => node.id === "inner").parentId, "outer");
        assert.deepEqual(document.nodes.find(node => node.id === "note").position, { x: 205, y: 225 });
        assert.equal(document.nodes.find(node => node.id === "note").parentId, "inner");
        assert.deepEqual(document.connections, connections);
        await note.waitFor({ state: "hidden" });
        await frame.getByRole("button", { name: "打开画布菜单" }).click();
        await frame.getByRole("menuitem", { name: "返回团队" }).click();
        await page.locator('iframe[title="团队画布"]').waitFor({ state: "detached" });
        await page.getByRole("listitem").filter({ hasText: "嵌套分组保存" }).getByRole("button", { name: "打开", exact: true }).click();
        await inner.getByRole("button", { name: "展开背板" }).click();
        await note.waitFor({ state: "visible" });
        assert.deepEqual(errors, []);
    } finally {
        await context.close();
        await browser.close();
    }
});

test("两位成员共享完整画布并同步各自的修改", { skip: !origin, timeout: 150000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const contexts = [];
    const errors = [];
    let gate;
    const createPage = async () => {
        const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
        contexts.push(context);
        await context.route("**/*", async route => {
            const request = route.request();
            const url = new URL(request.url());
            if (url.origin !== origin || url.pathname.startsWith("/api/team/generation/")) return route.abort();
            if (gate && request.method() === "PUT" && /^\/api\/team\/canvases\/[^/]+$/.test(url.pathname)) {
                const current = gate;
                current.documents.push(request.postDataJSON().document);
                if (current.documents.length === 2) {
                    gate = undefined;
                    current.release();
                }
                await current.ready;
            }
            return route.continue();
        });
        const page = await context.newPage();
        page.setDefaultTimeout(20000);
        page.on("pageerror", error => errors.push(error.message));
        return page;
    };
    const savedNode = async (page, frame, knownIds) => {
        const saved = page.waitForResponse(response => {
            const request = response.request();
            return request.method() === "PUT" && /^\/api\/team\/canvases\/[^/]+$/.test(new URL(response.url()).pathname)
                && response.ok() && request.postDataJSON()?.document?.nodes?.some(node => !knownIds.has(node.id));
        });
        await frame.getByRole("button", { name: "文本", exact: true }).click();
        const nodes = (await (await saved).json()).data.document.nodes;
        return nodes.find(node => !knownIds.has(node.id)).id;
    };
    try {
        const owner = await createPage();
        await owner.goto(`${origin}/team`);
        await owner.getByRole("button", { name: "注册账号", exact: true }).click();
        await owner.getByLabel("账号", { exact: true }).fill("collab-owner");
        await owner.getByLabel("显示名称", { exact: true }).fill("协作创建者");
        await owner.getByLabel("密码", { exact: true }).fill("fixture-password-123");
        await owner.getByRole("button", { name: "注册并登录", exact: true }).click();
        await owner.getByLabel("新团队名称").fill("多人画布团队");
        await owner.getByRole("button", { name: "创建团队", exact: true }).click();
        await owner.getByRole("button", { name: "创建邀请码", exact: true }).click();
        const invitation = await owner.getByLabel("邀请码", { exact: true }).inputValue();
        assert.ok(invitation.length > 30);
        await owner.getByLabel("新画布名称").fill("多人共享画布");
        await owner.getByRole("button", { name: "创建画布", exact: true }).click();
        const ownerFrame = owner.frameLocator('iframe[title="团队画布"]');
        await ownerFrame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });

        const member = await createPage();
        await member.goto(`${origin}/team`);
        await member.getByRole("button", { name: "直接用邀请码加入", exact: true }).click();
        await member.getByLabel("邀请码", { exact: true }).fill(invitation);
        await member.getByLabel("成员账号", { exact: true }).fill("collab-member");
        await member.getByLabel("显示名称", { exact: true }).fill("协作成员");
        await member.getByLabel("密码", { exact: true }).fill("fixture-password-123");
        await member.getByRole("button", { name: "加入团队", exact: true }).click();
        await member.getByRole("listitem").filter({ hasText: "多人共享画布" }).getByRole("button", { name: "打开", exact: true }).click();
        const memberFrame = member.frameLocator('iframe[title="团队画布"]');
        await memberFrame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });

        const first = await savedNode(owner, ownerFrame, new Set());
        await memberFrame.locator(`[data-node-id="${first}"]`).waitFor({ state: "attached", timeout: 20000 });
        const second = await savedNode(member, memberFrame, new Set([first]));
        await ownerFrame.locator(`[data-node-id="${second}"]`).waitFor({ state: "attached", timeout: 20000 });

        const ready = {};
        ready.ready = new Promise(resolve => { ready.release = resolve; });
        ready.documents = [];
        gate = ready;
        await Promise.all([
            ownerFrame.getByRole("button", { name: "文本", exact: true }).click(),
            memberFrame.getByRole("button", { name: "文本", exact: true }).click(),
        ]);
        await new Promise((resolve, reject) => {
            const timer = setTimeout(() => reject(new Error("两位成员的并发保存没有同时发出")), 20000);
            ready.ready.then(() => { clearTimeout(timer); resolve(); });
        });
        const base = new Set([first, second]);
        const additions = ready.documents.map(document => document.nodes.find(node => !base.has(node.id))?.id);
        assert.equal(new Set(additions).size, 2);
        assert.ok(additions.every(Boolean));
        for (const id of additions) {
            await ownerFrame.locator(`[data-node-id="${id}"]`).waitFor({ state: "attached", timeout: 30000 });
            await memberFrame.locator(`[data-node-id="${id}"]`).waitFor({ state: "attached", timeout: 30000 });
        }
        await memberFrame.getByRole("button", { name: "打开画布菜单" }).click();
        await memberFrame.getByRole("menuitem", { name: "返回团队" }).click();
        await member.locator('iframe[title="团队画布"]').waitFor({ state: "detached", timeout: 30000 });
        await member.getByRole("listitem").filter({ hasText: "多人共享画布" }).getByRole("button", { name: "打开", exact: true }).click();
        await memberFrame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        for (const id of [first, second, ...additions]) {
            await memberFrame.locator(`[data-node-id="${id}"]`).waitFor({ state: "attached", timeout: 20000 });
        }

        await Promise.all([
            ownerFrame.getByTitle("点击修改画布名称").click(),
            memberFrame.getByTitle("点击修改画布名称").click(),
        ]);
        await Promise.all([
            ownerFrame.getByLabel("画布名称", { exact: true }).fill("创建者的名称"),
            memberFrame.getByLabel("画布名称", { exact: true }).fill("成员的名称"),
        ]);
        const conflictGate = {};
        conflictGate.ready = new Promise(resolve => { conflictGate.release = resolve; });
        conflictGate.documents = [];
        gate = conflictGate;
        const waitForRename = (page, title) => page.waitForResponse(response => {
            const request = response.request();
            return request.method() === "PUT" && /^\/api\/team\/canvases\/[^/]+$/.test(new URL(response.url()).pathname)
                && request.postDataJSON()?.document?.title === title;
        });
        const ownerSave = waitForRename(owner, "创建者的名称");
        const memberSave = waitForRename(member, "成员的名称");
        await Promise.all([
            ownerFrame.getByLabel("画布名称", { exact: true }).press("Enter"),
            memberFrame.getByLabel("画布名称", { exact: true }).press("Enter"),
        ]);
        const responses = await Promise.all([ownerSave, memberSave]);
        assert.deepEqual(responses.map(response => response.status()).sort(), [200, 409]);
        const loserFrame = responses[0].status() === 409 ? ownerFrame : memberFrame;
        const loserTitle = responses[0].status() === 409 ? "创建者的名称" : "成员的名称";
        await loserFrame.getByText("版本冲突 · 未保存", { exact: true }).first().waitFor({ timeout: 20000 });
        await loserFrame.getByText(loserTitle, { exact: true }).first().waitFor({ timeout: 20000 });
        assert.deepEqual(errors, []);
    } finally {
        gate?.release();
        await Promise.all(contexts.map(context => context.close()));
        await browser.close();
    }
});

const timelineClip = process.env.TEAM_TIMELINE_SYNTHETIC_CLIP;

test("团队时间线保存后用实际渲染计划和浏览器编码导出", { skip: !origin || !timelineClip, timeout: 120_000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1440, height: 1000 }, serviceWorkers: "block", acceptDownloads: true });
    const page = await context.newPage();
    const errors = [];
    page.on("pageerror", error => errors.push(error.message));
    page.setDefaultTimeout(20000);
    await context.route("**/*", route => new URL(route.request().url()).origin === origin ? route.continue() : route.abort());
    const canvasSave = (predicate) => observeResponse(page, response => {
        const request = response.request();
        return request.method() === "PUT" && /^\/api\/team\/canvases\/[^/]+$/.test(new URL(response.url()).pathname)
            && response.ok() && predicate(request.postDataJSON()?.document);
    });
    try {
        await page.goto(`${origin}/team`);
        await page.getByRole("button", { name: "注册账号", exact: true }).click();
        await page.getByLabel("账号", { exact: true }).fill("timeline-export-fixture");
        await page.getByLabel("显示名称", { exact: true }).fill("成片验收");
        await page.getByLabel("密码", { exact: true }).fill("fixture-password-123");
        await page.getByRole("button", { name: "注册并登录", exact: true }).click();
        await page.getByLabel("新团队名称").fill("时间线隔离团队");
        await page.getByRole("button", { name: "创建团队", exact: true }).click();
        await page.getByLabel("新画布名称").fill("团队成片验收");
        await page.getByRole("button", { name: "创建画布", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60_000 });
        const upload = frame.getByRole("button", { name: "上传", exact: true });
        if (!(await upload.isVisible())) await frame.getByRole("button", { name: "添加节点", exact: true }).click();
        await upload.click();
        const uploadDialog = frame.getByRole("dialog").filter({ hasText: "添加素材" });
        const videoSaved = canvasSave(document => document?.nodes.some(node => node.type === "video" && node.metadata?.storageKey?.startsWith("resource:")));
        await uploadDialog.locator('input[type="file"]').setInputFiles(timelineClip);
        await uploadDialog.getByRole("button", { name: /^添加到画布/ }).click();
        const { document } = (await (await videoSaved).json()).data;
        const video = document.nodes.find(node => node.type === "video");
        const tile = frame.locator(`[data-node-id="${video.id}"]`);
        const openTimeline = async () => {
            await tile.click();
            await frame.getByRole("button", { name: /进入剪辑|时间线编辑/ }).click();
        };
        await openTimeline();
        const timeline = frame.getByRole("dialog").filter({ hasText: "多轨时间线" });
        const timelineSaved = canvasSave(value => value?.timeline?.clips?.some(clip => clip.nodeId === video.id));
        await timeline.getByRole("button", { name: "保存", exact: true }).click();
        assert.ok((await (await timelineSaved).json()).data.document.timeline.clips.length > 0);
        await timeline.waitFor({ state: "hidden" });
        await openTimeline();
        const plan = observeResponse(page, response => response.request().method() === "POST" && new URL(response.url()).pathname === "/api/team/timeline/render-plan" && response.ok());
        const download = page.waitForEvent("download", { timeout: 60_000 });
        void download.catch(() => {});
        await timeline.getByRole("button", { name: "导出成片", exact: true }).click();
        assert.match((await plan).request().headers().authorization, /^Bearer /);
        const output = await download;
        assert.match(output.suggestedFilename(), /\.mp4$/);
        const bytes = await readFile(await output.path());
        assert.ok(bytes.length > 1024);
        assert.equal(bytes.subarray(4, 8).toString(), "ftyp");
        assert.deepEqual(errors, []);
    } finally {
        await context.close();
        await browser.close();
    }
});
