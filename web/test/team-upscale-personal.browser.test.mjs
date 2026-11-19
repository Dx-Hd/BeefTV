import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { createServer } from "vite";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

test("个人超分确认与原任务查询保持原路径", { timeout: 90000 }, async () => {
    const sandbox = await mkdtemp(path.join(tmpdir(), "personal-upscale-"));
    const persistence = {
        name: "personal-upscale-persistence",
        enforce: "pre",
        resolveId(source) {
            if (source === "@/services/local-workspace-sync" || source === "@/stores/canvas/use-canvas-store" || /(?:services\/local-workspace-sync|stores\/canvas\/use-canvas-store)(?:\.ts)?$/.test(source.replaceAll("\\", "/"))) return "\0personal-upscale-persistence";
        },
        load(id) {
            if (id === "\0personal-upscale-persistence") return "export const syncLocalCanvasSnapshot = async () => {}; export const flushCanvasStorePersistence = async () => {}; export const useCanvasStore = { getState: () => ({updateProject: () => {}}) };";
        },
    };
    const vite = await createServer({ root, configFile: false, envDir: sandbox, envPrefix: "UPSCALE_TEST_", cacheDir: path.join(sandbox, "vite"), plugins: [persistence], resolve: { alias: { "@": path.join(root, "src") } }, esbuild: { jsx: "automatic" }, server: { host: "127.0.0.1", port: 0, watch: { ignored: ["**/*"] } }, logLevel: "silent" });
    let browser;
    try {
        await vite.listen();
        const origin = `http://127.0.0.1:${vite.httpServer.address().port}`;
        browser = await chromium.launch({ headless: true });
        const context = await browser.newContext({ viewport: { width: 800, height: 1000 }, serviceWorkers: "block" });
        const page = await context.newPage();
        const errors = [], creates = [], calls = [];
        page.on("pageerror", error => errors.push(error.message));
        await context.route("**/*", async route => {
            const request = route.request(), url = new URL(request.url());
            if (url.origin !== origin) { errors.push(`external ${url.origin}`); return route.abort(); }
            if (url.pathname === "/personal-upscale-fixture") return route.fulfill({ contentType: "text/html", body: '<meta charset="utf-8"><div id="root"></div><script type="module" src="/test/fixtures/upscale-confirmation-harness.tsx"></script>' });
            if (!url.pathname.startsWith("/api/")) return route.continue();
            calls.push(`${request.method()} ${url.pathname}`);
            const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
            if (url.pathname === "/api/media-upscale/capabilities") return reply({ cloudProcessing: true, maxVideoDurationMs: 300000, modes: [{ mediaType: "image", mode: "precision", models: ["Standard V2"], scales: [1, 2, 3, 4], outputFormats: ["png", "jpeg"] }] });
            if (url.pathname === "/api/media-upscale/estimate") return reply({ mediaType: "image", source: { width: 100, height: 100 }, output: { width: 200, height: 200 }, currency: "CNY", reservation: 1.25, generationSubmitted: false, cloudProcessing: true });
            if (url.pathname.startsWith("/api/tasks/by-operation/")) return route.fulfill({ status: 404, json: { code: 404, msg: "not found" } });
            if (url.pathname === "/api/media-upscale/tasks") {
                creates.push(request.postDataJSON());
                return reply({ id: "original-task", type: "canvas_image", model: "topaz-standard-v2", status: "queued", prompt: "AI 超分", attempts: 1, createdAt: "", updatedAt: "" });
            }
            return reply([]);
        });
        await page.goto(`${origin}/personal-upscale-fixture`);
        const start = page.getByRole("button", { name: "开始批量超分", exact: true });
        await start.click();
        const dialog = page.getByRole("dialog");
        await dialog.getByText("共 1 个素材，先扣 ¥1.25。账单核对完成后按实际费用结算，多扣的退回。", { exact: true }).waitFor();
        await dialog.getByRole("button", { name: /取\s*消/ }).click();
        await dialog.waitFor({ state: "hidden" });
        assert.equal(creates.length, 0);
        await start.click();
        await dialog.getByRole("button", { name: "确认超分", exact: true }).click();
        await page.waitForFunction(() => JSON.parse(document.getElementById("snapshot").textContent).observed === "original-task");
        assert.equal(creates.length, 1);
        await page.getByRole("button", { name: "继续 / 查询批次", exact: true }).click();
        await page.waitForFunction(() => !document.querySelector(".ant-btn-loading"));
        assert.equal(creates.length, 1);
        assert.ok(calls.some(call => call.startsWith("POST /api/media-upscale/tasks")));
        assert.equal(calls.some(call => call.includes("/api/team/")), false);
        assert.deepEqual(errors, []);
        await context.close();
    } finally {
        await browser?.close();
        await vite.close();
        await rm(sandbox, { recursive: true, force: true });
    }
});
