import { after, before, beforeEach, test } from "node:test";
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import react from "@vitejs/plugin-react";
import { chromium } from "playwright";
import { createServer } from "vite";

let browser;
let page;
let server;
let directory;
let origin;
let videoFixture = false;
let localVideoFixture = false;

function libraryAsset(title) {
    const id = title === "A-PRIVATE-SECRET" ? "asset-secret" : "asset-replacement";
    if (videoFixture) return {
        id, kind: "video", title, coverUrl: "", tags: [], status: "confirmed", category: "material",
        createdAt: "2026-10-02T00:00:00.000Z", updatedAt: "2026-10-02T00:00:00.000Z",
        data: { url: localVideoFixture ? "blob:expired-previous-page" : `/api/resources/${id}/file`, storageKey: localVideoFixture ? "video:owner-a:local-fixture" : `resource:${id}`, width: 64, height: 64, bytes: 8, mimeType: "video/mp4" },
    };
    return {
        id,
        kind: "image",
        title,
        coverUrl: "data:image/png;base64,iVBORw0KGgo=",
        tags: [],
        createdAt: "2026-10-02T00:00:00.000Z",
        updatedAt: "2026-10-02T00:00:00.000Z",
        status: "confirmed",
        category: "material",
        data: {
            dataUrl: "data:image/png;base64,iVBORw0KGgo=",
            storageKey: `resource:${id}`,
            width: 64,
            height: 64,
            bytes: 32,
            mimeType: "image/png",
        },
    };
}

function assetsPayload(title) {
    return {
        assets: [libraryAsset(title)],
        kindCounts: { [videoFixture ? "video" : "image"]: 1, all: 1 },
        categoryCounts: { material: 1 },
        folderCounts: {},
        favoriteTotal: 0,
        recentTotal: 1,
        projectCounts: {},
        generatedTotal: 0,
        generatedKindCounts: {},
        page: 1,
        pageSize: 40,
        total: 1,
        hasMore: false,
    };
}

before(async () => {
    directory = await mkdtemp(join(tmpdir(), "beeftv-asset-view-"));
    const root = join(import.meta.dirname, "..");
    server = await createServer({
        root, configFile: false, envFile: false, publicDir: false, cacheDir: join(directory, "vite"),
        plugins: [react()], resolve: { alias: { "@": join(root, "src") } },
        define: {
            __APP_VERSION__: '"fixture"',
            __BEEFTV_HEAVY_MEDIA_ENABLED__: "false",
            "import.meta.env.VITE_CANVAS_LOCAL_MODE": '"false"',
            "import.meta.env.VITE_CANVAS_BACKEND_URL": '""',
        },
        server: { host: "127.0.0.1", port: 0, hmr: false }, logLevel: "error",
    });
    await server.listen();
    origin = `http://127.0.0.1:${server.httpServer.address().port}`;
    const executablePath = [process.env.CHROME_PATH, "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"].find(path => path && existsSync(path));
    browser = await chromium.launch({ executablePath, headless: true });
}, { timeout: 60_000 });

beforeEach(async () => {
    await page?.close();
    videoFixture = false;
    localVideoFixture = false;
    page = await browser.newPage({ serviceWorkers: "block" });
    await page.route("**/*", async route => {
        const url = new URL(route.request().url());
        if (url.origin !== origin) return route.abort();
        const path = url.pathname;
        const json = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
        if (path === "/_fixture") {
            return route.fulfill({ contentType: "text/html", body: await server.transformIndexHtml(path, '<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><div id="root"></div><script type="module" src="/test/fixtures/asset-view-scope-harness.tsx"></script>') });
        }
        if (path === "/api/assets") {
            if (url.searchParams.get("status") === "archived") {
                return json({ ...assetsPayload("REPLACEMENT-VISIBLE"), assets: [], total: 0, kindCounts: {}, categoryCounts: {} });
            }
            return json(assetsPayload("A-PRIVATE-SECRET"));
        }
        if (path === "/api/asset-folders") return json({ folders: [] });
        if (/^\/api\/resources\/[^/]+(?:\/playback)?$/.test(path)) return json({ resource: {
            id: path.split("/")[3], kind: "video", provider: "local", playbackStatus: "ready",
        } });
        if (/^\/api\/resources\/[^/]+\/file$/.test(path)) return route.fulfill({ contentType: "video/mp4", body: Buffer.alloc(8) });
        if (path.startsWith("/api/")) return json([]);
        return route.continue();
    });
    await page.goto(`${origin}/_fixture`);
});

test("asset detail resolves owned video for native playback instead of loading the protected resource URL", { timeout: 60_000 }, async () => {
    videoFixture = true;
    await page.reload();
    await page.getByRole("dialog").waitFor();
    await page.keyboard.press("Escape");
    await page.getByRole("button", { name: "查看素材：A-PRIVATE-SECRET", exact: true }).click({ timeout: 5000 });
    await page.waitForFunction(() => document.querySelector(".asset-archive-preview video")?.getAttribute("src")?.startsWith("blob:"));
    assert.match(await page.locator(".asset-archive-preview video").getAttribute("src"), /^blob:/);
});

test("local video detail restores persisted bytes after a page reload", { timeout: 60_000 }, async () => {
    videoFixture = true;
    localVideoFixture = true;
    await page.waitForFunction(() => Boolean(window.__assetViewHarness));
    await page.evaluate(() => window.__assetViewHarness.seedLocalVideo());
    await page.reload();
    await page.getByRole("dialog").waitFor();
    await page.keyboard.press("Escape");
    await page.getByRole("button", { name: "查看素材：A-PRIVATE-SECRET", exact: true }).click({ timeout: 5000 });
    await page.waitForFunction(() => {
        const src = document.querySelector(".asset-archive-preview video")?.getAttribute("src");
        return src?.startsWith("blob:") && src !== "blob:expired-previous-page";
    });
    assert.equal(await page.locator(".asset-archive-preview video").evaluate(async video => (await fetch(video.src)).text()), "persisted-local-video");
});

after(async () => {
    await browser?.close();
    await server?.close();
    if (directory) await rm(directory, { recursive: true, force: true });
});
