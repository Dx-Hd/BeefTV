import { test } from "node:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { chromium } from "playwright";
import { strFromU8, unzipSync } from "fflate";

const origin = process.env.TEAM_UNIFIED_FIXTURE_URL;

function uploadedBytes(request) {
    const boundary = request.headers()["content-type"]?.match(/boundary=(?:"([^"]+)"|([^;]+))/)?.slice(1).find(Boolean);
    const body = request.postDataBuffer();
    assert.ok(boundary && body);
    const start = body.indexOf(Buffer.from("\r\n\r\n")) + 4;
    const end = body.indexOf(Buffer.from(`\r\n--${boundary}`), start);
    assert.ok(start >= 4 && end >= start);
    return body.subarray(start, end);
}

test("团队完整画布绘图在成员间保存、冲突和刷新时保留草稿", { skip: origin !== "http://127.0.0.1:4318", timeout: 180000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const contexts = [];
    const calls = [];
    const errors = [];
    const resources = new Map();
    const uploadIds = new Map();
    let drawing;
    let drawingWriteFailure = false;
    let canvas = {
        id: "drawing-canvas", title: "团队绘图画布", revision: 1,
        createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z",
        nodes: [{ id: "drawing-node", type: "drawing", title: "团队绘图", position: { x: 80, y: 80 }, width: 440, height: 300, metadata: { drawingId: "sketch", drawingEngine: "excalidraw", drawingRevision: 0, drawingShapeCount: 0, drawingPageCount: 1 } }],
        connections: [],
    };
    const members = {
        first: { id: "first", teamId: "drawing-team", login: "first", displayName: "编辑一", role: "editor", active: true },
        second: { id: "second", teamId: "drawing-team", login: "second", displayName: "编辑二", role: "editor", active: true },
        viewer: { id: "viewer", teamId: "drawing-team", login: "viewer", displayName: "查看成员", role: "viewer", active: true },
        outsider: { id: "outsider", teamId: "other-team", login: "outsider", displayName: "其他团队", role: "editor", active: true },
    };
    async function open(memberName) {
        const member = members[memberName];
        const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
        contexts.push(context);
        await context.routeWebSocket("**/*", socket => socket.close());
        const page = await context.newPage();
        page.setDefaultTimeout(20000);
        page.on("pageerror", error => errors.push(`${memberName}: ${error.message}`));
        await context.route("**/*", async route => {
            const request = route.request();
            const url = new URL(request.url());
            if (url.origin !== origin) return route.abort();
            if (!url.pathname.startsWith("/api/")) return route.continue();
            assert.equal(url.search.includes(`fixture-${memberName}`), false);
            calls.push(`${memberName} ${request.method()} ${url.pathname}`);
            const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
            const fail = (status, msg) => route.fulfill({ status, json: { code: status, data: null, msg, reason: status === 409 ? "conflict" : undefined } });
            if (url.pathname === "/api/team/account/me") return fail(401, "请登录账号");
            if (url.pathname === "/api/team/login") return reply({ member, session: `fixture-${memberName}` });
            assert.equal(request.headers().authorization, `Bearer fixture-${memberName}`);
            if (url.pathname === "/api/team/me") return reply(member);
            if (url.pathname === "/api/team/points") return reply({ account: { balance: 100 }, events: [] });
            if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/point-rates", "/api/team/image-point-rates", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
            if (["/api/team/models", "/api/team/text-models"].includes(url.pathname)) return reply({ models: [] });
            if (url.pathname === "/api/team/canvas-workflows") return reply({ workflows: [] });
            if (url.pathname === "/api/team/canvases" && request.method() === "GET") return reply(memberName === "outsider" ? [] : [canvas]);
            if (url.pathname === "/api/team/canvases/drawing-canvas/revision") return memberName === "outsider" ? fail(404, "画布不存在") : reply({ revision: canvas.revision });
            if (url.pathname === "/api/team/canvases/drawing-canvas") {
                if (memberName === "outsider") return fail(404, "画布不存在");
                if (request.method() === "GET") return reply(canvas);
                if (request.method() === "PUT") {
                    if (member.role === "viewer") return fail(403, "只读");
                    const body = request.postDataJSON();
                    if (body.revision !== canvas.revision) return fail(409, "画布版本冲突");
                    canvas = { ...canvas, ...body.document, revision: canvas.revision + 1 };
                    return reply({ document: canvas });
                }
            }
            if (url.pathname === "/api/team/resources" && request.method() === "GET") return reply([]);
            if (url.pathname === "/api/team/resources" && request.method() === "POST") {
                if (member.role === "viewer") return fail(403, "只读");
                const data = uploadedBytes(request);
                const key = request.headers()["x-idempotency-key"];
                assert.match(key, /^canvas-drawing-(preview|render):sha256:/);
                let id = uploadIds.get(key);
                if (!id) { id = `drawing-resource-${uploadIds.size + 1}`; uploadIds.set(key, id); resources.set(id, data); }
                const bytes = resources.get(id);
                assert.deepEqual(bytes, data);
                return reply({ id, kind: "image", status: "ready", mimeType: "image/png", size: bytes.length, width: 8, height: 8, durationMs: 0, createdAt: "2026-01-01T00:00:00.000Z" });
            }
            const resource = url.pathname.match(/^\/api\/team\/resources\/([^/]+)\/file$/);
            if (resource && request.method() === "GET") {
                const bytes = resources.get(resource[1]);
                if (!bytes || memberName === "outsider") return fail(404, "资源不存在");
                return route.fulfill({ status: 200, contentType: "image/png", body: bytes });
            }
            if (url.pathname === "/api/team/canvases/drawing-canvas/drawings/sketch") {
                if (memberName === "outsider") return fail(404, "画布不存在");
                if (request.method() === "GET") return drawing ? reply({ drawing }) : fail(404, "绘图不存在");
                if (member.role === "viewer") return fail(403, "只读");
                if (request.method() === "DELETE") return fail(409, "团队绘图暂不能删除");
                if (request.method() === "PUT") {
                    const input = request.postDataJSON().drawing;
                    if (drawingWriteFailure) return fail(503, "模拟写入失败");
                    if (input.revision !== (drawing?.revision || 0)) return fail(409, "绘图已被其他成员修改");
                    drawing = { ...input, revision: input.revision + 1, createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z" };
                    return reply({ drawing });
                }
            }
            return fail(404, "未配置的测试接口");
        });
        await page.goto(`${origin}/team.html`);
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill(member.teamId);
        await page.getByLabel("成员账号").fill(memberName);
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        if (memberName === "outsider") return { page, context };
        await page.getByRole("listitem").filter({ hasText: "团队绘图画布" }).getByRole("button", { name: "打开", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator('[data-node-id="drawing-node"]').waitFor({ timeout: 90000 });
        return { page, frame, context };
    }
    async function editor(instance) {
        await instance.frame.locator('[data-node-id="drawing-node"]').dblclick();
        const save = instance.frame.getByRole("button", { name: "保存绘图", exact: true });
        await save.waitFor({ timeout: 90000 });
        await instance.frame.locator(".excalidraw canvas.interactive").waitFor({ timeout: 90000 });
        await instance.frame.locator('button:not([disabled])').filter({ hasText: "保存绘图" }).waitFor({ timeout: 90000 });
        return save;
    }
    async function draw(instance, offset) {
        const tool = instance.frame.getByTestId("toolbar-freedraw");
        await tool.locator("..").click();
        assert.equal(await tool.isChecked(), true);
        const target = instance.frame.locator(".excalidraw canvas.interactive");
        const box = await target.boundingBox();
        assert.ok(box);
        const x = box.x + box.width / 2 + offset;
        const y = box.y + box.height / 2 + offset;
        await instance.page.mouse.move(x, y);
        await instance.page.mouse.down();
        await instance.page.mouse.move(x + 50, y + 30, { steps: 8 });
        await instance.page.mouse.up();
    }
    try {
        const first = await open("first");
        const firstFrame = await (await first.page.locator('iframe[title="团队画布"]').elementHandle()).contentFrame();
        assert.ok(firstFrame);
        const lockName = `team-drawing:${JSON.stringify(["drawing-team", "drawing-canvas"])}`;
        await firstFrame.waitForFunction(async name => !(await navigator.locks.query()).held.some(lock => lock.name === name), lockName);
        const locked = await first.frame.locator("body").evaluate((_element, name) => new Promise(resolve => {
            void navigator.locks.request(name, { mode: "exclusive", ifAvailable: true }, lock => {
                if (!lock) { resolve(false); return; }
                return new Promise(release => { window.__releaseTestExport = release; resolve(true); });
            }).catch(() => resolve(false));
        }), lockName);
        assert.equal(locked, true);
        await first.frame.locator('[data-node-id="drawing-node"]').dblclick();
        await first.frame.getByRole("alert").filter({ hasText: "绘图正在导出，请稍后重试" }).waitFor({ state: "visible" });
        assert.equal(await first.frame.locator(".excalidraw canvas.interactive").count(), 0);
        await first.frame.locator("body").evaluate(() => window.__releaseTestExport());
        await first.frame.getByRole("button", { name: "关闭绘图编辑器" }).click();
        await first.frame.getByRole("button", { name: "关闭绘图编辑器" }).waitFor({ state: "hidden" });
        const firstSave = await editor(first);
        const exportBlocked = await first.frame.locator("body").evaluate((_element, name) => navigator.locks.request(name, { mode: "exclusive", ifAvailable: true }, lock => !lock), lockName);
        assert.equal(exportBlocked, true);
        await draw(first, 0);
        drawingWriteFailure = true;
        await firstSave.click();
        const saveError = first.frame.getByRole("alert").filter({ hasText: "绘图保存失败" });
        await saveError.waitFor({ state: "visible" });
        assert.match(await saveError.innerText(), /模拟写入失败/);
        const failedDraft = await first.frame.locator("body").evaluate(async () => {
            const storage = await import("/src/lib/canvas/canvas-drawing-storage.ts");
            return storage.peekCanvasDrawingCacheForTests("drawing-canvas", "sketch", "team-workspace-v1:drawing-team:first:editor");
        });
        assert.ok(failedDraft?.draft?.document.snapshot.elements.length > 0);
        assert.equal(drawing, undefined);
        drawingWriteFailure = false;
        const created = first.page.waitForResponse(response => response.request().method() === "PUT" && new URL(response.url()).pathname.endsWith("/drawings/sketch"));
        await firstSave.click();
        assert.equal((await created).status(), 200);
        await saveError.waitFor({ state: "hidden" });
        assert.equal(drawing.revision, 1);
        assert.ok(drawing.snapshot.elements.length > 0);
        assert.ok(drawing.previewResourceId && drawing.render.resourceId);
        assert.equal(drawing.render.storageKey, `resource:${drawing.render.resourceId}`);

        const second = await open("second");
        const secondSave = await editor(second);
        await draw(first, 45);
        const advanced = first.page.waitForResponse(response => response.request().method() === "PUT" && new URL(response.url()).pathname.endsWith("/drawings/sketch"));
        const advancedCanvas = first.page.waitForResponse(response => {
            const request = response.request();
            if (request.method() !== "PUT" || new URL(response.url()).pathname !== "/api/team/canvases/drawing-canvas" || !response.ok()) return false;
            const nodes = request.postDataJSON().document?.nodes;
            return Array.isArray(nodes) && nodes.some(node => node.metadata?.drawingRevision === 2);
        });
        await firstSave.click();
        assert.equal((await advanced).status(), 200);
        await advancedCanvas;
        assert.equal(drawing.revision, 2);
        const firstSnapshot = JSON.stringify(drawing.snapshot);
        await draw(second, -45);
        await secondSave.click();
        const conflictError = second.frame.getByRole("alert").filter({ hasText: "绘图保存失败" });
        await conflictError.waitFor({ state: "visible" });
        assert.match(await conflictError.innerText(), /绘图已被其他成员修改/);
        assert.equal(JSON.stringify(drawing.snapshot), firstSnapshot);
        const savedDraft = await second.frame.locator("body").evaluate(async () => {
            const storage = await import("/src/lib/canvas/canvas-drawing-storage.ts");
            return storage.peekCanvasDrawingCacheForTests("drawing-canvas", "sketch", "team-workspace-v1:drawing-team:second:editor");
        });
        assert.ok(savedDraft?.draft?.conflict);
        assert.ok(savedDraft.draft.document.snapshot.elements.length > 0);
        assert.notEqual(JSON.stringify(savedDraft.draft.document.snapshot), firstSnapshot);
        await second.page.locator('iframe[title="团队画布"]').evaluate(element => { element.src = element.src; });
        await second.frame.locator('[data-node-id="drawing-node"]').waitFor({ timeout: 90000 });
        await editor(second);
        await second.frame.getByText("有未保存的修改", { exact: true }).waitFor();
        const before = calls.filter(call => call === "second PUT /api/team/canvases/drawing-canvas/drawings/sketch").length;
        await second.frame.getByRole("button", { name: "保存绘图", exact: true }).click();
        await second.frame.getByRole("alert").filter({ hasText: "绘图已被其他成员修改" }).waitFor({ state: "visible" });
        assert.equal(calls.filter(call => call === "second PUT /api/team/canvases/drawing-canvas/drawings/sketch").length, before);
        assert.equal(JSON.stringify(drawing.snapshot), firstSnapshot);
        await second.page.locator('iframe[title="团队画布"]').evaluate(element => { element.src = element.src; });
        await second.frame.locator('[data-node-id="drawing-node"]').waitFor({ timeout: 90000 });
        const conflictedDownloads = [];
        second.page.on("download", download => conflictedDownloads.push(download));
        await second.frame.getByRole("button", { name: "打开画布菜单" }).click();
        await second.frame.getByRole("menuitem", { name: "导出当前画布" }).click();
        await second.frame.getByRole("alert").filter({ hasText: "画板存在未保存的本地草稿或待处理操作" }).waitFor({ state: "visible" });
        assert.equal(conflictedDownloads.length, 0);
        assert.equal(JSON.stringify(drawing.snapshot), firstSnapshot);

        const viewer = await open("viewer");
        const image = viewer.frame.locator('[data-node-id="drawing-node"] img[alt="绘图预览"]');
        await image.waitFor({ timeout: 90000 });
        assert.match(await image.getAttribute("src"), /^blob:/);
        await viewer.frame.locator('[data-node-id="drawing-node"]').dblclick();
        assert.equal(await viewer.frame.getByRole("button", { name: "保存绘图", exact: true }).count(), 0);
        const forbidden = await viewer.frame.locator("body").evaluate(async () => {
            const response = await fetch("/api/team/canvases/drawing-canvas/drawings/sketch", { method: "PUT", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ drawing: { drawingId: "sketch", revision: 2 } }) });
            return response.status;
        });
        assert.equal(forbidden, 403);
        const outsider = await open("outsider");
        const crossTeam = await outsider.page.evaluate(async () => {
            const response = await fetch("/api/team/canvases/drawing-canvas/drawings/sketch", { headers: { Authorization: "Bearer fixture-outsider" } });
            return response.status;
        });
        assert.equal(crossTeam, 404);
        assert.ok(calls.some(call => call === "viewer GET /api/team/resources/" + drawing.previewResourceId + "/file"));
        assert.deepEqual(errors, []);
    } catch (error) {
        const frames = await Promise.all(contexts.flatMap(context => context.pages()).map(async page => {
            const frame = page.frames().find(item => item.url().includes("editor=1"));
            return frame ? { text: (await frame.locator("body").innerText()).slice(0, 1500), state: await frame.evaluate(async () => {
                const session = (await import("/src/services/team-canvas-session.ts")).getTeamCanvasSession();
                return JSON.stringify({ locks: await navigator.locks.query(), session: session && { canvasId: session.canvasId, teamId: session.auth.member.teamId }, modules: performance.getEntriesByType("resource").map(item => item.name).filter(name => /canvas-drawing-(?:editor-modal|guard|io)/.test(name)) });
            }) } : null;
        }));
        console.error({ calls, errors, frames, drawing: drawing ? { revision: drawing.revision, shapeCount: drawing.shapeCount } : null });
        throw error;
    } finally {
        await Promise.all(contexts.map(context => context.close()));
        await browser.close();
    }
});

test("团队画布菜单在绘图编辑或保存中阻断导出，关闭后下载完整备份", { skip: origin !== "http://127.0.0.1:4318", timeout: 180000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, acceptDownloads: true, serviceWorkers: "block" });
    await context.routeWebSocket("**/*", socket => socket.close());
    const calls = [];
    const errors = [];
    const resources = new Map();
    const uploadIds = new Map();
    const downloads = [];
    let drawing;
    let releaseWrite;
    const writeGate = new Promise(resolve => { releaseWrite = resolve; });
    let holdWrite = true;
    let canvas = {
        id: "export-drawing-canvas", title: "绘图导出画布", revision: 1,
        createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z",
        nodes: [{ id: "drawing-node", type: "drawing", title: "导出绘图", position: { x: 80, y: 80 }, width: 440, height: 300, metadata: { drawingId: "sketch", drawingEngine: "excalidraw", drawingRevision: 0, drawingShapeCount: 0, drawingPageCount: 1 } }],
        connections: [],
    };
    const members = {
        editor: { id: "export-editor", teamId: "export-team", login: "editor", displayName: "编辑成员", role: "editor", active: true },
        viewer: { id: "export-viewer", teamId: "export-team", login: "viewer", displayName: "查看成员", role: "viewer", active: true },
    };
    async function open(memberName) {
        const member = members[memberName];
        const page = await context.newPage();
        page.setDefaultTimeout(20000);
        page.on("download", download => downloads.push(download));
        page.on("pageerror", error => errors.push(`${memberName}: ${error.message}`));
        await page.route("**/*", async route => {
            const request = route.request();
            const url = new URL(request.url());
            if (url.origin !== origin) return route.abort();
            if (!url.pathname.startsWith("/api/")) return route.continue();
            calls.push(`${memberName} ${request.method()} ${url.pathname}`);
            const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
            const fail = (status, msg) => route.fulfill({ status, json: { code: status, data: null, msg } });
            if (url.pathname === "/api/team/account/me") return fail(401, "请登录账号");
            if (url.pathname === "/api/team/login") return reply({ member, session: `export-${memberName}` });
            assert.equal(request.headers().authorization, `Bearer export-${memberName}`);
            if (url.pathname === "/api/team/me") return reply(member);
            if (url.pathname === "/api/team/points") return reply({ account: { balance: 100 }, events: [] });
            if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/point-rates", "/api/team/image-point-rates", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
            if (["/api/team/models", "/api/team/text-models"].includes(url.pathname)) return reply({ models: [] });
            if (url.pathname === "/api/team/canvas-workflows") return reply({ workflows: [] });
            if (url.pathname === "/api/team/canvases") return reply([canvas]);
            if (url.pathname === "/api/team/canvases/export-drawing-canvas/revision") return reply({ revision: canvas.revision });
            if (url.pathname === "/api/team/canvases/export-drawing-canvas") {
                if (request.method() === "GET") return reply(canvas);
                if (request.method() === "PUT") {
                    assert.equal(member.role, "editor");
                    const body = request.postDataJSON();
                    if (body.revision !== canvas.revision) return fail(409, "画布版本冲突");
                    canvas = { ...canvas, ...body.document, revision: canvas.revision + 1 };
                    return reply({ document: canvas });
                }
            }
            if (url.pathname === "/api/team/canvases/export-drawing-canvas/drawings/sketch") {
                if (request.method() === "GET") return drawing ? reply({ drawing }) : fail(404, "绘图不存在");
                if (request.method() === "PUT") {
                    assert.equal(member.role, "editor");
                    if (holdWrite) { holdWrite = false; await writeGate; }
                    const input = request.postDataJSON().drawing;
                    if (input.revision !== (drawing?.revision || 0)) return fail(409, "绘图版本冲突");
                    drawing = { ...input, revision: input.revision + 1, createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z" };
                    return reply({ drawing });
                }
            }
            if (url.pathname === "/api/team/resources" && request.method() === "GET") return reply([]);
            if (url.pathname === "/api/team/resources" && request.method() === "POST") {
                assert.equal(member.role, "editor");
                const bytes = uploadedBytes(request);
                const key = request.headers()["x-idempotency-key"];
                assert.match(key, /^canvas-drawing-(preview|render):sha256:/);
                let id = uploadIds.get(key);
                if (!id) { id = `export-resource-${uploadIds.size + 1}`; uploadIds.set(key, id); resources.set(id, bytes); }
                assert.deepEqual(resources.get(id), bytes);
                return reply({ id, kind: "image", status: "ready", mimeType: "image/png", size: bytes.length, width: 8, height: 8, durationMs: 0, createdAt: "2026-01-01T00:00:00.000Z" });
            }
            const resource = url.pathname.match(/^\/api\/team\/resources\/([^/]+)(\/file)?$/);
            if (resource && request.method() === "GET") {
                const bytes = resources.get(resource[1]);
                if (!bytes) return fail(404, "资源不存在");
                if (resource[2]) return route.fulfill({ status: 200, contentType: "image/png", body: bytes });
                return reply({ id: resource[1], kind: "image", status: "ready", mimeType: "image/png", size: bytes.length, width: 8, height: 8, durationMs: 0, createdAt: "2026-01-01T00:00:00.000Z" });
            }
            return fail(404, "未配置的测试接口");
        });
        await page.goto(`${origin}/team.html`);
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill(member.teamId);
        await page.getByLabel("成员账号").fill(memberName);
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        await page.getByRole("listitem").filter({ hasText: "绘图导出画布" }).getByRole("button", { name: "打开", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator('[data-node-id="drawing-node"]').waitFor({ timeout: 90000 });
        return { page, frame };
    }
    async function expectExportBlocked(instance) {
        await instance.frame.getByRole("button", { name: "打开画布菜单" }).click();
        await instance.frame.getByRole("menuitem", { name: "导出当前画布" }).click();
        const alert = instance.frame.getByRole("alert").filter({ hasText: "绘图正在编辑或保存，请完成后再导出" });
        await alert.waitFor({ state: "visible" });
        assert.equal(downloads.length, 0);
        await alert.locator("button").click();
        await alert.waitFor({ state: "hidden" });
    }
    try {
        const editor = await open("editor");
        await editor.frame.locator('[data-node-id="drawing-node"]').dblclick();
        const interactive = editor.frame.locator(".excalidraw canvas.interactive");
        await interactive.waitFor({ timeout: 90000 });
        const viewer = await open("viewer");
        await expectExportBlocked(viewer);
        const tool = editor.frame.getByTestId("toolbar-freedraw");
        await tool.locator("..").click();
        assert.equal(await tool.isChecked(), true);
        const box = await interactive.boundingBox();
        assert.ok(box);
        await editor.page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
        await editor.page.mouse.down();
        await editor.page.mouse.move(box.x + box.width / 2 + 50, box.y + box.height / 2 + 30, { steps: 8 });
        await editor.page.mouse.up();
        const writeStarted = editor.page.waitForRequest(request => request.method() === "PUT" && new URL(request.url()).pathname.endsWith("/drawings/sketch"));
        await editor.frame.getByRole("button", { name: "保存绘图", exact: true }).click();
        await writeStarted;
        assert.equal(await editor.frame.getByRole("button", { name: "关闭绘图编辑器" }).isDisabled(), true);
        await expectExportBlocked(viewer);
        const firstSaved = editor.page.waitForResponse(response => response.request().method() === "PUT" && new URL(response.url()).pathname.endsWith("/drawings/sketch") && response.ok());
        releaseWrite();
        await firstSaved;
        await editor.frame.getByRole("button", { name: "保存绘图", exact: true }).waitFor({ state: "visible" });
        const closeSaved = editor.page.waitForResponse(response => response.request().method() === "PUT" && new URL(response.url()).pathname.endsWith("/drawings/sketch") && response.ok());
        const canvasSaved = editor.page.waitForResponse(response => {
            const request = response.request();
            if (request.method() !== "PUT" || new URL(response.url()).pathname !== "/api/team/canvases/export-drawing-canvas" || !response.ok()) return false;
            const nodes = request.postDataJSON().document?.nodes;
            return Array.isArray(nodes) && nodes.some(node => node.metadata?.drawingRevision === 2);
        });
        await editor.frame.getByRole("button", { name: "关闭绘图编辑器" }).click();
        await closeSaved;
        await canvasSaved;
        await editor.frame.getByRole("button", { name: "关闭绘图编辑器" }).waitFor({ state: "hidden" });
        assert.equal(drawing.revision, 2);
        assert.ok(drawing.snapshot.elements.length > 0);
        const pendingDownload = editor.page.waitForEvent("download", { timeout: 30000 });
        await editor.frame.getByRole("button", { name: "打开画布菜单" }).click();
        await editor.frame.getByRole("menuitem", { name: "导出当前画布" }).click();
        const download = await pendingDownload;
        assert.match(download.suggestedFilename(), /^团队画布-.*\.zip$/);
        const exportNotice = editor.frame.getByRole("alert").filter({ hasText: "画布已导出" });
        await exportNotice.waitFor({ state: "visible" });
        const notice = await exportNotice.innerText();
        assert.match(notice, /团队导入目前支持.*单页绘图及分组背板/);
        assert.match(notice, /导入个人空间时团队素材关联可能无法恢复/);
        const stream = await download.createReadStream();
        const chunks = [];
        for await (const chunk of stream) chunks.push(chunk);
        const archive = unzipSync(Buffer.concat(chunks));
        const manifestText = strFromU8(archive["projects.json"]);
        const manifest = JSON.parse(manifestText);
        assert.equal(manifest.projects.length, 1);
        const item = manifest.projects[0];
        assert.equal(item.project.id, canvas.id);
        assert.equal(item.project.nodes[0].metadata.drawingRevision, drawing.revision);
        assert.equal(item.drawingDocuments.length, 1);
        const document = item.drawingDocuments[0];
        assert.equal(document.drawingId, "sketch");
        assert.equal(document.revision, drawing.revision);
        assert.deepEqual(document.snapshot, drawing.snapshot);
        assert.deepEqual(Buffer.from(archive[document.previewPath]), resources.get(drawing.previewResourceId));
        assert.deepEqual(Buffer.from(archive[document.generationRender.path]), resources.get(drawing.render.resourceId));
        assert.deepEqual(JSON.parse(strFromU8(archive["projects/id-export-drawing-canvas/drawings/id-sketch.json"])), document);
        assert.equal(manifestText.includes("export-editor"), false);
        for (const id of [drawing.previewResourceId, drawing.render.resourceId]) {
            assert.ok(calls.includes(`editor GET /api/team/resources/${id}`));
            assert.ok(calls.includes(`editor GET /api/team/resources/${id}/file`));
        }
        assert.deepEqual(errors, []);
        assert.equal(downloads.length, 1);
    } catch (error) {
        console.error({ calls, errors, canvasRevision: canvas.revision, drawingRevision: drawing?.revision });
        throw error;
    } finally {
        releaseWrite();
        await context.close();
        await browser.close();
    }
});

test("绘图节点预览按团队会话鉴权并隔离旧地址和延迟回执", { skip: origin !== "http://127.0.0.1:4318", timeout: 120000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ serviceWorkers: "block" });
    await context.routeWebSocket("**/*", socket => socket.close());
    const page = await context.newPage();
    const requests = [];
    const errors = [];
    const pixel = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO7cpssAAAAASUVORK5CYII=", "base64");
    let releaseDelayed;
    const delayed = new Promise(resolve => { releaseDelayed = resolve; });
    page.on("pageerror", error => errors.push(error.message));
    await context.route("**/*", async route => {
        const request = route.request();
        const url = new URL(request.url());
        if (url.origin !== origin) return route.abort();
        if (!url.pathname.startsWith("/api/")) return route.continue();
        const authorization = request.headers().authorization || "";
        requests.push({ path: url.pathname, authorization, teamFrame: Boolean(request.frame().parentFrame()) });
        if (url.pathname === "/api/team/canvases/preview-canvas/drawings/fail-read") return route.fulfill({ status: 503, json: { code: 503, msg: "模拟绘图读取失败" } });
        if (url.pathname === "/api/team/canvases/preview-canvas/drawings/empty") return route.fulfill({ status: 404, json: { code: 404, msg: "绘图不存在" } });
        if (url.pathname === "/api/team/canvases/preview-canvas/drawings/saved") return route.fulfill({ json: { code: 0, data: { drawing: { drawingId: "saved", engine: "excalidraw", revision: 1, snapshot: { elements: [] }, shapeCount: 0, pageCount: 1, previewResourceId: "saved-preview", createdAt: "fixture", updatedAt: "fixture" } }, msg: "ok" } });
        if (url.pathname === "/api/team/resources/failure/file") return route.fulfill({ status: 503, json: { code: 503, msg: "模拟资源读取失败" } });
        if (url.pathname === "/api/team/resources/delayed/file" && authorization === "Bearer fixture-first") await delayed;
        if (url.pathname.startsWith("/api/team/resources/") || url.pathname === "/api/resources/personal-preview/file") return route.fulfill({ status: 200, contentType: "image/png", body: pixel });
        return route.fulfill({ status: 404, json: { code: 404, msg: "未配置的测试接口" } });
    });
    const nextPaint = frame => frame.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    try {
        await page.goto(`${origin}/team.html`);
        await page.evaluate(async () => { window.__drawingPreviewTest = await import("/test/fixtures/team-canvas-drawing-preview-harness.tsx"); });
        await page.evaluate(() => window.__drawingPreviewTest.show("/api/resources/personal-preview/file"));
        const personalImage = page.locator('[data-test="drawing-preview"] img[alt="绘图预览"]');
        await personalImage.waitFor({ state: "visible" });
        assert.equal(await personalImage.getAttribute("src"), "/api/resources/personal-preview/file");
        await page.evaluate(() => {
            const frame = document.createElement("iframe");
            frame.id = "preview-frame";
            frame.src = "/team.html?editor=1";
            document.body.append(frame);
        });
        const frame = await (await page.locator("#preview-frame").elementHandle()).contentFrame();
        assert.ok(frame);
        await frame.waitForURL(/editor=1/);
        await frame.evaluate(async () => { window.__drawingPreviewTest = await import("/test/fixtures/team-canvas-drawing-preview-harness.tsx"); });
        const image = frame.locator('[data-test="drawing-preview"] img[alt="绘图预览"]');
        await frame.evaluate(() => window.__drawingPreviewTest.show("/api/resources/prestart/file", "prestart"));
        await nextPaint(frame);
        assert.equal(await image.count(), 0);
        assert.equal(requests.some(item => item.teamFrame && item.path.includes("prestart")), false);
        const legacyRequest = page.waitForRequest(request => new URL(request.url()).pathname === "/api/team/resources/legacy/file");
        await frame.evaluate(() => { window.__drawingPreviewTest.start("first"); window.__drawingPreviewTest.show("/api/resources/legacy/file"); });
        assert.equal((await legacyRequest).headers().authorization, "Bearer fixture-first");
        await frame.waitForFunction(() => document.querySelector('[data-test="drawing-preview"] img')?.getAttribute("src")?.startsWith("blob:"));
        const keyedRequest = page.waitForRequest(request => new URL(request.url()).pathname === "/api/team/resources/keyed/file");
        await frame.evaluate(() => window.__drawingPreviewTest.show("/api/resources/incorrect/file", undefined, "resource:keyed"));
        assert.equal((await keyedRequest).headers().authorization, "Bearer fixture-first");
        await frame.waitForFunction(() => document.querySelector('[data-test="drawing-preview"] img')?.getAttribute("src")?.startsWith("blob:"));
        assert.equal(requests.some(item => item.path.includes("incorrect")), false);
        const emptyRequest = page.waitForRequest(request => new URL(request.url()).pathname === "/api/team/resources/legacy-sketch/file");
        await frame.evaluate(() => window.__drawingPreviewTest.show("/api/resources/legacy-sketch/file", "empty"));
        assert.equal((await emptyRequest).headers().authorization, "Bearer fixture-first");
        await frame.waitForFunction(() => document.querySelector('[data-test="drawing-preview"] img')?.getAttribute("src")?.startsWith("blob:"));
        const savedRequest = page.waitForRequest(request => new URL(request.url()).pathname === "/api/team/resources/saved-preview/file");
        await frame.evaluate(() => window.__drawingPreviewTest.show("", "saved"));
        assert.equal((await savedRequest).headers().authorization, "Bearer fixture-first");
        await frame.waitForFunction(() => document.querySelector('[data-test="drawing-preview"] img')?.getAttribute("src")?.startsWith("blob:"));
        const failedResource = page.waitForResponse(response => new URL(response.url()).pathname === "/api/team/resources/failure/file");
        await frame.evaluate(() => window.__drawingPreviewTest.show("/api/resources/failure/file"));
        assert.equal((await failedResource).status(), 503);
        await nextPaint(frame);
        assert.equal(await image.count(), 0);
        const failedDrawing = page.waitForResponse(response => new URL(response.url()).pathname.endsWith("/drawings/fail-read"));
        await frame.evaluate(() => window.__drawingPreviewTest.show("/api/resources/must-not-fallback/file", "fail-read"));
        assert.equal((await failedDrawing).status(), 503);
        await nextPaint(frame);
        assert.equal(await image.count(), 0);
        assert.equal(requests.some(item => item.path.includes("must-not-fallback")), false);
        const firstDelayed = page.waitForRequest(request => new URL(request.url()).pathname === "/api/team/resources/delayed/file" && request.headers().authorization === "Bearer fixture-first");
        await frame.evaluate(() => window.__drawingPreviewTest.show("/api/resources/delayed/file"));
        await firstDelayed;
        const secondDelayed = page.waitForRequest(request => new URL(request.url()).pathname === "/api/team/resources/delayed/file" && request.headers().authorization === "Bearer fixture-second");
        await frame.evaluate(() => { window.__drawingPreviewTest.end(); window.__drawingPreviewTest.start("second"); window.__drawingPreviewTest.show("/api/resources/delayed/file"); });
        await secondDelayed;
        await frame.waitForFunction(() => document.querySelector('[data-test="drawing-preview"] img')?.getAttribute("src")?.startsWith("blob:"));
        const secondUrl = await image.getAttribute("src");
        const staleResponse = page.waitForResponse(response => new URL(response.url()).pathname === "/api/team/resources/delayed/file" && response.request().headers().authorization === "Bearer fixture-first");
        releaseDelayed();
        await staleResponse;
        await nextPaint(frame);
        assert.equal(await image.getAttribute("src"), secondUrl);
        await frame.evaluate(() => { window.__drawingPreviewTest.end(); window.__drawingPreviewTest.show("/api/resources/after-end/file"); });
        await nextPaint(frame);
        assert.equal(await image.count(), 0);
        assert.equal(requests.some(item => item.teamFrame && item.path.startsWith("/api/resources/")), false);
        assert.equal(requests.some(item => item.teamFrame && item.path.includes("after-end")), false);
        assert.deepEqual(errors, []);
    } catch (error) {
        console.error({ requests, errors });
        throw error;
    } finally {
        releaseDelayed();
        await context.close();
        await browser.close();
    }
});

