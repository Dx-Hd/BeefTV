import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { createServer } from "vite";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const plan = { version: 1, output: { width: 320, height: 180, fps: 30, sampleRate: 44100, burnSubtitles: false }, durationMs: 1000, segments: [{ kind: "video", clipId: "v", sourceId: "v", startMs: 0, durationMs: 1000, volume: 1, hasAudio: true }], audio: [], subtitles: [], subtitleSrt: "" };
const fakeModules = {
    "@ffmpeg/ffmpeg": `export class FFmpeg { constructor() { window.teamTimeline.receipt.workers++; } on() {} async load() {} async writeFile() {} async ffprobe() { return 0; } async readFile(name) { return name === 'probe.json' ? JSON.stringify({streams:[{codec_type:'video'},{codec_type:'audio'}],format:{duration:'2'}}) : new Uint8Array([1]); } async deleteFile() {} terminate() { window.teamTimeline.receipt.terminated++; } async exec() { const r = window.teamTimeline.receipt; r.commands++; if (r.gate === 'encode') { r.reached = true; await new Promise(resolve => { r.release = resolve; }); } return 0; } }`,
    "@ffmpeg/util": `export const fetchFile = async blob => new Uint8Array(await blob.arrayBuffer());`,
    "@ffmpeg/core?url": `export default 'fixture-core.js';`,
    "@ffmpeg/core/wasm?url": `export default 'fixture-core.wasm';`,
};

