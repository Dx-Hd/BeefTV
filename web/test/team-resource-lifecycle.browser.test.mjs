import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { chromium } from "playwright";
import { createServer } from "vite";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const fixturePath = "/test/fixtures/team-resource-lifecycle-harness.html";
const pixel = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO7cpssAAAAASUVORK5CYII=", "base64");

async function nextPaint(frame) {
    await frame.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
}

test("团队 iframe 在会话和模块切换期间不请求个人资源", { timeout: 120000 }, async () => {
    const preview = await readFile(path.join(root, "public/short-drama-styles/urban-live-action.jpg"));
    const sandbox = await mkdtemp(path.join(tmpdir(), "team-resource-fixture-"));
    const vite = await createServer({ root, configFile: false, envDir: sandbox, cacheDir: path.join(sandbox, "vite-cache"), envPrefix: "SYNTHETIC_FIXTURE_", resolve: { alias: { "@": path.join(root, "src") } }, esbuild: { jsx: "automatic" }, server: { host: "127.0.0.1", port: 0, strictPort: true, watch: { ignored: ["**/*"] } }, logLevel: "silent" });
    let browser;
    let releaseDelayed = () => {};
    let releaseFirstModel = () => {};
    let releaseSecondModel = () => {};
    try {
        await vite.listen();
        const address = vite.httpServer.address();
        const origin = `http://127.0.0.1:${address.port}`;
        browser = await chromium.launch({ headless: true });
        const context = await browser.newContext();
        const page = await context.newPage();
        const apiRequests = [], errors = [];
        const triangle = JSON.parse(await readFile(path.join(root, "public/canvas/models/director-repro-triangle.gltf"), "utf8"));
        const modelBuffer = Buffer.from(triangle.buffers[0].uri.split(",")[1], "base64");
        const model = (suffix) => {
            const document = structuredClone(triangle);
            document.buffers[0].uri = suffix === "unsafe" ? `${origin}/api/private/model-buffer.bin` : `${origin}/api/resources/model-buffer-${suffix}/file`;
            document.images = [{ uri: `${origin}/api/resources/model-texture-${suffix}/file` }];
            document.textures = [{ source: 0 }];
            document.materials[0].pbrMetallicRoughness.baseColorTexture = { index: 0 };
            return document;
        };
        let failTeam = true;
        const delayed = new Promise((resolve) => { releaseDelayed = resolve; });
        const firstModel = new Promise((resolve) => { releaseFirstModel = resolve; });
        const secondModel = new Promise((resolve) => { releaseSecondModel = resolve; });
        page.on("pageerror", (error) => errors.push(error.message));
        await context.route("**/*", async (route) => {
            const request = route.request();
            const url = new URL(request.url());
            if (url.origin !== origin) return route.abort();
            if (!url.pathname.startsWith("/api/")) return route.continue();
            apiRequests.push({ path: url.pathname, type: request.resourceType(), authorization: request.headers().authorization || "", scope: request.frame().parentFrame() ? "team" : "personal" });
            if (url.pathname.endsWith("/thumbnail") && (!url.pathname.startsWith("/api/team/") || !failTeam)) {
                return route.fulfill({ contentType: "image/jpeg", body: preview });
            }
            if (url.pathname.endsWith("/playback-access")) return route.fulfill({ status: 404, json: { code: 404, msg: "legacy server" } });
            if (["/api/resources/linked-video-personal/file", "/api/team/resources/linked-video-ok/file", "/api/team/resources/story-video/file"].includes(url.pathname)) {
                return route.fulfill({ contentType: "video/mp4", body: await readFile(path.join(root, "../backend/internal/app/testdata/reference-fragmented-30fps.mp4")) });
            }
            if (url.pathname === "/api/team/resources" && request.method() === "POST") {
                const body = request.postDataBuffer();
                const boundary = request.headers()["content-type"].match(/boundary=([^;]+)/)?.[1];
                const fileHeader = body?.indexOf(Buffer.from("filename=")) ?? -1;
                const fileStart = fileHeader >= 0 ? body.indexOf(Buffer.from("\r\n\r\n"), fileHeader) + 4 : -1;
                const fileEnd = fileStart >= 4 && boundary ? body.indexOf(Buffer.from(`\r\n--${boundary}`), fileStart) : -1;
                if (fileEnd < fileStart) throw new Error("synthetic upload has no file");
                return route.fulfill({ json: { code: 0, data: { id: "converted-image", kind: "image", status: "ready", mimeType: "image/png", size: fileEnd - fileStart, width: 1, height: 1 } } });
            }
            const modelMatch = url.pathname.match(/^\/api\/(?:team\/)?resources\/model-(personal|ok|unsafe|delayed)\/file$/);
            if (modelMatch) return route.fulfill({ json: model(modelMatch[1]) });
            if (url.pathname === "/api/team/resources/model-buffer-delayed/file") {
                await (request.headers().authorization === "Bearer synthetic-session" ? firstModel : secondModel);
                return route.fulfill({ contentType: "application/octet-stream", body: modelBuffer });
            }
            if (/^\/api\/(?:team\/)?resources\/model-buffer-(?:personal|ok)\/file$/.test(url.pathname)) return route.fulfill({ contentType: "application/octet-stream", body: modelBuffer });
            if (/^\/api\/(?:team\/)?resources\/model-texture-(?:personal|ok|delayed)\/file$/.test(url.pathname)) return route.fulfill({ contentType: "image/png", body: pixel });
            if (!request.frame().parentFrame() && /^\/api\/resources\/(?:extended-[ab]|director|screenshot|history|billboard)-personal\/file$/.test(url.pathname)) return route.fulfill({ contentType: "image/png", body: pixel });
            if (url.pathname === "/api/team/resources/delayed/file") { await delayed; return route.fulfill({ contentType: "image/png", body: pixel }); }
            if (url.pathname.startsWith("/api/team/resources/") && !failTeam) return route.fulfill({ contentType: "image/png", body: pixel });
            return route.fulfill({ status: 404, json: { code: 404, msg: "synthetic" } });
        });
        await page.goto(`${origin}${fixturePath}`);
        await page.waitForFunction(() => Boolean(window.resourceFixture));
        const personal = await page.evaluate(() => window.resourceFixture.urls("own", "/api/resources/own/file"));
        await page.evaluate(() => window.resourceFixture.canvasImage("/api/resources/personal/file"));
        await page.locator('img[alt="画布素材"]').waitFor({ state: "attached" });
        assert.equal(await page.locator('img[alt="画布素材"]').getAttribute("src"), "/api/resources/personal/file");
        await page.evaluate(() => window.resourceFixture.nodeImage("/api/resources/personal-node/file"));
        await page.waitForFunction(() => document.querySelector('[data-test="node-image"]')?.getAttribute("src") === "/api/resources/personal-node/file");
        const personalInline = await page.evaluate(() => window.resourceFixture.inline("/api/resources/personal-inline/file"));
        assert.match(personalInline, /<img[^>]+src="\/api\/resources\/personal-inline\/file"/);
        await page.evaluate(() => window.resourceFixture.angle("/api/resources/angle-personal/file"));
        await page.locator(".canvas-angle-scene img").waitFor({ state: "attached" });
        assert.equal(await page.locator(".canvas-angle-scene img").getAttribute("src"), "/api/resources/angle-personal/file");
        await page.evaluate(() => window.resourceFixture.composer("/api/resources/composer-personal/file"));
        await page.locator('[data-reference-node-id="config-image"] img').waitFor({ state: "attached" });
        assert.match(await page.locator('[data-reference-node-id="config-image"] img').getAttribute("src"), /^blob:/);
        assert.ok(apiRequests.some((r) => r.path === "/api/resources/composer-personal/thumbnail" && r.scope === "personal"));
        await page.evaluate(() => window.resourceFixture.folderBrowser("personal"));
        await page.locator('[data-folder-browser-card]').first().waitFor({ state: "attached" });
        for (const name of ["image-personal", "video-personal"]) {
            assert.match(await page.locator(`img[alt="${name}"]`).getAttribute("src"), /^blob:/);
            assert.ok(apiRequests.some((r) => r.path === `/api/resources/${name}/thumbnail` && r.scope === "personal"));
            assert.ok(!apiRequests.some((r) => r.path === `/api/resources/${name}/file`));
        }
        assert.equal(await page.locator("video").count(), 0);
        assert.equal(await page.locator("audio").getAttribute("src"), "/api/resources/audio-personal/file");
        await page.evaluate(() => window.resourceFixture.extended("personal"));
        await page.locator('[data-test="extended-compare"] img').first().waitFor();
        await page.locator('[data-test="extended-conversion"] img').waitFor();
        for (const section of ["extended-compare", "extended-color", "extended-panorama", "extended-critique", "extended-conversion", "extended-director", "extended-screenshots", "extended-history"]) {
            const images = page.locator(`[data-test="${section}"] img`);
            await images.first().waitFor();
            const sources = await images.evaluateAll((values) => values.map((image) => image.getAttribute("src")));
            assert.ok(sources.length > 0 && sources.every((src) => src?.startsWith("/api/resources/")), `personal ${section}: ${sources}`);
        }
        for (const [type, tag] of [["image", "img"], ["video", "video"], ["audio", "audio"]]) {
            await page.evaluate((kind) => window.resourceFixture.linkedPreview(kind, "personal"), type);
            await page.locator(`[data-test="linked-preview"] ${tag}`).waitFor({ state: "attached" });
            const expected = `/api/resources/linked-${type}-personal/file` + (type === "video" ? "?variant=playback&proxy=1" : "");
            await page.waitForFunction(([tag, url]) => document.querySelector(`[data-test="linked-preview"] ${tag}`)?.getAttribute("src") === url, [tag, expected]);
        }
        await page.evaluate(() => window.resourceFixture.directorModel("/api/resources/model-personal/file"));
        await page.waitForFunction(() => document.querySelector('[data-test="director-model-ready"]')?.textContent === "ready", null, { timeout: 10000 }).catch(async (error) => {
            throw new Error(`personal model did not load: ${JSON.stringify({ body: await page.locator('[data-test="director-model"]').innerText().catch(() => ""), requests: apiRequests.filter((request) => request.path.includes("model-")), errors, error: error.message })}`);
        });
        assert.ok(apiRequests.some((request) => request.path === "/api/resources/model-buffer-personal/file"));
        assert.ok(apiRequests.some((request) => request.path === "/api/resources/model-texture-personal/file"));
        await page.evaluate(() => window.resourceFixture.clear());
        await page.evaluate((src) => { const frame = document.createElement("iframe"); frame.id = "team-frame"; frame.width = "1200"; frame.height = "900"; frame.src = src; document.body.append(frame); }, `${origin}${fixturePath}?editor=1`);
        const frameElement = await page.locator("#team-frame").elementHandle();
        let frame = await frameElement.contentFrame();
        await frame.waitForFunction(() => Boolean(window.resourceFixture));
        await frame.evaluate(() => window.resourceFixture.directorModel("/api/resources/model-no-session/file"));
        await frame.locator('[data-test="director-model"] canvas').waitFor({ state: "visible" });
        await nextPaint(frame);
        assert.equal(apiRequests.some((request) => request.path.includes("model-no-session")), false);
        for (const [type, tag] of [["image", "img"], ["video", "video"], ["audio", "audio"]]) {
            await frame.evaluate((kind) => window.resourceFixture.linkedPreview(kind, "wait"), type);
            if (type === "video") {
                await frame.locator('[data-test="linked-preview"] [role="status"]').waitFor({ state: "attached" });
                assert.equal(await frame.locator('[data-test="linked-preview"] video[src]').count(), 0);
                assert.equal(apiRequests.some((request) => request.path.includes("linked-video-wait")), false);
                continue;
            }
            await frame.locator(`[data-test="linked-preview"] ${tag}`).waitFor({ state: "attached" });
            await nextPaint(frame);
            assert.equal(await frame.locator(`[data-test="linked-preview"] ${tag}`).getAttribute("src"), null);
        }
        await frame.evaluate(() => window.resourceFixture.extended("wait"));
        await frame.locator('[data-test="extended-conversion"]').waitFor();
        await nextPaint(frame);
        assert.deepEqual(await frame.locator('[data-test^="extended-"] img[src]').count(), 0);
        await frame.evaluate(() => window.resourceFixture.nodeImage("/api/resources/node-wait/file"));
        await frame.locator('[data-test="node-image"]').waitFor({ state: "attached" });
        await nextPaint(frame);
        assert.equal(await frame.locator('[data-test="node-image"]').getAttribute("src"), null);
        assert.match(await frame.evaluate(() => window.resourceFixture.inline("/api/resources/inline-wait/file")), /<span/);
        await frame.evaluate(() => window.resourceFixture.angle("/api/resources/angle-wait/file"));
        await frame.locator(".canvas-angle-scene img").waitFor({ state: "attached" });
        assert.equal(await frame.locator(".canvas-angle-scene img").getAttribute("src"), null);
        await frame.evaluate(() => window.resourceFixture.composer("/api/resources/composer-wait/file"));
        await frame.locator('[data-reference-node-id="config-image"]').waitFor({ state: "attached" });
        assert.equal(await frame.locator('[data-reference-node-id="config-image"] img').count(), 0);
        assert.equal(await frame.evaluate(() => window.resourceFixture.resolveMedia("", "/api/resources/media-wait/file")), "");
        await frame.evaluate(() => window.resourceFixture.folderBrowser("wait"));
        await frame.locator('[data-folder-browser-card]').first().waitFor({ state: "attached" });
        await nextPaint(frame);
        assert.equal(await frame.locator("video, img[alt='video-wait']").count(), 0);
        assert.equal(await frame.locator("audio").getAttribute("src"), null);
        const before = await frame.evaluate(async () => {
            const fixture = window.resourceFixture;
            const urls = fixture.urls("garment", "/api/resources/garment/file?legacy=1");
            fixture.image(urls.generated);
            return { context: fixture.context(), urls, absolute: fixture.urls("garment", `${location.origin}/api/resources/garment/file?legacy=1`).fallback, resolvedImage: await fixture.resolveImage("resource:garment", "/api/resources/garment/file"), fresh: await fixture.freshUrls("garment") };
        });
        await frame.evaluate(() => window.resourceFixture.reference("/api/resources/persisted/file", "resource:persisted"));
        await frame.locator('[data-test="reference"]').waitFor({ state: "attached" });
        await nextPaint(frame);
        await frame.evaluate((src) => window.resourceFixture.reference(src, "resource:garment"), `data:image/png;base64,${pixel.toString("base64")}`);
        await nextPaint(frame);
        await frame.evaluate(() => window.resourceFixture.cached("/api/%72esources/encoded/file"));
        await frame.locator('[data-test="unavailable"]').waitFor({ state: "attached" });
        await frame.evaluate(() => window.resourceFixture.folder("/api/resources/folder-image/file"));
        await frame.locator(".canvas-folder-preview").waitFor({ state: "attached" });
        await nextPaint(frame);
        await frame.evaluate(() => window.resourceFixture.cached("/api/resources/prestart/file", "resource:prestart"));
        await frame.locator('[data-test="unavailable"]').waitFor({ state: "attached" });
        await frame.evaluate(() => window.resourceFixture.start());
        failTeam = false;
        const prestartRequest = page.waitForRequest((request) => new URL(request.url()).pathname === "/api/team/resources/prestart/file");
        await frame.evaluate(() => window.resourceFixture.cached("/api/resources/prestart/file", "resource:prestart"));
        await prestartRequest;
        await frame.waitForFunction(() => document.querySelector('img[alt="素材"]')?.getAttribute("src")?.startsWith("blob:"));
        for (const [type, tag] of [["image", "img"], ["video", "video"], ["audio", "audio"]]) {
            const linkedRequest = page.waitForRequest((request) => new URL(request.url()).pathname === `/api/team/resources/linked-${type}-ok/file`);
            await frame.evaluate((kind) => window.resourceFixture.linkedPreview(kind, "ok"), type);
            assert.equal((await linkedRequest).headers().authorization, "Bearer synthetic-session");
            await frame.waitForFunction((selector) => document.querySelector(selector)?.getAttribute("src")?.startsWith("blob:"), `[data-test="linked-preview"] ${tag}`);
        }
        await frame.evaluate(() => window.resourceFixture.directorModel("/api/resources/model-ok/file"));
        await frame.waitForFunction(() => document.querySelector('[data-test="director-model-ready"]')?.textContent === "ready");
        for (const name of ["model-ok", "model-buffer-ok", "model-texture-ok"]) {
            assert.ok(apiRequests.some((request) => request.path === `/api/team/resources/${name}/file` && request.authorization === "Bearer synthetic-session"));
        }
        await frame.evaluate(() => window.resourceFixture.directorModel("/api/resources/model-unsafe/file"));
        await frame.getByText("1 个 3D 模型加载失败").waitFor({ state: "visible" });
        assert.equal(apiRequests.some((request) => request.path === "/api/private/model-buffer.bin"), false);
        await frame.evaluate(() => window.resourceFixture.directorModel("/canvas/models/quaternius-standard-male.glb"));
        await frame.waitForFunction(() => document.querySelector('[data-test="director-model-ready"]')?.textContent === "ready");
        const firstModelRequest = page.waitForRequest((request) => new URL(request.url()).pathname === "/api/team/resources/model-buffer-delayed/file" && request.headers().authorization === "Bearer synthetic-session");
        await frame.evaluate(() => window.resourceFixture.directorModel("/api/resources/model-delayed/file"));
        await firstModelRequest;
        const secondModelRequest = page.waitForRequest((request) => new URL(request.url()).pathname === "/api/team/resources/model-buffer-delayed/file" && request.headers().authorization === "Bearer new-session");
        await frame.evaluate(() => { window.resourceFixture.end(); window.resourceFixture.start("new-session"); window.resourceFixture.directorModel("/api/resources/model-delayed/file"); });
        await secondModelRequest;
        const firstModelResponse = page.waitForResponse((response) => new URL(response.url()).pathname === "/api/team/resources/model-buffer-delayed/file" && response.request().headers().authorization === "Bearer synthetic-session");
        releaseFirstModel();
        await firstModelResponse;
        await nextPaint(frame);
        assert.equal(await frame.locator('[data-test="director-model-ready"]').innerText(), "waiting");
        releaseSecondModel();
        await frame.waitForFunction(() => document.querySelector('[data-test="director-model-ready"]')?.textContent === "ready");
        await frame.evaluate(() => { window.resourceFixture.end(); window.resourceFixture.start(); window.resourceFixture.clear(); });
        failTeam = true;
        await frame.evaluate(() => window.resourceFixture.cached("/api/resources/fallback/file", "resource:fallback"));
        await frame.waitForFunction(() => Boolean(document.querySelector('[data-test="unavailable"], img[src*="/api/resources/fallback/file"]')));
        await nextPaint(frame);
        await frame.evaluate(() => window.resourceFixture.clear());
        failTeam = false;
        await frame.evaluate(() => window.resourceFixture.cached("/api/resources/success/file", "resource:success"));
        await frame.waitForFunction(() => document.querySelector('img[alt="素材"]')?.getAttribute("src")?.startsWith("blob:"));
        const afterStart = await frame.evaluate(() => window.resourceFixture.urls("success", "/api/resources/success/file"));
        await frame.evaluate(() => window.resourceFixture.canvasImage("/api/team/resources/direct-team/file"));
        await frame.waitForFunction(() => document.querySelector('img[alt="画布素材"]')?.getAttribute("src")?.startsWith("blob:"));
        await frame.evaluate(() => window.resourceFixture.nodeImage("/api/resources/node-active/file"));
        await frame.waitForFunction(() => document.querySelector('[data-test="node-image"]')?.getAttribute("src")?.startsWith("blob:"));
        await frame.evaluate(() => window.resourceFixture.angle("/api/resources/angle-ok/file"));
        await frame.waitForFunction(() => document.querySelector('.canvas-angle-scene img')?.getAttribute("src")?.startsWith("blob:"));
        await frame.evaluate(() => window.resourceFixture.composer("/api/resources/composer-ok/file"));
        await frame.waitForFunction(() => document.querySelector('[data-reference-node-id="config-image"] img')?.getAttribute("src")?.startsWith("blob:"));
        await frame.evaluate(() => window.resourceFixture.folderBrowser("ok"));
        await frame.locator('[data-folder-browser-card]').filter({ hasText: "image-ok" }).scrollIntoViewIfNeeded();
        await frame.waitForFunction(() => {
            const image = document.querySelector('img[alt="image-ok"]');
            const video = document.querySelector('img[alt="video-ok"]');
            const audio = document.querySelector("audio");
            return image?.getAttribute("src")?.startsWith("blob:") && video?.getAttribute("src")?.startsWith("blob:") && !document.querySelector("video") && audio?.getAttribute("src")?.startsWith("blob:");
        }, null, { timeout: 7000 }).catch(async () => {
            const media = await frame.evaluate(() => [...document.querySelectorAll('[data-folder-browser-card] img, [data-folder-browser-card] video, [data-folder-browser-card] audio')].map((element) => ({ tag: element.tagName, alt: element.getAttribute("alt"), src: element.getAttribute("src"), poster: element.getAttribute("poster") })));
            throw new Error(`folder media did not load: ${JSON.stringify({ media, requests: apiRequests.filter((request) => request.path.includes("-ok")), errors })}`);
        });
        await frame.evaluate(() => window.resourceFixture.character("/api/resources/character-ok/file"));
        await frame.waitForFunction(() => document.querySelector('img[alt="character"]')?.getAttribute("src")?.startsWith("blob:"));
        await frame.evaluate(() => window.resourceFixture.search("/api/resources/search-ok/file"));
        await frame.waitForFunction(() => document.querySelector('[role="option"] img')?.getAttribute("src")?.startsWith("blob:"));
        await frame.evaluate(() => window.resourceFixture.compare("/api/resources/compare-ok/file"));
        await frame.waitForFunction(() => document.querySelector('img[alt="版本图片"]')?.getAttribute("src")?.startsWith("blob:"));
        await frame.evaluate(() => window.resourceFixture.storyboard("video", "/api/resources/story-video/file", "/api/resources/story-poster/file"));
        await frame.getByRole("button", { name: "预览分镜素材" }).locator("img").waitFor({ state: "attached" });
        assert.ok(!apiRequests.some((request) => request.path === "/api/team/resources/story-video/file"));
        await frame.getByRole("button", { name: "预览分镜素材" }).click();
        await frame.waitForFunction(() => document.querySelector(".ant-modal video")?.getAttribute("src")?.startsWith("blob:"));
        const billboardRequest = page.waitForRequest((request) => new URL(request.url()).pathname === "/api/team/resources/billboard-ok/file");
        await frame.evaluate(() => window.resourceFixture.extended("ok"));
        await billboardRequest;
        await frame.locator('[data-test="extended-billboard"] canvas').waitFor({ state: "visible" });
        await frame.waitForFunction(() => ["extended-compare", "extended-color", "extended-panorama", "extended-critique", "extended-conversion", "extended-director", "extended-screenshots", "extended-history"].every((section) => {
            const images = [...document.querySelectorAll(`[data-test="${section}"] img`)];
            return images.length > 0 && images.every((image) => image.getAttribute("src")?.startsWith("blob:"));
        }));
        await frame.locator('[data-test="extended-panorama"]').getByRole("button", { name: "进入环视" }).click();
        await frame.locator('[data-test="extended-panorama"] canvas').waitFor({ state: "visible" });
        const converted = page.waitForRequest((request) => request.method() === "POST" && new URL(request.url()).pathname === "/api/team/resources");
        await frame.locator('[data-test="extended-conversion"]').getByRole("button", { name: "开始转换" }).click();
        await converted;
        await frame.waitForFunction(() => window.resourceFixture.conversion()?.metadata?.mediaConversion?.status === "completed");
        assert.equal(await frame.evaluate(() => window.resourceFixture.conversion().metadata.storageKey), "resource:converted-image");
        await frame.waitForFunction(() => document.querySelector('[data-test="extended-conversion"] img[alt*="结果"]')?.getAttribute("src")?.startsWith("blob:"));
        const oldExtended = await frame.locator('[data-test="extended-color"] img').getAttribute("src");
        await frame.evaluate(() => { window.resourceFixture.end(); window.resourceFixture.start(); window.resourceFixture.extended("ok"); });
        await frame.waitForFunction((old) => { const src = document.querySelector('[data-test="extended-color"] img')?.getAttribute("src"); return src?.startsWith("blob:") && src !== old; }, oldExtended);
        await frame.evaluate(() => window.resourceFixture.clear());
        failTeam = true;
        const failedExtended = Promise.all(["extended-a", "extended-b", "director", "screenshot", "history", "billboard"].map((id) => page.waitForResponse((response) => new URL(response.url()).pathname === `/api/team/resources/${id}-failure/file`)));
        await frame.evaluate(() => window.resourceFixture.extended("failure"));
        await failedExtended;
        await nextPaint(frame);
        assert.equal(await frame.locator('[data-test^="extended-"] img[src]').count(), 0);
        for (const [type, tag] of [["image", "img"], ["video", "video"], ["audio", "audio"]]) {
            const failedLinked = page.waitForResponse((response) => new URL(response.url()).pathname === `/api/team/resources/linked-${type}-failure/file`);
            await frame.evaluate((kind) => window.resourceFixture.linkedPreview(kind, "failure"), type);
            await failedLinked;
            await nextPaint(frame);
            if (type === "video") {
                await frame.locator('[data-test="linked-preview"] [role="status"]').waitFor();
                assert.equal(await frame.locator('[data-test="linked-preview"] video[src]').count(), 0);
            } else assert.equal(await frame.locator(`[data-test="linked-preview"] ${tag}`).getAttribute("src"), null);
        }
        await frame.evaluate(() => window.resourceFixture.clear());
        const failedReads = Promise.all(["image", "video", "audio"].map((kind) => page.waitForResponse((response) => new URL(response.url()).pathname === `/api/team/resources/${kind}-failure/${kind === "audio" ? "file" : "thumbnail"}`)));
        await frame.evaluate(() => window.resourceFixture.folderBrowser("failure"));
        await frame.locator('[data-folder-browser-card]').filter({ hasText: "image-failure" }).scrollIntoViewIfNeeded();
        await failedReads;
        await nextPaint(frame);
        assert.equal(await frame.locator("video, img[alt='video-failure']").count(), 0);
        assert.equal(apiRequests.some((request) => request.path === "/api/team/resources/video-failure/file"), false);
        assert.equal(await frame.locator("audio").getAttribute("src"), null);
        assert.equal(await frame.locator('img[alt="image-failure"]').count(), 0);
        await frame.evaluate(() => window.resourceFixture.clear());
        failTeam = false;
        await frame.evaluate(() => window.resourceFixture.linkedPreview("image", "reauth"));
        await frame.waitForFunction(() => document.querySelector('img[alt="linked-image"]')?.getAttribute("src")?.startsWith("blob:"));
        const oldLinkedPreview = await frame.locator('img[alt="linked-image"]').getAttribute("src");
        await frame.evaluate(() => { window.resourceFixture.end(); window.resourceFixture.start(); window.resourceFixture.linkedPreview("image", "reauth"); });
        await frame.waitForFunction((previous) => { const src = document.querySelector('img[alt="linked-image"]')?.getAttribute("src"); return src?.startsWith("blob:") && src !== previous; }, oldLinkedPreview);
        const legacy = page.waitForRequest((request) => new URL(request.url()).pathname === "/api/team/resources/legacy-only/thumbnail");
        await frame.evaluate(() => window.resourceFixture.reference("/api/resources/legacy-only/file"));
        await legacy;
        await frame.waitForFunction(() => document.querySelector('[data-test="reference"]')?.getAttribute("src")?.startsWith("blob:"));
        const linked = page.waitForRequest((request) => new URL(request.url()).pathname === "/api/team/resources/linked/thumbnail");
        await frame.evaluate(() => window.resourceFixture.reference("", "resource:linked"));
        await linked;
        await frame.waitForFunction(() => document.querySelector('[data-test="reference"]')?.getAttribute("src")?.startsWith("blob:"));
        const oldUrl = await frame.locator('[data-test="reference"]').getAttribute("src");
        await frame.evaluate(() => { window.resourceFixture.end(); window.resourceFixture.start(); });
        const linkedAgain = page.waitForRequest((request) => new URL(request.url()).pathname === "/api/team/resources/linked/thumbnail");
        await frame.evaluate(() => window.resourceFixture.reference("", "resource:linked"));
        await linkedAgain;
        await frame.waitForFunction((previous) => { const src = document.querySelector('[data-test="reference"]')?.getAttribute("src"); return src?.startsWith("blob:") && src !== previous; }, oldUrl);
        const delayedRequest = page.waitForRequest((request) => new URL(request.url()).pathname === "/api/team/resources/delayed/file");
        await frame.evaluate(() => window.resourceFixture.cached("/api/resources/delayed/file", "resource:delayed"));
        await delayedRequest;
        await frame.evaluate(() => window.resourceFixture.end());
        releaseDelayed();
        await frame.locator('[data-test="unavailable"]').waitFor({ state: "attached" });
        await frame.evaluate(() => window.resourceFixture.clear());
        const afterEnd = await frame.evaluate(async () => ({ urls: window.resourceFixture.urls("after", "/api/resources/after/file"), fresh: await window.resourceFixture.freshUrls("after") }));
        const hotPath = "/test/fixtures/team-resource-hot-probe.ts";
        const hotModule = await vite.moduleGraph.getModuleByUrl(hotPath);
        assert.ok(hotModule);
        const hotCount = await frame.evaluate(() => window.resourceHotUpdates);
        vite.moduleGraph.invalidateModule(hotModule);
        vite.ws.send({ type: "update", updates: [{ type: "js-update", path: hotPath, acceptedPath: hotPath, timestamp: Date.now() }] });
        await frame.waitForFunction((count) => window.resourceHotUpdates > count, hotCount);
        assert.equal(await frame.evaluate(() => window.resourceHotUrl), "/api/team/resources/hot-probe/file");
        await Promise.all([frame.waitForNavigation({ waitUntil: "domcontentloaded" }), frame.evaluate(() => window.location.reload())]);
        frame = await frameElement.contentFrame();
        await frame.waitForFunction(() => Boolean(window.resourceFixture));
        const afterReload = await frame.evaluate(async () => ({ context: window.resourceFixture.context(), urls: window.resourceFixture.urls("reload", "/api/resources/reload/file"), fresh: await window.resourceFixture.freshUrls("reload") }));
        await nextPaint(frame);
        const personalRequests = apiRequests.filter((request) => request.scope === "team" && decodeURIComponent(request.path).startsWith("/api/resources/"));
        assert.equal(personal.generated, "/api/resources/own/file");
        assert.equal(before.context, true);
        assert.equal(before.absolute, "/api/team/resources/garment/file");
        assert.equal(before.resolvedImage, "");
        for (const stage of [before.urls, afterStart, afterEnd.urls, afterReload.urls]) {
            assert.equal(stage.generated.startsWith("/api/team/resources/"), true);
            assert.equal(stage.fallback.startsWith("/api/team/resources/"), true);
            assert.equal(stage.keyed.startsWith("/api/team/resources/"), true);
            assert.equal(stage.playback.startsWith("/api/team/resources/"), true);
        }
        assert.equal(before.fresh.startsWith("/api/team/resources/"), true);
        assert.equal(afterEnd.fresh.startsWith("/api/team/resources/"), true);
        assert.equal(afterReload.fresh.startsWith("/api/team/resources/"), true);
        assert.equal(afterReload.context, true);
        assert.deepEqual(personalRequests, []);
        for (const id of ["composer-ok", "image-ok", "video-ok", "story-poster"]) {
            assert.ok(apiRequests.some((request) => request.path === `/api/team/resources/${id}/thumbnail` && request.authorization === "Bearer synthetic-session"));
            assert.equal(apiRequests.some((request) => request.path === `/api/team/resources/${id}/file`), false);
        }
        for (const id of ["success", "direct-team", "node-active", "angle-ok", "audio-ok", "character-ok", "search-ok", "compare-ok", "story-video"]) {
            assert.ok(apiRequests.some((request) => request.path === `/api/team/resources/${id}/file` && request.authorization === "Bearer synthetic-session"), `missing authenticated read for ${id}`);
        }
        assert.deepEqual(errors, []);
        await context.close();
        const run = promisify(execFile);
        await run(process.execPath, ["--test", "test/team-canvas-batch-table-generation.browser.test.mjs"], { cwd: root, timeout: 90000, env: { PATH: process.env.PATH || "", SystemRoot: process.env.SystemRoot || "", TEMP: process.env.TEMP || sandbox, TMP: process.env.TMP || sandbox, USERPROFILE: process.env.USERPROFILE || "", TEAM_UNIFIED_FIXTURE_URL: origin } });
    } finally {
        releaseDelayed();
        releaseFirstModel();
        releaseSecondModel();
        await browser?.close();
        await vite.close();
        await rm(sandbox, { recursive: true, force: true });
    }
});
