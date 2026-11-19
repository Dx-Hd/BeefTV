import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { createServer } from "vite";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const fakeModules = {
    "@ffmpeg/ffmpeg": `export class FFmpeg { on() {} async load() {} async writeFile() {} async ffprobe() { return 0; } async readFile(name) { return name === 'probe.json' ? JSON.stringify({streams:[{codec_type:'video'},{codec_type:'audio'}],format:{duration:'2'}}) : new Uint8Array([1]); } async deleteFile() {} terminate() {} async exec() { return 0; } }`,
    "@ffmpeg/util": `export const fetchFile = async blob => new Uint8Array(await blob.arrayBuffer());`,
    "@ffmpeg/core?url": `export default 'fixture-core.js';`,
    "@ffmpeg/core/wasm?url": `export default 'fixture-core.wasm';`,
};

test("完整团队画布查看成员仅可查看和下载时间线", { timeout: 150000 }, async () => {
    const sandbox = await mkdtemp(path.join(tmpdir(), "team-viewer-timeline-"));
    const vite = await createServer({ root, configFile: false, envDir: sandbox, cacheDir: path.join(sandbox, "vite"), envPrefix: "SYNTHETIC_FIXTURE_", define: { __BEEFTV_HEAVY_MEDIA_ENABLED__: "true", __APP_VERSION__: '"fixture"' }, resolve: { alias: { "@": path.join(root, "src") } }, esbuild: { jsx: "automatic" }, plugins: [{ name: "isolated-ffmpeg", enforce: "pre", resolveId(id) { if (id in fakeModules) return `\0timeline:${id}`; }, load(id) { if (id.startsWith("\0timeline:")) return fakeModules[id.slice(10)]; } }], server: { host: "127.0.0.1", port: 0, watch: { ignored: ["**/*"] } }, logLevel: "silent" });
    let browser, closing = false;
    const errors = [], calls = [];
    try {
        await vite.listen();
        const origin = `http://127.0.0.1:${vite.httpServer.address().port}`;
        const member = { id: "viewer", teamId: "team", login: "fixture", displayName: "查看成员", role: "viewer", active: true };
        const timeline = { version: 2, durationMs: 1000, tracks: [{ id: "video", kind: "video", label: "视频轨", order: 0 }], clips: [{ id: "clip", nodeId: "video-node", trackId: "video", kind: "video", title: "团队片段", startMs: 0, durationMs: 1000 }] };
        const canvas = { id: "fixture-canvas", title: "只读时间线画布", revision: 1, createdAt: "2026-01-01T00:00:00Z", updatedAt: "2026-01-01T00:00:00Z", viewport: { x: 0, y: 0, k: 1 }, nodes: [{ id: "video-node", type: "video", title: "团队片段", position: { x: 80, y: 150 }, width: 300, height: 200, metadata: { status: "success", storageKey: "resource:fixture", content: "/api/team/resources/fixture/file", durationMs: 1000 } }], connections: [], timeline };
        const emptyCanvas = { ...canvas, id: "empty-canvas", title: "空时间线画布", nodes: [], timeline: { version: 2, durationMs: 0, tracks: [], clips: [] } };
        const plan = { version: 1, output: { width: 320, height: 180, fps: 30, sampleRate: 44100, burnSubtitles: false }, durationMs: 1000, segments: [{ kind: "video", clipId: "clip", sourceId: "video-node", startMs: 0, durationMs: 1000, volume: 1, hasAudio: true }], audio: [], subtitles: [], subtitleSrt: "" };
        browser = await chromium.launch({ headless: true });
        const context = await browser.newContext({ viewport: { width: 1440, height: 1000 }, serviceWorkers: "block", acceptDownloads: true });
        const page = await context.newPage();
        page.setDefaultTimeout(30000);
        page.on("pageerror", (error) => errors.push(error.message));
        await context.route("**/*", async (route) => {
            try {
                const request = route.request(), url = new URL(request.url());
                if (url.origin !== origin) { errors.push(`external ${url.origin}`); return route.abort(); }
                if (!url.pathname.startsWith("/api/")) return route.continue();
                calls.push({ method: request.method(), path: url.pathname, auth: request.headers().authorization });
                const reply = (data) => route.fulfill({ json: { code: 0, data, msg: "ok" } });
                if (url.pathname === "/api/team/login") return reply({ member, session: "fixture-session" });
                if (url.pathname === "/api/team/me") return reply(member);
                if (url.pathname === "/api/team/points") return reply({ account: { balance: 100 }, events: [] });
                if (["/api/team/models", "/api/team/text-models"].includes(url.pathname)) return reply({ models: [] });
                if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/resources", "/api/team/point-rates", "/api/team/image-point-rates", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
                if (url.pathname === "/api/team/canvases") return reply([canvas, emptyCanvas]);
                if (/^\/api\/team\/canvases\/(?:fixture-canvas|empty-canvas)\/revision$/.test(url.pathname)) return reply({ revision: 1 });
                if (url.pathname === "/api/team/canvases/fixture-canvas" && request.method() === "GET") return reply(canvas);
                if (url.pathname === "/api/team/canvases/empty-canvas" && request.method() === "GET") return reply(emptyCanvas);
                if (url.pathname === "/api/team/resources/fixture/file") return route.fulfill({ contentType: "video/mp4", body: Buffer.from([1]) });
                if (url.pathname === "/api/team/timeline/render-plan" && request.method() === "POST") return reply(plan);
                return route.fulfill({ status: 404, json: { code: 404, msg: "未配置的合成接口" } });
            } catch (error) { if (!closing) { errors.push(String(error)); await route.abort().catch(() => {}); } }
        });
        await page.goto(`${origin}/team.html`);
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill("team");
        await page.getByLabel("成员账号").fill("fixture");
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        await page.getByRole("listitem").filter({ hasText: "只读时间线画布" }).getByRole("button", { name: "打开", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator('[data-canvas-readonly="true"]').waitFor({ timeout: 60000 });
        await frame.getByRole("button", { name: "查看时间线" }).click();
        const dialog = frame.getByRole("dialog").filter({ hasText: "时间线（只读）" });
        await dialog.getByText("团队片段", { exact: false }).first().waitFor({ state: "visible" });
        for (const name of ["生成新片段", "保存", "上传本地", "素材库", "添加素材", "分割", "删除片段"]) assert.equal(await dialog.getByRole("button", { name }).count(), 0);
        const download = page.waitForEvent("download", { timeout: 30000 });
        await dialog.getByRole("button", { name: "导出成片" }).click();
        assert.match((await download).suggestedFilename(), /\.mp4$/);
        await dialog.getByText("成片已导出").waitFor({ state: "visible" });
        await dialog.getByRole("button", { name: "关闭" }).click();
        await frame.getByRole("button", { name: "进入专注模式" }).click();
        await frame.getByRole("toolbar", { name: "专注模式工具栏" }).getByRole("button", { name: "查看时间线" }).click();
        await dialog.getByText("团队片段", { exact: false }).first().waitFor({ state: "visible" });
        await dialog.getByRole("button", { name: "关闭" }).click();
        await frame.getByRole("button", { name: "退出专注模式" }).click();
        await frame.getByRole("button", { name: "切换画布" }).click();
        await frame.getByRole("button", { name: "空时间线画布", exact: true }).click();
        await frame.getByRole("button", { name: "查看时间线" }).click();
        await dialog.getByText("时间线暂无片段。").waitFor({ state: "visible" });
        assert.equal(await dialog.getByRole("button", { name: "导出成片" }).isDisabled(), true);
        for (const name of ["保存", "上传本地", "生成新片段"]) assert.equal(await dialog.getByRole("button", { name }).count(), 0);
        await dialog.getByRole("button", { name: "关闭" }).click();
        assert.ok(calls.some((call) => call.path === "/api/team/timeline/render-plan" && call.auth === "Bearer fixture-session"));
        assert.ok(calls.some((call) => call.path === "/api/team/resources/fixture/file" && call.auth === "Bearer fixture-session"));
        assert.ok(calls.every((call) => call.path.startsWith("/api/team/") && (call.method === "GET" || call.path === "/api/team/login" || call.path === "/api/team/timeline/render-plan")));
        assert.equal(canvas.revision, 1); assert.deepEqual(errors, []);
        closing = true;
        await context.close();
    } finally {
        closing = true;
        await browser?.close();
        await vite.close();
        await rm(sandbox, { recursive: true, force: true });
    }
});
