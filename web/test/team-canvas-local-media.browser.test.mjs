import { after, before, test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import react from "@vitejs/plugin-react";
import tailwind from "@tailwindcss/postcss";
import { createServer } from "vite";
import { chromium } from "playwright";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const stamp = "2026-01-01T00:00:00.000Z";
let server;
let browser;
let origin;
let scratch;

const hostHtml = `<!doctype html><html><body><iframe title="团队画布" src="/team.html?editor=1" style="width:1400px;height:900px;border:0"></iframe><script>
const role = new URLSearchParams(location.search).get('role') || 'editor';
addEventListener('message', event => {
  if (event.origin !== location.origin || event.data?.type !== 'dxtv-team-canvas-ready') return;
  event.source.postMessage({ type: 'dxtv-team-canvas-open', canvasId: 'media-canvas', auth: { session: 'fixture-session', member: { id: 'member', teamId: 'team', login: 'fixture', displayName: 'Fixture', role, active: true } } }, location.origin);
});
</script></body></html>`;

before(async () => {
    scratch = mkdtempSync(path.join(os.tmpdir(), "beeftv-media-test-"));
    server = await createServer({
        root,
        configFile: false,
        envDir: scratch,
        envPrefix: "SANDBOX_ONLY_",
        cacheDir: path.join(scratch, "vite"),
        plugins: [react(), {
            name: "isolated-media-host",
            configureServer(instance) {
                instance.middlewares.use((request, response, next) => {
                    if (request.url?.startsWith("/fixture-host")) {
                        response.setHeader("Content-Type", "text/html; charset=utf-8");
                        response.end(hostHtml);
                    } else if (request.url?.startsWith("/fixture-personal")) {
                        response.setHeader("Content-Type", "text/html; charset=utf-8");
                        response.end("<!doctype html><html><body></body></html>");
                    } else if (request.url?.startsWith("/api/")) {
                        response.statusCode = 599;
                        response.end("unhandled fixture API");
                    } else next();
                });
            },
        }],
        resolve: { alias: { "@": path.join(root, "src") } },
        define: {
            __BEEFTV_HEAVY_MEDIA_ENABLED__: "false",
            "import.meta.env.VITE_CANVAS_BACKEND_URL": '"/api"',
            "import.meta.env.VITE_CANVAS_LOCAL_MODE": '"true"',
        },
        css: { postcss: { plugins: [tailwind()] } },
        server: { host: "127.0.0.1", port: 0, hmr: false },
    });
    await server.listen();
    const address = server.httpServer.address();
    origin = `http://127.0.0.1:${address.port}`;
    browser = await chromium.launch({ executablePath: "C:/Program Files/Google/Chrome/Application/chrome.exe", headless: true, args: ["--autoplay-policy=no-user-gesture-required"] });
});

after(async () => {
    await browser?.close();
    await server?.close();
    if (scratch) rmSync(scratch, { recursive: true, force: true });
});

async function fixtureMedia(page) {
    const media = await page.evaluate(async () => {
        const canvas = document.createElement("canvas");
        canvas.width = 64;
        canvas.height = 64;
        const context = canvas.getContext("2d");
        context.fillStyle = "#8b3d20";
        context.fillRect(0, 0, 64, 64);
        const png = canvas.toDataURL("image/png").split(",")[1];
        const stream = canvas.captureStream(12);
        const recorder = new MediaRecorder(stream, { mimeType: "video/webm;codecs=vp8" });
        const chunks = [];
        recorder.ondataavailable = event => chunks.push(event.data);
        const stopped = new Promise(resolve => { recorder.onstop = resolve; });
        recorder.start();
        let frame = 0;
        const timer = setInterval(() => {
            context.fillStyle = frame++ % 2 ? "#205088" : "#8b3d20";
            context.fillRect(0, 0, 64, 64);
        }, 80);
        await new Promise(resolve => setTimeout(resolve, 1000));
        clearInterval(timer);
        recorder.stop();
        await stopped;
        stream.getTracks().forEach(track => track.stop());
        return { png, video: [...new Uint8Array(await new Blob(chunks, { type: "video/webm" }).arrayBuffer())] };
    });
    return { png: Buffer.from(media.png, "base64"), video: Buffer.from(media.video) };
}

function multipartFile(request) {
    const body = request.postDataBuffer();
    const boundary = /boundary=(?:"([^"]+)"|([^;]+))/i.exec(request.headers()["content-type"] || "");
    assert.ok(body && boundary, "fixture upload must be multipart");
    const header = body.indexOf(Buffer.from('name="file"'));
    const start = body.indexOf(Buffer.from("\r\n\r\n"), header) + 4;
    const end = body.indexOf(Buffer.from(`\r\n--${boundary[1] || boundary[2]}`), start);
    assert.ok(header >= 0 && start >= 4 && end > start, "fixture upload must contain a file");
    return body.subarray(start, end);
}

