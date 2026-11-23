import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import path from "node:path";
import { chromium } from "playwright";
import { createServer } from "vite";

const backend = process.argv[2];
const cacheDir = process.argv[3];
assert.match(backend, /^http:\/\/127\.0\.0\.1:\d+$/);
assert.ok(cacheDir);
const fixtureModule = "\0transcription-local-state";
const dev = await createServer({
    configFile: false,
    envDir: false,
    envPrefix: "TRANSCRIPTION_FIXTURE_",
    root: process.cwd(),
    cacheDir,
    logLevel: "error",
    resolve: { alias: { "@": path.resolve("src") } },
    esbuild: { jsx: "automatic" },
    define: {
        "import.meta.env.VITE_CANVAS_BACKEND_URL": '"/api"',
        "import.meta.env.VITE_CANVAS_LOCAL_MODE": '"true"',
        "__APP_VERSION__": '"fixture"',
        "__BEEFTV_HEAVY_MEDIA_ENABLED__": "false",
    },
    optimizeDeps: { include: ["react", "react-dom/client", "antd", "zustand", "axios", "localforage"] },
    server: {
        host: "127.0.0.1",
        port: 0,
        proxy: { "/api": backend, "/__control": backend, "/__transcription_fixture": backend },
    },
    plugins: [{
        name: "isolated-transcription-fixture",
        enforce: "pre",
        resolveId(source, importer) {
            if ((source === "@/services/local-workspace-repository" || source.replaceAll("\\", "/").endsWith("/services/local-workspace-repository")) && importer?.replaceAll("\\", "/").endsWith("/services/team-canvas-transcription.ts")) return fixtureModule;
        },
        load(id) {
            if (id === fixtureModule) return "export const hasUnconfirmedCanvasEdits = () => false;";
        },
        configureServer(server) {
            server.middlewares.use((request, response, next) => {
                const url = new URL(request.url || "/", "http://127.0.0.1");
                if (url.pathname === "/parent") {
                    response.setHeader("Content-Type", "text/html; charset=utf-8");
                    response.end('<!doctype html><meta charset="utf-8"><iframe title="团队画布" style="width:1200px;height:750px" src="/frame?editor=1&amp;dialog=1"></iframe>');
                    return;
                }
                if (url.pathname === "/frame") {
                    response.setHeader("Content-Type", "text/html; charset=utf-8");
                    response.end('<!doctype html><meta charset="utf-8"><div id="root"></div><script type="module" src="/test/fixtures/team-transcription-harness.tsx"></script>');
                    return;
                }
                next();
            });
        },
    }],
});
await dev.listen();
const address = dev.httpServer.address();
assert.ok(address && typeof address !== "string");
const origin = `http://127.0.0.1:${address.port}`;
const executablePath = ["C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe", "C:/Program Files/Google/Chrome/Application/chrome.exe"].find(existsSync);
const browser = await chromium.launch({ headless: true, executablePath });
const context = await browser.newContext({ viewport: { width: 1280, height: 800 } });
await context.route("**/*", route => new URL(route.request().url()).origin === origin ? route.continue() : route.abort());
const page = await context.newPage();
const errors = [];
const unexpected = [];
page.on("pageerror", error => errors.push(error.message));
page.on("request", request => {
    const pathname = new URL(request.url()).pathname;
    if (pathname.startsWith("/api/") && !pathname.startsWith("/api/team/")) unexpected.push(pathname);
});
try {
    await page.goto(origin + "/parent", { waitUntil: "domcontentloaded" });
    const frame = page.frameLocator('iframe[title="团队画布"]');
    await frame.getByRole("button", { name: "自动转写字幕" }).click({ timeout: 45_000 });
    const deadline = Date.now() + 30_000;
    while ((await (await page.request.get(origin + "/__control/state")).json()).calls < 6) {
        if (Date.now() >= deadline) throw new Error("fixture whisper request did not arrive");
        await new Promise(resolve => setTimeout(resolve, 100));
    }
    assert.equal((await page.request.post(origin + "/__control/release")).status(), 204);
    await frame.getByPlaceholder("字幕文本").waitFor({ timeout: 30_000 });
    assert.equal(await frame.getByPlaceholder("字幕文本").inputValue(), "测试字幕");
    await frame.getByRole("button", { name: /^保\s*存$/ }).click();
    await frame.getByTestId("entries").getByText(/测试字幕/).waitFor();
    assert.deepEqual(errors, []);
    assert.deepEqual(unexpected, []);
} catch (error) {
    console.error({ errors, unexpected, body: await page.locator("body").innerText() });
    throw error;
} finally {
    await context.close();
    await browser.close();
    await dev.close();
}