test("团队时间线导出使用认证资源并在会话切换时停止", { timeout: 180000 }, async () => {
    const sandbox = await mkdtemp(path.join(tmpdir(), "team-timeline-"));
    const vite = await createServer({ root, configFile: false, envDir: sandbox, cacheDir: path.join(sandbox, "vite"), envPrefix: "SYNTHETIC_FIXTURE_", define: { __BEEFTV_HEAVY_MEDIA_ENABLED__: "true", __APP_VERSION__: '"fixture"' }, resolve: { alias: { "@": path.join(root, "src") } }, esbuild: { jsx: "automatic" }, plugins: [{ name: "isolated-ffmpeg", enforce: "pre", resolveId(id) { if (id in fakeModules) return `\0timeline:${id}`; }, load(id) { if (id.startsWith("\0timeline:")) return fakeModules[id.slice(10)]; } }], server: { host: "127.0.0.1", port: 0, watch: { ignored: ["**/*"] } }, logLevel: "silent" });
    let browser;
    try {
        await vite.listen();
        const origin = `http://127.0.0.1:${vite.httpServer.address().port}`;
        browser = await chromium.launch({ headless: true });
        async function scenario(query, action, pausedPath) {
            const context = await browser.newContext({ viewport: { width: 1440, height: 960 }, serviceWorkers: "block", acceptDownloads: true });
            if (query.includes("native-large")) await context.addInitScript(() => {
                const fetchOriginal = globalThis.fetch;
                globalThis.fetch = async (input, init) => {
                    const request = new Request(input, init);
                    if (new URL(request.url).pathname !== "/__desktop/save-video") return fetchOriginal(request);
                    if (request.method !== "POST" || request.headers.get("content-type") !== "video/mp4" || request.headers.get("x-beeftv-video-name") !== "large.mp4") throw new Error("unexpected save request");
                    let total = 0;
                    const reader = request.body.getReader();
                    for (;;) {
                        const { done, value } = await reader.read();
                        if (done) break;
                        total += value.byteLength;
                    }
                    if (total !== Number(request.headers.get("x-beeftv-video-size"))) throw new Error("incomplete body");
                    window.nativeVideoBytes = total;
                    return Response.json({ saved: true });
                };
            });
            const page = await context.newPage();
            page.setDefaultTimeout(30000);
            const calls = [], errors = [];
            let releaseRequest, reachedRequest;
            const reached = new Promise((resolve) => { reachedRequest = resolve; });
            let closing = false;
            page.on("pageerror", (error) => errors.push(error.message));
            await context.route("**/*", async (route) => {
                try {
                    const request = route.request(), url = new URL(request.url());
                    if (url.origin !== origin) { errors.push(`external ${url.origin}`); return route.abort(); }
                    if (url.pathname === "/_parent") return route.fulfill({ contentType: "text/html; charset=utf-8", body: `<iframe title="团队画布" src="/_fixture?${query}&editor=1" style="width:1400px;height:900px"></iframe>` });
                    if (url.pathname === "/_fixture") return route.fulfill({ contentType: "text/html; charset=utf-8", body: '<!doctype html><html><body><div id="root"></div><script type="module" src="/test/fixtures/team-timeline-harness.tsx"></script></body></html>' });
                    if (!url.pathname.startsWith("/api/")) return route.continue();
                    calls.push({ path: url.pathname, method: request.method(), auth: request.headers().authorization });
                    if (pausedPath === url.pathname && !releaseRequest) { reachedRequest(); await new Promise((resolve) => { releaseRequest = resolve; }); }
                    if (url.pathname === "/api/team/timeline/render-plan" || url.pathname === "/api/timeline/render-plan") return route.fulfill({ json: { code: 0, data: plan, msg: "ok" } });
                    if (url.pathname === "/api/team/resources/fixture/file") return route.fulfill({ contentType: "video/mp4", body: Buffer.from([1]) });
                    errors.push(`unexpected API ${url.pathname}`);
                    return route.fulfill({ status: 404, json: { code: 404, msg: "未配置的测试接口" } });
                } catch (error) { if (!closing) { errors.push(String(error)); await route.abort().catch(() => {}); } }
            });
            try {
                await page.goto(`${origin}/${query.includes("unready") ? "_parent" : `_fixture?${query}`}`);
                const frame = query.includes("unready") ? await (await page.locator("iframe").elementHandle()).contentFrame() : page;
                await frame.waitForFunction(() => Boolean(window.teamTimeline));
                await action({ frame, calls, reached, releaseRequest: () => releaseRequest?.() });
                assert.deepEqual(errors, []);
            } catch (error) {
                console.error({ query, calls, errors, receipt: await page.evaluate(() => window.teamTimeline?.receipt).catch(() => null) });
                throw error;
            } finally { closing = true; releaseRequest?.(); await context.close(); }
        }
        const run = async (frame) => { await frame.evaluate(() => { void window.teamTimeline.run(); }); await frame.waitForFunction(() => window.teamTimeline.receipt.done); return frame.evaluate(() => window.teamTimeline.receipt); };
        await scenario("role=editor", async ({ frame, calls }) => {
            const result = await run(frame);
            assert.equal(result.error, ""); assert.equal(result.output, 1); assert.equal(result.workers, 1); assert.equal(result.terminated, 1);
            assert.deepEqual(calls.map((call) => [call.method, call.path, call.auth]), [["POST", "/api/team/timeline/render-plan", "Bearer fixture-token"], ["GET", "/api/team/resources/fixture/file", "Bearer fixture-token"]]);
        });
        await scenario("role=viewer&ui=1", async ({ frame, calls }) => {
            await frame.getByRole("button", { name: "生成新片段" }).waitFor();
            assert.equal(await frame.getByRole("button", { name: "生成新片段" }).isDisabled(), true);
            assert.equal(await frame.getByRole("button", { name: /^保\s*存$/ }).isDisabled(), true);
            await frame.evaluate(() => window.teamTimeline.native());
            await frame.getByRole("button", { name: "导出成片" }).click();
            await frame.waitForFunction(() => window.teamTimeline.receipt.nativeSaved === 1);
            assert.equal((await frame.evaluate(() => window.teamTimeline.receipt)).created, 0);
            assert.ok(calls.some((call) => call.path === "/api/team/timeline/render-plan"));
            assert.ok(calls.every((call) => call.path.startsWith("/api/team/")));
        });
        await scenario("role=viewer&readonly=1", async ({ frame, calls }) => {
            const dialog = frame.getByRole("dialog").filter({ hasText: "时间线（只读）" });
            await dialog.getByText("素材", { exact: false }).first().waitFor({ state: "visible" });
            for (const name of ["生成新片段", "保存", "上传本地", "素材库", "添加素材", "分割", "删除片段"]) assert.equal(await dialog.getByRole("button", { name }).count(), 0);
            const slider = dialog.getByRole("slider", { name: "播放位置" });
            await slider.focus(); await slider.press("ArrowRight");
            const download = frame.waitForEvent("download");
            await dialog.getByRole("button", { name: "导出成片" }).click();
            assert.match((await download).suggestedFilename(), /\.mp4$/);
            await dialog.getByText("成片已导出").waitFor({ state: "visible" });
            assert.ok(calls.some((call) => call.path === "/api/team/timeline/render-plan"));
            assert.ok(calls.every((call) => call.path.startsWith("/api/team/") && (call.method === "GET" || call.path === "/api/team/timeline/render-plan")));
        });
        await scenario("role=viewer&ui=1", async ({ frame, calls }) => {
            const download = frame.waitForEvent("download");
            await frame.getByRole("button", { name: "导出成片" }).click();
            assert.match((await download).suggestedFilename(), /\.mp4$/);
            assert.equal((await frame.evaluate(() => window.teamTimeline.receipt)).created, 0);
            assert.ok(calls.every((call) => call.path.startsWith("/api/team/")));
        });
        await scenario("unready=1&readonly=1", async ({ frame, calls }) => {
            await frame.getByRole("button", { name: "导出成片" }).click();
            await frame.getByText(/团队画布尚未准备好/).waitFor({ state: "visible" });
            assert.deepEqual(calls, []);
        });
        await scenario("role=viewer&readonly=1", async ({ frame, reached, releaseRequest }) => {
            await frame.getByRole("button", { name: "导出成片" }).click();
            await reached;
            await frame.evaluate(() => window.teamTimeline.switchSession());
            releaseRequest();
            await frame.getByText(/团队已切换/).waitFor({ state: "visible" });
        }, "/api/team/timeline/render-plan");
        await scenario("role=editor&ui=1", async ({ frame, calls }) => {
            await frame.getByRole("button", { name: "生成新片段" }).click();
            await frame.waitForFunction(() => window.teamTimeline.receipt.created === 1);
            assert.ok(calls.every((call) => call.path.startsWith("/api/team/")));
        });
        await scenario("role=editor&invalid=1&ui=1", async ({ frame, calls }) => {
            await frame.getByRole("button", { name: "导出成片" }).click();
            await frame.getByText(/团队素材尚未确认保存/).waitFor({ state: "visible" });
            assert.ok(calls.every((call) => call.path.startsWith("/api/team/")));
        });
        await scenario("role=editor&invalid=1", async ({ frame, calls }) => {
            const result = await run(frame);
            assert.match(result.error, /团队素材尚未确认保存/);
            assert.deepEqual(calls.map((call) => call.path), ["/api/team/timeline/render-plan"]);
        });
        await scenario("unready=1", async ({ frame, calls }) => {
            const result = await run(frame);
            assert.match(result.error, /团队画布尚未准备好/); assert.deepEqual(calls, []);
        });
        await scenario("team=0", async ({ frame, calls }) => {
            const result = await run(frame);
            assert.equal(result.error, ""); assert.equal(result.output, 1);
            assert.deepEqual(calls.map((call) => call.path), ["/api/timeline/render-plan"]);
        });
        for (const paused of ["/api/team/timeline/render-plan", "/api/team/resources/fixture/file"]) {
            await scenario("role=editor", async ({ frame, reached, releaseRequest }) => {
                await frame.evaluate(() => { void window.teamTimeline.run(); });
                await reached;
                await frame.evaluate(() => window.teamTimeline.switchSession());
                releaseRequest();
                await frame.waitForFunction(() => window.teamTimeline.receipt.done);
                const result = await frame.evaluate(() => window.teamTimeline.receipt);
                assert.match(result.error, /团队已切换/); assert.equal(result.output, 0);
                assert.equal(result.workers, result.terminated);
            }, paused);
        }
        await scenario("role=editor", async ({ frame }) => {
            await frame.evaluate(() => { window.teamTimeline.gate("encode"); void window.teamTimeline.run(); });
            await frame.waitForFunction(() => window.teamTimeline.receipt.reached);
            await frame.evaluate(() => { window.teamTimeline.switchSession(); window.teamTimeline.release(); });
            await frame.waitForFunction(() => window.teamTimeline.receipt.done);
            const result = await frame.evaluate(() => window.teamTimeline.receipt);
            assert.match(result.error, /团队已切换/); assert.equal(result.output, 0); assert.equal(result.workers, result.terminated);
        });
        await scenario("role=viewer&native-large", async ({ frame, calls }) => {
            await frame.evaluate(async () => { window.teamTimeline.native(); await window.teamTimeline.saveLarge(); });
            assert.equal(await frame.evaluate(() => window.nativeVideoBytes), 100 * 1024 * 1024);
            await frame.waitForFunction(() => window.teamTimeline.receipt.output === 1);
            assert.equal((await frame.evaluate(() => window.teamTimeline.receipt)).nativeSaved, 0);
            await frame.evaluate(() => { void window.teamTimeline.saveSwitch(); });
            await frame.waitForFunction(() => window.teamTimeline.receipt.reached);
            await frame.evaluate(() => { window.teamTimeline.switchSession(); window.teamTimeline.release(); });
            await frame.waitForFunction(() => window.teamTimeline.receipt.done);
            const result = await frame.evaluate(() => window.teamTimeline.receipt);
            assert.match(result.error, /团队已切换/); assert.equal(result.nativeSaved, 0); assert.deepEqual(calls, []);
        });
    } finally {
        await browser?.close();
        await vite.close();
        await rm(sandbox, { recursive: true, force: true });
    }
});
