import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { createServer } from "vite";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const fixturePath = "/personal-upscale-fixture";
const estimatePath = "/api/media-upscale/estimate";
const submitPath = "/api/media-upscale/tasks";
const backend = process.env.BEEFTV_PERSONAL_UPSCALE_URL;
const fixtureResourceId = process.env.BEEFTV_PERSONAL_UPSCALE_RESOURCE_ID;

async function verifyConfirmation({ ownerURL, resourceId = "owned-source", width = 100, height = 100 } = {}) {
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
    const quote = { mediaType: "image", source: { width, height }, output: { width: width * 2, height: height * 2 }, currency: "CNY", reservation: 1.25, generationSubmitted: false, cloudProcessing: true };
    const mockTask = { id: "original-task", type: "canvas_image", model: "topaz-standard-v2", status: "queued", prompt: "AI 超分", attempts: 1, createdAt: "", updatedAt: "" };
    let vite, browser;
    try {
        vite = await createServer({
            root, configFile: false, envDir: sandbox, envPrefix: "UPSCALE_TEST_", cacheDir: path.join(sandbox, "vite"),
            plugins: [persistence], resolve: { alias: { "@": path.join(root, "src") } }, esbuild: { jsx: "automatic" },
            server: { host: "127.0.0.1", port: 0, watch: { ignored: ["**/*"] }, proxy: ownerURL ? { "/api/": { target: ownerURL, changeOrigin: true } } : undefined },
            logLevel: "silent",
        });
        await vite.listen();
        const origin = `http://127.0.0.1:${vite.httpServer.address().port}`;
        browser = await chromium.launch({ headless: true });
        const context = await browser.newContext({ viewport: { width: 800, height: 1000 }, serviceWorkers: "block" });
        const page = await context.newPage();
        const errors = [], creates = [], calls = [], operationLookups = [];
        page.on("pageerror", error => errors.push(error.message));
        page.on("response", response => {
            const url = new URL(response.url());
            if (url.pathname.startsWith("/api/tasks/by-operation/")) operationLookups.push({ url, status: response.status() });
        });
        await context.route("**/*", async route => {
            const request = route.request(), url = new URL(request.url());
            if (url.origin !== origin) { errors.push(`external ${url.origin}`); return route.abort(); }
            if (url.pathname === fixturePath) return route.fulfill({ contentType: "text/html", body: `<meta charset="utf-8"><div id="root" data-resource-id="${resourceId}"></div><script type="module" src="/test/fixtures/upscale-confirmation-harness.tsx"></script>` });
            if (!url.pathname.startsWith("/api/")) return route.continue();
            const call = `${request.method()} ${url.pathname}`;
            calls.push(call);
            if (call === `POST ${submitPath}`) creates.push(request.postDataJSON());
            if (ownerURL) {
                if (call === "GET /api/media-upscale/capabilities" || call === `POST ${estimatePath}` || call === `POST ${submitPath}` || /^GET \/api\/tasks\/(?:by-operation\/)?[\w-]+$/.test(call)) return route.continue();
                errors.push(`unexpected ${call}`);
                return route.abort();
            }
            const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
            if (url.pathname === "/api/media-upscale/capabilities") return reply({ cloudProcessing: true, maxVideoDurationMs: 300000, modes: [{ mediaType: "image", mode: "precision", models: ["Standard V2"], scales: [1, 2, 3, 4], outputFormats: ["png", "jpeg"] }] });
            if (url.pathname === estimatePath) return reply(quote);
            if (url.pathname.startsWith("/api/tasks/by-operation/")) return route.fulfill({ status: 404, json: { code: 404, msg: "not found" } });
            if (url.pathname === submitPath || url.pathname === `/api/tasks/${mockTask.id}`) return reply(mockTask);
            return reply([]);
        });
        const responseFor = (method, pathname) => page.waitForResponse(response => new URL(response.url()).pathname === pathname && response.request().method() === method);
        const readData = async response => {
            assert.equal(response.status(), 200, await response.text());
            const { code, data } = await response.json();
            assert.equal(code, 0);
            return data;
        };
        const [estimate] = await Promise.all([responseFor("POST", estimatePath), page.goto(`${origin}${fixturePath}`)]);
        const data = await readData(estimate);
        assert.deepEqual([data.source.width, data.source.height], [width, height]);
        assert.deepEqual([data.output.width, data.output.height], [width * 2, height * 2]);
        assert.equal(data.currency, quote.currency);
        assert.equal(data.reservation, quote.reservation);
        assert.equal(data.generationSubmitted, false);
        const start = page.getByRole("button", { name: "开始批量超分", exact: true });
        const dialog = page.getByRole("dialog");
        const quoteMessage = dialog.getByText("共 1 个素材，先扣 ¥1.25。账单核对完成后按实际费用结算，多扣的退回。", { exact: true });
        await start.click();
        await quoteMessage.waitFor();
        await dialog.getByRole("button", { name: /取\s*消/ }).click();
        await dialog.waitFor({ state: "hidden" });
        assert.equal(creates.length, 0);
        await start.click();
        await quoteMessage.waitFor();
        assert.equal(creates.length, 0);
        const [submission] = await Promise.all([responseFor("POST", submitPath), dialog.getByRole("button", { name: "确认超分", exact: true }).click()]);
        const task = await readData(submission);
        assert.ok(task.id);
        await page.waitForFunction(id => JSON.parse(document.getElementById("snapshot").textContent).observed === id, task.id);
        assert.equal(creates.length, 1);
        assert.equal(creates[0].resourceId, resourceId);
        assert.equal(creates[0].nodeId, "output");
        assert.equal(creates[0].projectId, "upscale-canvas");
        const operationId = creates[0].clientOperationId;
        assert.match(operationId, /^[\w-]+$/);
        const lookup = `GET /api/tasks/by-operation/${operationId}`;
        const submit = `POST ${submitPath}`;
        assert.ok(calls.includes(lookup) && calls.indexOf(lookup) < calls.indexOf(submit));
        assert.ok(operationLookups.some(({ url, status }) => url.pathname === `/api/tasks/by-operation/${operationId}` && url.searchParams.get("projectId") === creates[0].projectId && status === 404));
        const [continuation] = await Promise.all([responseFor("GET", `/api/tasks/${task.id}`), page.getByRole("button", { name: "继续 / 查询批次", exact: true }).click()]);
        assert.equal((await readData(continuation)).id, task.id);
        await page.waitForFunction(() => !document.querySelector(".ant-btn-loading"));
        assert.equal(creates.length, 1);
        assert.equal(calls.filter(call => call === `POST ${estimatePath}`).length, 3);
        assert.equal(calls.some(call => call.includes("/api/team/")), false);
        assert.deepEqual(errors, []);
        await context.close();
    } finally {
        await browser?.close();
        await vite?.close();
        await rm(sandbox, { recursive: true, force: true });
    }
}

test("个人超分确认与原任务查询保持原路径", { timeout: 90000 }, async () => verifyConfirmation());

test("personal upscale owner routes", { timeout: 90000, skip: !backend && !fixtureResourceId }, async () => {
    assert.ok(backend && fixtureResourceId, "owner backend URL and source resource ID are both required");
    const target = new URL(backend);
    assert.ok(target.protocol === "http:" && target.hostname === "127.0.0.1" && target.port && backend === target.origin, "owner backend must be a loopback HTTP origin with an explicit port");
    assert.match(fixtureResourceId, /^[\w-]{1,128}$/);
    await verifyConfirmation({ ownerURL: target.origin, resourceId: fixtureResourceId, width: 3, height: 2 });
});
