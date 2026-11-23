import { test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.TEAM_UNIFIED_FIXTURE_URL;

function uploadedBytes(request) {
    const boundary = request.headers()["content-type"]?.match(/boundary=(?:"([^"]+)"|([^;]+))/)?.slice(1).find(Boolean);
    const body = request.postDataBuffer();
    assert.ok(boundary && body);
    const fileHeader = body.indexOf(Buffer.from('name="file"'));
    const start = body.indexOf(Buffer.from("\r\n\r\n"), fileHeader) + 4;
    const end = body.indexOf(Buffer.from(`\r\n--${boundary}`), start);
    assert.ok(start >= 4 && end >= start);
    return body.subarray(start, end);
}

test("个人绘图仍通过个人接口保存并在浏览器刷新后读取", { skip: origin !== "http://127.0.0.1:4318", timeout: 120000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext();
    const page = await context.newPage();
    const calls = [];
    const resources = new Map();
    let drawing;
    await context.route("**/*", async route => {
        const request = route.request();
        const url = new URL(request.url());
        if (url.origin !== origin) return route.abort();
        if (!url.pathname.startsWith("/api/")) return route.continue();
        calls.push(`${request.method()} ${url.pathname}`);
        const reply = data => route.fulfill({ json: { code: 0, msg: "ok", data } });
        if (url.pathname === "/api/resources" && request.method() === "POST") {
            const bytes = uploadedBytes(request);
            const id = `resource-${resources.size + 1}`;
            resources.set(id, bytes);
            return reply({ resource: { id, status: "ready", kind: "image", mimeType: "image/png", size: bytes.length } });
        }
        const resource = url.pathname.match(/^\/api\/resources\/([^/]+)\/file$/);
        if (resource && request.method() === "GET") {
            const bytes = resources.get(resource[1]);
            if (bytes) return route.fulfill({ status: 200, contentType: "image/png", body: bytes });
        }
        if (url.pathname === "/api/canvas-projects/personal-canvas/drawings/sketch") {
            if (request.method() === "PUT") {
                const input = request.postDataJSON().drawing;
                assert.equal(input.revision, drawing?.revision || 0);
                drawing = { ...input, revision: input.revision + 1, createdAt: "fixture", updatedAt: "fixture" };
                return reply({ drawing });
            }
            if (request.method() === "GET" && drawing) return reply({ drawing });
        }
        return route.fulfill({ status: 404, json: { code: 404, data: null, msg: "未配置的测试接口" } });
    });
    try {
        await page.goto(`${origin}/team.html`);
        const saved = await page.evaluate(async () => {
            window.__BEEFTV_HARNESS__ = { embedded: true, apiBase: "/beeftv/app/api", basePath: "/beeftv/app" };
            const { configureApiRuntime } = await import("/src/services/api/request.ts");
            const { setActiveUserScope } = await import("/src/lib/user-scope.ts");
            const { saveCanvasDrawing } = await import("/src/lib/canvas/canvas-drawing-storage.ts");
            configureApiRuntime(`${location.origin}/api`);
            setActiveUserScope("personal-fixture", { persist: false });
            return saveCanvasDrawing("personal-canvas", "sketch", "excalidraw", { elements: [{ id: "personal-shape" }] }, null, new Blob(["personal-preview"], { type: "image/png" }), { blob: new Blob(["personal-render"], { type: "image/png" }), pageId: "page", width: 8, height: 8, mimeType: "image/png", background: "white" });
        });
        assert.equal(saved.revision, 1);
        await page.reload();
        const restored = await page.evaluate(async () => {
            window.__BEEFTV_HARNESS__ = { embedded: true, apiBase: "/beeftv/app/api", basePath: "/beeftv/app" };
            const { configureApiRuntime } = await import("/src/services/api/request.ts");
            const { setActiveUserScope } = await import("/src/lib/user-scope.ts");
            const storage = await import("/src/lib/canvas/canvas-drawing-storage.ts");
            configureApiRuntime(`${location.origin}/api`);
            setActiveUserScope("personal-fixture", { persist: false });
            const document = await storage.loadCanvasDrawing("personal-canvas", "sketch");
            const preview = await storage.loadCanvasDrawingPreview("personal-canvas", "sketch");
            const render = await storage.loadCanvasDrawingRender("personal-canvas", "sketch");
            return { document, preview: await preview?.text(), render: await render?.blob.text() };
        });
        assert.equal(restored.document.snapshot.elements[0].id, "personal-shape");
        assert.equal(restored.preview, "personal-preview");
        assert.equal(restored.render, "personal-render");
        assert.ok(calls.includes("PUT /api/canvas-projects/personal-canvas/drawings/sketch"));
        assert.ok(calls.includes("GET /api/resources/resource-1/file"));
        assert.equal(calls.some(call => call.includes("/api/team/canvases/")), false);
    } catch (error) {
        console.error({ calls });
        throw error;
    } finally {
        await context.close();
        await browser.close();
    }
});
