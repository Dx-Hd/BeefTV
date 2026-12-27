import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { chromium } from "playwright";

const origin = process.env.TEAM_UNIFIED_FIXTURE_URL;

test("视频节点派生首帧随团队会话重登和切换隔离", { skip: origin !== "http://127.0.0.1:4318", timeout: 120000 }, async () => {
    const video = await readFile(new URL("../../backend/internal/app/testdata/reference-fragmented-30fps.mp4", import.meta.url));
    const preview = await readFile(new URL("../public/short-drama-styles/urban-live-action.jpg", import.meta.url));
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, serviceWorkers: "block" });
    await context.routeWebSocket("**/*", socket => socket.close());
    const page = await context.newPage();
    const requests = [];
    const errors = [];
    let releaseSecond, releaseThird, finishThird;
    const secondGate = new Promise(resolve => { releaseSecond = resolve; });
    const thirdGate = new Promise(resolve => { releaseThird = resolve; });
    const thirdFinished = new Promise(resolve => { finishThird = resolve; });
    page.on("pageerror", error => errors.push(error.message));
    await context.route("**/*", async route => {
        const request = route.request();
        const url = new URL(request.url());
        if (url.origin !== origin) return route.abort();
        if (url.pathname !== "/personal-video.mp4" && !url.pathname.startsWith("/api/")) return route.continue();
        const authorization = request.headers().authorization || "";
        requests.push({ path: url.pathname, authorization, teamFrame: Boolean(request.frame().parentFrame()), method: request.method() });
        if (url.pathname === "/personal-video.mp4") return route.fulfill({ status: 200, contentType: "video/mp4", body: video });
        if (url.pathname === "/api/team/resources/video/thumbnail") {
            if (authorization === "Bearer fixture-second") await secondGate;
            if (authorization === "Bearer fixture-third") await thirdGate;
            try { await route.fulfill({ status: 200, contentType: "image/jpeg", body: preview }); }
            catch (error) { if (authorization !== "Bearer fixture-third") throw error; }
            finally { if (authorization === "Bearer fixture-third") finishThird(); }
            return;
        }
        return route.fulfill({ status: 404, json: { code: 404, msg: "未配置的测试接口" } });
    });
    const nextPaint = frame => frame.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    try {
        await page.goto(`${origin}/team.html`);
        await page.evaluate(async () => { window.__drawingPreviewTest = await import("/test/fixtures/team-canvas-drawing-preview-harness.tsx"); window.__drawingPreviewTest.showVideo(true); });
        await page.locator('[data-test="drawing-preview"]').scrollIntoViewIfNeeded();
        await page.waitForFunction(() => document.querySelector('[data-test="drawing-preview"] img')?.getAttribute("src")?.startsWith("blob:"), null, { timeout: 30000 });
        assert.ok(requests.some(item => !item.teamFrame && item.path === "/personal-video.mp4"));
        await page.evaluate(() => {
            const frame = document.createElement("iframe");
            frame.id = "video-frame";
            frame.width = "700";
            frame.height = "600";
            frame.src = "/team.html?editor=1";
            document.body.append(frame);
        });
        const frame = await (await page.locator("#video-frame").elementHandle()).contentFrame();
        assert.ok(frame);
        await frame.waitForURL(/editor=1/);
        await frame.evaluate(async () => { window.__drawingPreviewTest = await import("/test/fixtures/team-canvas-drawing-preview-harness.tsx"); window.__drawingPreviewTest.showVideo(); });
        await frame.locator('[data-test="drawing-preview"]').scrollIntoViewIfNeeded();
        await nextPaint(frame);
        assert.equal(await frame.locator('[data-test="drawing-preview"] img').count(), 0);
        assert.equal(requests.some(item => item.teamFrame && item.path.startsWith("/api/")), false);
        const firstRequest = page.waitForRequest(request => new URL(request.url()).pathname === "/api/team/resources/video/thumbnail" && request.headers().authorization === "Bearer fixture-first");
        await frame.evaluate(() => { window.__drawingPreviewTest.start("same-member", "first"); window.__drawingPreviewTest.showVideo(); });
        await firstRequest;
        await frame.waitForFunction(() => document.querySelector('[data-test="drawing-preview"] img')?.getAttribute("src")?.startsWith("blob:"), null, { timeout: 30000 });
        const image = frame.locator('[data-test="drawing-preview"] img');
        const firstUrl = await image.getAttribute("src");
        const secondRequest = page.waitForRequest(request => new URL(request.url()).pathname === "/api/team/resources/video/thumbnail" && request.headers().authorization === "Bearer fixture-second");
        await frame.evaluate(() => { window.__drawingPreviewTest.end(); window.__drawingPreviewTest.start("same-member", "second"); window.__drawingPreviewTest.showVideo(); });
        await secondRequest;
        await nextPaint(frame);
        assert.equal(await image.count(), 0);
        releaseSecond();
        await frame.waitForFunction(previous => { const src = document.querySelector('[data-test="drawing-preview"] img')?.getAttribute("src"); return src?.startsWith("blob:") && src !== previous; }, firstUrl, { timeout: 30000 });
        const secondUrl = await image.getAttribute("src");
        const thirdRequest = page.waitForRequest(request => new URL(request.url()).pathname === "/api/team/resources/video/thumbnail" && request.headers().authorization === "Bearer fixture-third");
        await frame.evaluate(() => { window.__drawingPreviewTest.end(); window.__drawingPreviewTest.start("same-member", "third"); window.__drawingPreviewTest.showVideo(); });
        await thirdRequest;
        await nextPaint(frame);
        assert.equal(await image.count(), 0);
        const fourthRequest = page.waitForRequest(request => new URL(request.url()).pathname === "/api/team/resources/video/thumbnail" && request.headers().authorization === "Bearer fixture-fourth");
        await frame.evaluate(() => { window.__drawingPreviewTest.end(); window.__drawingPreviewTest.start("same-member", "fourth"); window.__drawingPreviewTest.showVideo(); });
        await fourthRequest;
        await frame.waitForFunction(previous => { const src = document.querySelector('[data-test="drawing-preview"] img')?.getAttribute("src"); return src?.startsWith("blob:") && src !== previous; }, secondUrl, { timeout: 30000 });
        const fourthUrl = await image.getAttribute("src");
        releaseThird();
        await thirdFinished;
        await nextPaint(frame);
        assert.equal(await image.getAttribute("src"), fourthUrl);
        await frame.evaluate(() => { window.__drawingPreviewTest.end(); window.__drawingPreviewTest.showVideo(); });
        await nextPaint(frame);
        assert.equal(await image.count(), 0);
        assert.equal(requests.some(item => item.teamFrame && item.path.startsWith("/api/resources/")), false);
        assert.ok(requests.filter(item => item.teamFrame).every(item => item.method === "GET"));
        assert.ok(!requests.some(item => item.teamFrame && item.path.endsWith("/file")));
        assert.deepEqual(errors, []);
    } catch (error) {
        console.error({ requests, errors });
        throw error;
    } finally {
        releaseSecond();
        releaseThird();
        await context.close();
        await browser.close();
    }
});