test("团队画布菜单复制绘图并在断线后核对原操作", { skip: origin !== "http://127.0.0.1:4318", timeout: 180000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, serviceWorkers: "block" });
    await context.routeWebSocket("**/*", socket => socket.close());
    const calls = [];
    const errors = [];
    const resources = new Map();
    const uploadIds = new Map();
    const members = {
        first: { id: "copy-first", teamId: "copy-team", login: "first", displayName: "编辑一", role: "editor", active: true },
        second: { id: "copy-second", teamId: "copy-team", login: "second", displayName: "编辑二", role: "editor", active: true },
    };
    let canvas = { id: "copy-canvas", title: "复制源画布", revision: 1, createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z", nodes: [{ id: "draw-node", type: "drawing", title: "源绘图", position: { x: 80, y: 80 }, width: 440, height: 300, metadata: { drawingId: "source-sketch", drawingEngine: "excalidraw", drawingRevision: 0, drawingShapeCount: 0, drawingPageCount: 1 } }], connections: [] };
    let drawing, copiedCanvas, copiedDrawing, receipt;
    let statusReads = 0;
    async function open(memberName) {
        const member = members[memberName];
        const page = await context.newPage();
        page.setDefaultTimeout(20000);
        page.on("pageerror", error => errors.push(`${memberName}: ${error.message}`));
        await page.route("**/*", async route => {
            const request = route.request();
            const url = new URL(request.url());
            if (url.origin !== origin) return route.abort();
            if (!url.pathname.startsWith("/api/")) return route.continue();
            calls.push(`${memberName} ${request.method()} ${url.pathname}`);
            const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
            const fail = (status, msg) => route.fulfill({ status, json: { code: status, data: null, msg } });
            if (url.pathname === "/api/team/account/me") return fail(401, "请登录账号");
            if (url.pathname === "/api/team/login") return reply({ member, session: `fixture-${memberName}` });
            assert.equal(request.headers().authorization, `Bearer fixture-${memberName}`);
            if (url.pathname === "/api/team/me") return reply(member);
            if (url.pathname === "/api/team/points") return reply({ account: { balance: 100 }, events: [] });
            if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/point-rates", "/api/team/image-point-rates", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
            if (["/api/team/models", "/api/team/text-models"].includes(url.pathname)) return reply({ models: [] });
            if (url.pathname === "/api/team/canvas-workflows") return reply({ workflows: [] });
            if (url.pathname === "/api/team/canvases" && request.method() === "GET") return reply(copiedCanvas ? [canvas, copiedCanvas] : [canvas]);
            if (url.pathname === "/api/team/canvases/copy-canvas/revision") return reply({ revision: canvas.revision });
            if (url.pathname === "/api/team/canvases/copy-canvas") {
                if (request.method() === "GET") return reply(canvas);
                if (request.method() === "PUT") {
                    const input = request.postDataJSON();
                    if (input.revision !== canvas.revision) return fail(409, "画布版本冲突");
                    canvas = { ...canvas, ...input.document, revision: canvas.revision + 1 };
                    return reply({ document: canvas });
                }
            }
            if (url.pathname === "/api/team/canvases/copy-canvas/drawings/source-sketch") {
                if (request.method() === "GET") return drawing ? reply({ drawing }) : fail(404, "绘图不存在");
                if (request.method() === "PUT") {
                    const input = request.postDataJSON().drawing;
                    if (input.revision !== (drawing?.revision || 0)) return fail(409, "绘图版本冲突");
                    drawing = { ...input, revision: input.revision + 1, createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z" };
                    return reply({ drawing });
                }
            }
            if (url.pathname === "/api/team/resources" && request.method() === "GET") return reply([]);
            if (url.pathname === "/api/team/resources" && request.method() === "POST") {
                const bytes = uploadedBytes(request);
                const key = request.headers()["x-idempotency-key"];
                assert.match(key, /^canvas-drawing-(preview|render):sha256:/);
                let id = uploadIds.get(key);
                if (!id) { id = `copy-resource-${uploadIds.size + 1}`; uploadIds.set(key, id); resources.set(id, bytes); }
                assert.deepEqual(resources.get(id), bytes);
                return reply({ id, kind: "image", status: "ready", mimeType: "image/png", size: bytes.length, width: 8, height: 8, durationMs: 0, createdAt: "fixture" });
            }
            const resource = url.pathname.match(/^\/api\/team\/resources\/([^/]+)\/file$/);
            if (resource && request.method() === "GET") {
                const bytes = resources.get(resource[1]);
                return bytes ? route.fulfill({ status: 200, contentType: "image/png", body: bytes }) : fail(404, "资源不存在");
            }
            const copy = url.pathname.match(/^\/api\/team\/canvas-copies\/([^/]+)$/);
            if (copy && request.method() === "POST") {
                assert.equal(memberName, "second");
                const body = request.postDataJSON();
                assert.equal(body.sourceCanvasId, canvas.id);
                assert.equal(body.sourceRevision, canvas.revision);
                assert.deepEqual(body.drawings, [{ drawingId: "source-sketch", revision: drawing.revision }]);
                copiedDrawing = { ...structuredClone(drawing), drawingId: "copied-sketch", revision: 1 };
                copiedCanvas = structuredClone(canvas);
                copiedCanvas.id = "team-copy-result";
                copiedCanvas.title = `${canvas.title} 副本`;
                copiedCanvas.revision = 2;
                copiedCanvas.nodes[0].metadata = { ...copiedCanvas.nodes[0].metadata, drawingId: copiedDrawing.drawingId, drawingRevision: 1 };
                receipt = { operationId: copy[1], requestHash: createHash("sha256").update(request.postDataBuffer()).digest("hex"), sourceCanvasId: canvas.id, sourceRevision: canvas.revision, canvasId: copiedCanvas.id, canvasRevision: 2, drawings: [{ sourceDrawingId: "source-sketch", sourceRevision: drawing.revision, drawingId: copiedDrawing.drawingId, revision: 1, snapshotHash: "a".repeat(64) }] };
                return route.abort("failed");
            }
            if (copy && request.method() === "GET") {
                if (!receipt || copy[1] !== receipt.operationId) return fail(404, "操作不存在");
                if (++statusReads === 1) return fail(503, "模拟暂时无法核对");
                return reply(receipt);
            }
            return fail(404, "未配置的测试接口");
        });
        await page.goto(`${origin}/team.html`);
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill(member.teamId);
        await page.getByLabel("成员账号").fill(memberName);
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        await page.getByRole("listitem").filter({ hasText: "复制源画布" }).getByRole("button", { name: "打开", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator('[data-node-id="draw-node"]').waitFor({ timeout: 90000 });
        return { page, frame };
    }
    async function copyFromMenu(instance) {
        await instance.frame.getByRole("button", { name: "切换画布" }).click();
        await instance.frame.locator('.canvas-topbar-canvas-menu-select[aria-current="page"]').hover();
        await instance.frame.getByRole("button", { name: "画布操作：复制源画布" }).click();
        await instance.frame.getByRole("menuitem", { name: "复制画布" }).click();
    }
    try {
        const first = await open("first");
        await first.frame.locator('[data-node-id="draw-node"]').dblclick();
        const interactive = first.frame.locator(".excalidraw canvas.interactive");
        await interactive.waitFor({ timeout: 90000 });
        let second = await open("second");
        await copyFromMenu(second);
        const blocked = second.frame.getByRole("alert").filter({ hasText: "绘图正在编辑或保存" });
        await blocked.waitFor({ state: "visible" });
        assert.equal(calls.some(call => call.includes(" POST /api/team/canvas-copies/")), false);
        await blocked.locator("button").click();
        const tool = first.frame.getByTestId("toolbar-freedraw");
        await tool.locator("..").click();
        const box = await interactive.boundingBox();
        assert.ok(box);
        await first.page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
        await first.page.mouse.down();
        await first.page.mouse.move(box.x + box.width / 2 + 50, box.y + box.height / 2 + 30, { steps: 8 });
        await first.page.mouse.up();
        const saved = first.page.waitForResponse(response => response.request().method() === "PUT" && new URL(response.url()).pathname.endsWith("/drawings/source-sketch") && response.ok());
        await first.frame.getByRole("button", { name: "保存绘图", exact: true }).click();
        await saved;
        await first.frame.getByRole("button", { name: "保存绘图", exact: true }).waitFor({ state: "visible" });
        const closed = first.page.waitForResponse(response => response.request().method() === "PUT" && new URL(response.url()).pathname.endsWith("/drawings/source-sketch") && response.ok());
        const canvasSaved = first.page.waitForResponse(response => {
            const request = response.request();
            if (request.method() !== "PUT" || new URL(response.url()).pathname !== "/api/team/canvases/copy-canvas" || !response.ok()) return false;
            return request.postDataJSON().document?.nodes?.some(node => node.metadata?.drawingRevision === 2);
        });
        await first.frame.getByRole("button", { name: "关闭绘图编辑器" }).click();
        await closed;
        await canvasSaved;
        await second.page.close();
        second = await open("second");
        await second.frame.getByText("1 个图形 · 1 个页面", { exact: true }).waitFor({ timeout: 30000 });
        const sourceSnapshot = JSON.stringify(drawing.snapshot);
        await copyFromMenu(second);
        const unknown = second.frame.getByRole("alert").filter({ hasText: "画布复制结果未确认" });
        try { await unknown.waitFor({ state: "visible" }); }
        catch (error) { console.error("copy alerts:", await second.frame.getByRole("alert").allTextContents()); throw error; }
        assert.equal(calls.filter(call => call.includes(" POST /api/team/canvas-copies/")).length, 1);
        await unknown.locator("button").click();
        await copyFromMenu(second);
        await second.frame.getByText("画布副本已创建", { exact: true }).waitFor({ state: "visible" });
        await second.frame.getByRole("button", { name: "切换画布" }).click();
        await second.frame.getByRole("button", { name: "复制源画布 副本", exact: true }).waitFor();
        assert.equal(calls.filter(call => call.includes(" POST /api/team/canvas-copies/")).length, 1);
        const operations = calls.filter(call => call.includes(" /api/team/canvas-copies/")).map(call => call.split("/").pop());
        assert.equal(new Set(operations).size, 1);
        assert.equal(copiedCanvas.nodes[0].metadata.drawingId, "copied-sketch");
        assert.notEqual(copiedDrawing.drawingId, drawing.drawingId);
        assert.equal(JSON.stringify(copiedDrawing.snapshot), sourceSnapshot);
        assert.equal(JSON.stringify(drawing.snapshot), sourceSnapshot);
        assert.deepEqual(errors, []);
    } catch (error) {
        console.error({ calls, errors, canvasRevision: canvas.revision, drawingRevision: drawing?.revision });
        throw error;
    } finally {
        await context.close();
        await browser.close();
    }
});