async function openFixture(role, options = {}) {
    const context = await browser.newContext({ viewport: { width: 1400, height: 900 } });
    const page = await context.newPage();
    page.setDefaultTimeout(20000);
    const bytes = await fixtureMedia(page);
    const member = { id: "member", teamId: "team", login: "fixture", displayName: "Fixture", role, active: true };
    const resource = (id, kind, mimeType, data) => ({ id, kind, status: "ready", mimeType, size: data.length, width: 64, height: 64, durationMs: kind === "video" ? 1000 : 0, createdAt: stamp });
    const resources = new Map([
        ["source-image", { info: resource("source-image", "image", "image/png", bytes.png), bytes: bytes.png }],
        ["source-video", { info: resource("source-video", "video", "video/webm", bytes.video), bytes: bytes.video }],
    ]);
    const assets = new Map();
    const calls = [];
    const commits = [];
    const errors = [];
    const blocked = [];
    let notifyUploadStarted;
    let releaseUpload;
    const uploadStarted = new Promise(resolve => { notifyUploadStarted = resolve; });
    const uploadGate = new Promise(resolve => { releaseUpload = resolve; });
    let failedReadbacks = 0;
    let sequence = 0;
    let canvas = {
        id: "media-canvas", title: "媒体回归画布", revision: 1, createdAt: stamp, updatedAt: stamp,
        nodes: [
            { id: "source-image-node", type: "image", title: "原始图片", position: { x: 120, y: 150 }, width: 260, height: 260, metadata: { status: "success", content: "/api/team/resources/source-image/file", storageKey: "resource:source-image", assetId: "image-asset", naturalWidth: 64, naturalHeight: 64 } },
            { id: "source-video-node", type: "video", title: "原始视频", position: { x: 850, y: 150 }, width: 260, height: 260, metadata: { status: "success", content: "/api/team/resources/source-video/file", storageKey: "resource:source-video", assetId: "video-asset", naturalWidth: 64, naturalHeight: 64, durationMs: 1000 } },
        ], connections: [],
    };
    page.on("pageerror", error => errors.push(error.message));
    await context.route("**/*", async route => {
        const request = route.request();
        const url = new URL(request.url());
        if (url.origin !== origin) { blocked.push(url.origin); return route.abort(); }
        if (!url.pathname.startsWith("/api/")) return route.continue();
        const method = request.method();
        calls.push(`${method} ${url.pathname}`);
        const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
        if (!url.pathname.startsWith("/api/team/")) return route.fulfill({ status: 403, json: { code: 403, msg: "personal API forbidden in fixture" } });
        if (url.pathname === "/api/team/me") return reply(member);
        if (["/api/team/points/usage", "/api/team/projects", "/api/team/point-rates", "/api/team/image-point-rates", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
        if (["/api/team/models", "/api/team/text-models"].includes(url.pathname)) return reply({ models: [] });
        if (url.pathname === "/api/team/assets" && method === "GET") return reply([...assets.values()]);
        if (url.pathname === "/api/team/assets" && method === "POST") {
            assert.notEqual(role, "viewer");
            if (options.failAsset) return route.fulfill({ status: 503, json: { code: 503, msg: "fixture asset unavailable" } });
            const document = request.postDataJSON().document;
            assets.set(document.id, document);
            return reply({ id: document.id });
        }
        const assetMatch = /^\/api\/team\/assets\/([^/]+)$/.exec(url.pathname);
        if (assetMatch && method === "GET" && assets.has(assetMatch[1])) return reply(assets.get(assetMatch[1]));
        if (url.pathname === "/api/team/resources" && method === "GET") return reply([...resources.values()].map(item => item.info));
        if (url.pathname === "/api/team/resources" && method === "POST") {
            assert.notEqual(role, "viewer");
            const data = multipartFile(request);
            if (options.holdUpload) { notifyUploadStarted(); await uploadGate; }
            const id = `uploaded-${++sequence}`;
            const item = { info: resource(id, "image", "image/png", data), bytes: data };
            resources.set(id, item);
            return reply(item.info);
        }
        const resourceMatch = /^\/api\/team\/resources\/([^/]+)(\/file)?$/.exec(url.pathname);
        if (resourceMatch && resources.has(resourceMatch[1])) {
            const item = resources.get(resourceMatch[1]);
            return resourceMatch[2] ? route.fulfill({ contentType: item.info.mimeType, body: item.bytes }) : reply(item.info);
        }
        if (url.pathname === "/api/team/canvases" && method === "GET") return reply([canvas]);
        if (url.pathname === "/api/team/canvases/media-canvas/revision") return reply({ revision: canvas.revision });
        if (url.pathname === "/api/team/canvases/media-canvas" && method === "GET") {
            if (options.failReadback && commits.length && canvas.nodes.some(node => node.title?.includes("裁剪"))) {
                failedReadbacks++;
                return route.fulfill({ status: 503, json: { code: 503, msg: "fixture readback unavailable" } });
            }
            return reply(canvas);
        }
        if (url.pathname === "/api/team/canvases/media-canvas" && method === "PUT") {
            assert.notEqual(role, "viewer");
            if (request.headers().authorization !== "Bearer fixture-session") return route.fulfill({ status: 403, json: { code: 403, msg: "unexpected fixture session" } });
            const body = request.postDataJSON();
            assert.equal(body.revision, canvas.revision);
            commits.push(body);
            canvas = { ...canvas, ...body.document, revision: canvas.revision + 1 };
            return reply({ document: canvas });
        }
        return route.fulfill({ status: 404, json: { code: 404, msg: "unhandled fixture endpoint" } });
    });
    await page.goto(`${origin}/fixture-host?role=${role}`);
    const frame = page.frameLocator('iframe[title="团队画布"]');
    await frame.locator("[data-canvas-editor]").waitFor({ timeout: 90000 });
    return { page, frame, context, calls, commits, errors, blocked, resources, uploadStarted, releaseUpload, getFailedReadbacks: () => failedReadbacks, getCanvas: () => canvas };
}

test("团队编辑者裁切图片并截取视频帧，使用团队画布确认回读", { timeout: 180000 }, async () => {
    const fixture = await openFixture("editor");
    const { frame, page, context, calls, commits, errors, blocked, resources, getCanvas } = fixture;
    try {
        await frame.locator('[data-node-id="source-video-node"] .canvas-node-shell').click({ position: { x: 40, y: 40 } });
        await frame.locator('[data-node-id="source-video-node"][data-node-selected="true"]').waitFor();
        await frame.getByRole("button", { name: "关键帧截取", exact: true }).click();
        const videoReadback = page.waitForResponse(response => response.request().method() === "GET" && new URL(response.url()).pathname === "/api/team/canvases/media-canvas" && getCanvas().nodes.some(node => node.metadata?.videoFrameSourceNodeId === "source-video-node"), { timeout: 30000 });
        await frame.getByRole("menuitem", { name: "截取首帧", exact: true }).click();
        assert.equal((await videoReadback).status(), 200);
        assert.ok(getCanvas().nodes.some(node => node.metadata?.videoFrameSourceNodeId === "source-video-node" && node.metadata?.storageKey?.startsWith("resource:uploaded-") && node.metadata?.assetId));
        await frame.locator('[data-node-id="source-image-node"]').click();
        await frame.getByRole("button", { name: "图片工具", exact: true }).click();
        await frame.getByRole("menuitem", { name: "裁切", exact: true }).click();
        const imageReadback = page.waitForResponse(response => response.request().method() === "GET" && new URL(response.url()).pathname === "/api/team/canvases/media-canvas" && getCanvas().nodes.some(node => node.title?.includes("裁剪")), { timeout: 30000 });
        await frame.getByRole("button", { name: "确认裁切", exact: true }).click();
        await imageReadback;
        assert.ok(getCanvas().nodes.some(node => node.title?.includes("裁剪") && node.metadata?.storageKey?.startsWith("resource:uploaded-")));
        assert.ok(commits.length >= 2);
        assert.ok(resources.size >= 4);
        assert.ok(calls.indexOf("GET /api/team/canvases/media-canvas", calls.indexOf("PUT /api/team/canvases/media-canvas") + 1) > -1);
        assert.equal(calls.some(call => /^DELETE \/api\/team\/(resources|assets)/.test(call)), false);
        assert.ok(calls.every(call => call.includes(" /api/team/")));
        assert.deepEqual(blocked, []);
        assert.deepEqual(errors, []);
    } catch (error) {
        console.error({ calls, commits: commits.length, errors, blocked, canvas: getCanvas().nodes.map(node => ({ id: node.id, title: node.title, status: node.metadata?.status })), visible: (await frame.locator("body").innerText()).slice(0, 3000) });
        throw error;
    } finally {
        await context.close();
    }
});

test("团队查看者不能触发媒体编辑或写入", { timeout: 120000 }, async () => {
    const fixture = await openFixture("viewer");
    const { frame, context, calls, commits, errors, blocked } = fixture;
    try {
        assert.equal(await frame.locator("[data-canvas-readonly]").getAttribute("data-canvas-readonly"), "true");
        await frame.locator('[data-node-id="source-image-node"]').hover();
        assert.equal(await frame.getByRole("button", { name: "图片工具", exact: true }).count(), 0);
        assert.equal(commits.length, 0);
        assert.equal(calls.some(call => /^(POST|PUT|PATCH|DELETE) \/api\/team\/(resources|assets|canvases)/.test(call)), false);
        assert.deepEqual(blocked, []);
        assert.deepEqual(errors, []);
    } finally {
        await context.close();
    }
});

test("团队媒体已提交但回读失败时提醒核对并保留素材", { timeout: 120000 }, async () => {
    const fixture = await openFixture("editor", { failReadback: true });
    const { frame, context, calls, commits, resources, getCanvas, getFailedReadbacks, blocked, errors } = fixture;
    try {
        await frame.locator('[data-node-id="source-image-node"]').click();
        await frame.getByRole("button", { name: "图片工具", exact: true }).click();
        await frame.getByRole("menuitem", { name: "裁切", exact: true }).click();
        await frame.getByRole("button", { name: "确认裁切", exact: true }).click();
        await frame.getByText(/回读暂未确认.*素材已保留/).first().waitFor({ timeout: 30000 });
        assert.ok(commits.length > 0 && getFailedReadbacks() > 0);
        assert.ok(getCanvas().nodes.some(node => node.title?.includes("裁剪") && node.metadata?.storageKey?.startsWith("resource:uploaded-")));
        assert.ok(resources.has("uploaded-1"));
        assert.equal(calls.some(call => /^DELETE \/api\/team\/(resources|assets)/.test(call)), false);
        assert.ok(calls.every(call => call.includes(" /api/team/")));
        assert.deepEqual(blocked, []);
        assert.deepEqual(errors, []);
    } catch (error) {
        console.error({ calls, commits: commits.length, failedReadbacks: getFailedReadbacks(), errors, blocked, visible: (await frame.locator("body").innerText()).slice(0, 3000) });
        throw error;
    } finally {
        await context.close();
    }
});

test("团队素材登记失败时显示未确认并保留已上传资源", { timeout: 120000 }, async () => {
    const fixture = await openFixture("editor", { failAsset: true });
    const { frame, context, calls, resources, errors, blocked } = fixture;
    try {
        await frame.locator('[data-node-id="source-image-node"]').click();
        await frame.getByRole("button", { name: "图片工具", exact: true }).click();
        await frame.getByRole("menuitem", { name: "裁切", exact: true }).click();
        await frame.getByRole("button", { name: "确认裁切", exact: true }).click();
        await frame.locator(".ant-modal-confirm-title").filter({ hasText: "团队媒体保存未确认" }).waitFor({ timeout: 30000 });
        assert.ok(calls.some(call => call === "POST /api/team/assets"));
        assert.ok(resources.has("uploaded-1"));
        assert.equal(calls.some(call => /^DELETE \/api\/team\/(resources|assets)/.test(call)), false);
        assert.deepEqual(blocked, []);
        assert.deepEqual(errors, []);
    } finally {
        await context.close();
    }
});

for (const mode of ["member", "relogin", "scope-return"]) {
    test(`图片处理期间 ${mode} 后不向新会话写入结果`, { timeout: 120000 }, async () => {
        const fixture = await openFixture("editor", { holdUpload: true });
        const { frame, context, calls, commits, resources, uploadStarted, releaseUpload, blocked, errors } = fixture;
        try {
            await frame.locator('[data-node-id="source-image-node"]').click();
            await frame.getByRole("button", { name: "图片工具", exact: true }).click();
            await frame.getByRole("menuitem", { name: "裁切", exact: true }).click();
            await frame.getByRole("button", { name: "确认裁切", exact: true }).click();
            await uploadStarted;
            await frame.locator("body").evaluate(async (_, change) => {
                if (change === "relogin" || change === "member") {
                    const sessions = await import("/src/services/team-canvas-session.ts");
                    const current = sessions.getTeamCanvasSession();
                    sessions.endTeamCanvasSession(current);
                    const member = change === "member" ? { ...current.auth.member, id: "other-member" } : current.auth.member;
                    const replacement = sessions.startTeamCanvasSession({ session: "fixture-replacement", member }, current.canvasId);
                    if (change === "member") {
                        const scope = await import("/src/lib/user-scope.ts");
                        scope.setActiveUserScope(replacement.scope, { persist: false });
                    }
                } else {
                    const scope = await import("/src/lib/user-scope.ts");
                    const current = scope.getActiveUserScope();
                    scope.setActiveUserScope("fixture-temporary-scope", { persist: false });
                    scope.setActiveUserScope(current, { persist: false });
                }
            }, mode);
            releaseUpload();
            await frame.getByRole("button", { name: "确认裁切", exact: true }).waitFor({ timeout: 30000 });
            assert.ok(resources.has("uploaded-1"));
            assert.equal(calls.some(call => /^(POST|PUT|PATCH|DELETE) \/api\/team\/(assets|canvases)/.test(call)), false);
            assert.equal(calls.some(call => /^DELETE \/api\/team\/resources/.test(call)), false);
            assert.equal(commits.length, 0);
            assert.equal(await frame.locator('[data-node-id]:not([data-node-id="source-image-node"]):not([data-node-id="source-video-node"])').count(), 0);
            assert.deepEqual(blocked, []);
            assert.deepEqual(errors, []);
        } finally {
            releaseUpload();
            await context.close();
        }
    });
}

for (const mode of ["member", "relogin", "scope-return"]) {
    test(`团队画布排队提交期间 ${mode} 不发送旧快照`, { timeout: 120000 }, async () => {
        const fixture = await openFixture("editor");
        const { page, frame, context, calls, commits, resources, blocked, errors } = fixture;
        try {
            await frame.locator('[data-node-id="source-image-node"]').click();
            await frame.getByRole("button", { name: "图片工具", exact: true }).click();
            await frame.getByRole("menuitem", { name: "裁切", exact: true }).click();
            await frame.locator("body").evaluate(async () => {
                const journal = await import("/src/services/canvas-operation-journal.ts");
                const scope = await import("/src/lib/user-scope.ts");
                const progress = await import("/src/stores/use-sync-progress-store.ts");
                const originalScope = scope.getActiveUserScope();
                let release;
                const gate = new Promise(resolve => { release = resolve; });
                const state = window.__queueFixture = { entered: false, release: () => { journal.setCanvasJournalStorageDelay(null); release(); }, phase: () => progress.projectSyncProgress("media-canvas", originalScope)?.phase };
                let held = false;
                journal.setCanvasJournalStorageDelay({ beforeSet: async () => {
                    if (held) return;
                    held = true;
                    state.entered = true;
                    await gate;
                } });
            });
            await frame.getByRole("button", { name: "确认裁切", exact: true }).click();
            await page.waitForFunction(() => document.querySelector('iframe[title="团队画布"]')?.contentWindow?.__queueFixture?.entered, null, { timeout: 30000 });
            assert.ok(calls.includes("POST /api/team/assets"));
            await frame.locator("body").evaluate(async (_, change) => {
                const scope = await import("/src/lib/user-scope.ts");
                if (change === "scope-return") {
                    const original = scope.getActiveUserScope();
                    scope.setActiveUserScope("fixture-temporary-scope", { persist: false });
                    scope.setActiveUserScope(original, { persist: false });
                } else {
                    const sessions = await import("/src/services/team-canvas-session.ts");
                    const original = sessions.getTeamCanvasSession();
                    sessions.endTeamCanvasSession(original);
                    const member = change === "member" ? { ...original.auth.member, id: "other-member" } : original.auth.member;
                    const replacement = sessions.startTeamCanvasSession({ session: "fixture-replacement", member }, original.canvasId);
                    if (change === "member") scope.setActiveUserScope(replacement.scope, { persist: false });
                }
                window.__queueFixture.release();
            }, mode);
            await page.waitForFunction(() => document.querySelector('iframe[title="团队画布"]')?.contentWindow?.__queueFixture?.phase() === "error", null, { timeout: 30000 });
            if (mode !== "member") {
                const recovery = await frame.locator("body").evaluate(async () => {
                    const repository = await import("/src/services/local-workspace-repository.ts");
                    try { await repository.syncLocalCanvasProjectToBackend("media-canvas"); return "unexpected success"; }
                    catch (error) { return error.message; }
                });
                assert.match(recovery, /之前会话的画布提交结果尚未确认/);
            }
            assert.ok(resources.has("uploaded-1"));
            assert.equal(commits.length, 0);
            assert.equal(calls.some(call => call === "PUT /api/team/canvases/media-canvas"), false);
            assert.equal(calls.some(call => /^DELETE \/api\/team\/(resources|assets)/.test(call)), false);
            assert.ok(calls.every(call => call.includes(" /api/team/")));
            assert.deepEqual(blocked, []);
            assert.deepEqual(errors, []);
        } finally {
            await frame.locator("body").evaluate(() => window.__queueFixture?.release()).catch(() => undefined);
            await context.close();
        }
    });
}

test("个人画布队列在浏览器中继续使用个人提交与回读", { timeout: 120000 }, async () => {
    const context = await browser.newContext();
    const page = await context.newPage();
    const calls = [];
    const blocked = [];
    let canvas = {
        id: "personal-canvas", title: "个人原画布", revision: 1, createdAt: stamp, updatedAt: stamp,
        nodes: [], connections: [], chatSessions: [], activeChatId: null, backgroundMode: "grid", showImageInfo: false,
        viewport: { x: 0, y: 0, k: 1 }, directorScenes: [],
    };
    await context.route("**/*", async route => {
        const request = route.request();
        const url = new URL(request.url());
        if (url.origin !== origin) { blocked.push(url.origin); return route.abort(); }
        if (!url.pathname.startsWith("/api/")) return route.continue();
        calls.push(`${request.method()} ${url.pathname}`);
        const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
        if (url.pathname === "/api/canvas-projects/personal-canvas" && request.method() === "GET") return reply({ project: canvas });
        if (url.pathname === "/api/ops/canvas.document.commit" && request.method() === "POST") {
            const body = request.postDataJSON();
            assert.equal(body.params.expectedRevision, canvas.revision);
            canvas = { ...canvas, ...body.params.document, id: canvas.id, revision: canvas.revision + 1 };
            return reply({ op: "canvas.document.commit", opId: body.opId, replayed: false, revision: canvas.revision, result: { canvasId: canvas.id, revision: canvas.revision, title: canvas.title } });
        }
        return route.fulfill({ status: 404, json: { code: 404, msg: "unhandled fixture endpoint" } });
    });
    try {
        await page.goto(`${origin}/fixture-personal`);
        const saved = await page.evaluate(async () => {
            const scope = await import("/src/lib/user-scope.ts");
            scope.setActiveUserScope("personal-fixture", { persist: false });
            const repository = await import("/src/services/local-workspace-repository.ts");
            const sync = await import("/src/services/local-workspace-sync.ts");
            const request = await import("/src/services/api/request.ts");
            await repository.openLocalCanvasProjectFromBackend("personal-canvas");
            await sync.syncLocalCanvasSnapshot("personal-canvas", { nodes: [{ id: "personal-node", type: "text", title: "个人编辑", position: { x: 0, y: 0 }, width: 100, height: 100, metadata: { content: "fixture" } }], connections: [] });
            return request.http.get("/canvas-projects/personal-canvas");
        });
        assert.equal(saved.project.nodes[0].title, "个人编辑");
        assert.equal(saved.project.revision, 2);
        assert.ok(calls.includes("POST /api/ops/canvas.document.commit"));
        assert.ok(calls.filter(call => call === "GET /api/canvas-projects/personal-canvas").length >= 2);
        assert.equal(calls.some(call => call.includes("/api/team/")), false);
        assert.deepEqual(blocked, []);
    } finally {
        await context.close();
    }
});