test("团队视频在浏览器本地生成兼容预览并隔离会话", { skip: !origin, timeout: 180000 }, async () => {
    const original = await readFile(new URL("../../backend/internal/app/testdata/reference-fragmented-30fps.mp4", import.meta.url));
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ serviceWorkers: "block" });
    const page = await context.newPage();
    await page.addInitScript(() => {
        const NativeWorker = window.Worker;
        window.Worker = class extends NativeWorker {
            postMessage(message, transfer) {
                if (message?.type === "EXEC" && window.fixtureOnExec) {
                    const action = window.fixtureOnExec;
                    window.fixtureOnExec = null;
                    queueMicrotask(action);
                }
                return super.postMessage(message, transfer || []);
            }
        };
    });
    const requests = [], errors = [];
    let source;
    let gate, requested;
    page.on("pageerror", error => errors.push(error.message));
    await context.route("**/*", async route => {
        const request = route.request(), url = new URL(request.url());
        if (url.origin !== origin) { errors.push(`外部请求 ${url.origin}`); return route.abort(); }
        if (!url.pathname.startsWith("/api/")) return route.continue();
        requests.push({ method: request.method(), path: url.pathname, authorization: request.headers().authorization || "" });
        if (url.pathname === "/api/team/resources/compatible-source/file" && source) {
            if (gate) { requested(); await gate; }
            return route.fulfill({ status: 200, contentType: "video/x-msvideo", body: source }).catch(() => {});
        }
        return route.fulfill({ status: 404, json: { code: 404, msg: "未配置的测试接口" } });
    });
    try {
        await page.goto(`${origin}/team.html`);
        const generated = await page.evaluate(async data => {
            const { createFFmpegSession } = await import("/src/lib/canvas/canvas-ffmpeg-session.ts");
            const worker = createFFmpegSession();
            try {
                return await worker.withLease(async ({ ffmpeg }) => {
                    await ffmpeg.writeFile("fixture.mp4", new Uint8Array(data));
                    const code = await ffmpeg.exec(["-y", "-i", "fixture.mp4", "-c:v", "mpeg4", "-an", "fixture.avi"]);
                    if (code !== 0) throw new Error(`fixture 编码失败 ${code}`);
                    return Array.from(await ffmpeg.readFile("fixture.avi"));
                });
            } finally { worker.dispose(); }
        }, Array.from(original));
        source = Buffer.from(generated);
        assert.ok(source.length > 0);
        const result = await page.evaluate(async () => {
            const { startTeamCanvasSession } = await import("/src/services/team-canvas-session.ts");
            const { setActiveUserScope } = await import("/src/lib/user-scope.ts");
            const { resolveResourceVideoPlayback } = await import("/src/services/resource-video-playback.ts");
            const auth = { session: "fixture-viewer", member: { id: "viewer", teamId: "team", login: "viewer", displayName: "查看成员", role: "viewer", active: true } };
            window.fixtureSession = startTeamCanvasSession(auth, "canvas");
            setActiveUserScope(window.fixtureSession.scope, { persist: false });
            const playback = await resolveResourceVideoPlayback("resource:compatible-source", "", new AbortController().signal, true);
            if (typeof playback === "string") throw new Error("未返回认证的视频内容");
            const url = URL.createObjectURL(playback.blob);
            const video = document.createElement("video");
            video.muted = true;
            video.controls = true;
            video.src = url;
            document.body.append(video);
            try {
                await new Promise((resolve, reject) => {
                    const timer = setTimeout(() => reject(new Error("视频未能播放")), 15000);
                    video.addEventListener("loadeddata", () => { clearTimeout(timer); resolve(); }, { once: true });
                    video.addEventListener("error", () => { clearTimeout(timer); reject(new Error("视频解码失败")); }, { once: true });
                });
                await video.play();
                return { compatible: playback.compatible, type: playback.blob.type, bytes: playback.blob.size, width: video.videoWidth, height: video.videoHeight, paused: video.paused };
            } finally { video.remove(); URL.revokeObjectURL(url); }
        });
        assert.equal(result.compatible, true);
        assert.equal(result.type, "video/mp4");
        assert.ok(result.bytes > 0 && result.width > 0 && result.height > 0);
        assert.equal(result.paused, false);
        assert.ok(requests.some(item => item.path === "/api/team/resources/compatible-source/file" && item.authorization === "Bearer fixture-viewer"));
        const switchedDuringEncoding = await page.evaluate(async () => {
            const { endTeamCanvasSession, startTeamCanvasSession } = await import("/src/services/team-canvas-session.ts");
            const { resolveResourceVideoPlayback } = await import("/src/services/resource-video-playback.ts");
            window.fixtureOnExec = () => {
                const previous = window.fixtureSession;
                endTeamCanvasSession(previous);
                window.fixtureSession = startTeamCanvasSession({ ...previous.auth, session: "fixture-relogin" }, previous.canvasId);
            };
            try {
                await resolveResourceVideoPlayback("resource:compatible-source", "", new AbortController().signal, true);
                return false;
            } catch { return true; }
        });
        assert.equal(switchedDuringEncoding, true);
        assert.equal(await page.evaluate(() => window.fixtureSession.auth.session), "fixture-relogin");
        let release;
        const arrived = new Promise(resolve => { requested = resolve; });
        gate = new Promise(resolve => { release = resolve; });
        await page.evaluate(async () => {
            const { resolveResourceVideoPlayback } = await import("/src/services/resource-video-playback.ts");
            window.previewResult = "pending";
            void resolveResourceVideoPlayback("resource:compatible-source", "", new AbortController().signal, true)
                .then(() => { window.previewResult = "stale-success"; }, () => { window.previewResult = "blocked"; });
        });
        await arrived;
        await page.evaluate(async () => {
            const { setActiveUserScope } = await import("/src/lib/user-scope.ts");
            setActiveUserScope("other", { persist: false });
            setActiveUserScope(window.fixtureSession.scope, { persist: false });
        });
        release();
        await page.waitForFunction(() => window.previewResult === "blocked");
        assert.equal(requests.some(item => item.path.startsWith("/api/resources/")), false);
        assert.deepEqual(errors, []);
    } finally {
        await context.close();
        await browser.close();
    }
});
