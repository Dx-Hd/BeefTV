import assert from "node:assert/strict";
import { createServer } from "node:http";
import { once } from "node:events";
import { unzipSync, strFromU8 } from "fflate";
import { chromium } from "playwright";

const chunks = [];
for await (const chunk of process.stdin) chunks.push(chunk);
const script = Buffer.concat(chunks).toString();
const projects = [
    {
        id: "current", title: "团队画布一", revision: 2, createdAt: "2026-01-01T00:00:00Z", updatedAt: "2026-01-01T00:00:00Z",
        nodes: [
            { id: "image", type: "image", title: "图片", position: { x: 0, y: 0 }, width: 100, height: 100, metadata: { storageKey: "resource:media", content: "/api/team/resources/media/file", assetId: "asset-1", status: "success" } },
            { id: "drawing", type: "drawing", title: "团队绘图", position: { x: 120, y: 0 }, width: 100, height: 100, metadata: { drawingId: "sketch", drawingRevision: 3, drawingEngine: "excalidraw", drawingShapeCount: 2, drawingPageCount: 1 } },
        ],
        connections: [], chatSessions: [], activeChatId: null, backgroundMode: "grid", showImageInfo: false, viewport: { x: 0, y: 0, k: 1 }, directorScenes: [],
    },
    {
        id: "second", title: "团队画布二", revision: 4, createdAt: "2026-01-01T00:00:00Z", updatedAt: "2026-01-01T00:00:00Z",
        nodes: [
            { id: "text", type: "text", title: "文本", position: { x: 0, y: 0 }, width: 100, height: 100, metadata: { content: "保留的团队文档" } },
            { id: "audio", type: "audio", title: "声音", position: { x: 10, y: 10 }, width: 100, height: 100, metadata: { storageKey: "resource:audio", content: "/api/team/resources/audio/file", status: "success" } },
        ],
        connections: [], chatSessions: [], activeChatId: null, backgroundMode: "grid", showImageInfo: false, viewport: { x: 0, y: 0, k: 1 }, directorScenes: [],
    },
];
const asset = { id: "asset-1", kind: "image", title: "团队素材", teamRevision: "a".repeat(64), data: { storageKey: "resource:media", description: "完整素材文档" } };
const drawing = {
    drawingId: "sketch", engine: "excalidraw", revision: 3, shapeCount: 2, pageCount: 1,
    snapshot: { elements: [{ id: "shape", type: "rectangle" }, { id: "picture", type: "image", fileId: "embedded" }], files: { embedded: { id: "embedded", mimeType: "image/png", dataURL: "data:image/png;base64,YWJj" } } },
    previewResourceId: "preview", render: { resourceId: "render", pageId: "page", width: 8, height: 9, mimeType: "image/png", background: "white", storageKey: "resource:render" },
    createdAt: "2026-01-01T00:00:00Z", updatedAt: "2026-01-01T00:00:00Z",
};
const originalProjects = structuredClone(projects);
const calls = [];
const uploads = [];
const unexpected = [];
let scenario = "success";
let currentRole = "editor";
let drawingReads = 0;

const server = createServer((request, response) => {
    const url = new URL(request.url, "http://127.0.0.1");
    const send = (status, contentType, body) => { response.writeHead(status, { "Content-Type": contentType, "Cache-Control": "no-store" }); response.end(body); };
    const json = (data) => send(200, "application/json", JSON.stringify({ code: 0, msg: "ok", data }));
    if (url.pathname === "/host") {
        const query = new URLSearchParams({ role: url.searchParams.get("role") || "editor", scenario: url.searchParams.get("scenario") || "success", editor: "1" });
        send(200, "text/html; charset=utf-8", `<!doctype html><iframe id="canvas" src="/frame?${query}"></iframe>`);
        return;
    }
    if (url.pathname === "/frame") {
        const fixture = { role: url.searchParams.get("role"), scenario: url.searchParams.get("scenario"), projects };
        send(200, "text/html; charset=utf-8", `<!doctype html><button id="export-current">导出当前画布</button><button id="export-all">导出全部画布</button><output id="result"></output><script>window.exportFixture=${JSON.stringify(fixture)}</script><script type="module" src="/app.js"></script>`);
        return;
    }
    if (url.pathname === "/app.js") { send(200, "text/javascript; charset=utf-8", script); return; }
    if (url.pathname === "/favicon.ico") { response.writeHead(204); response.end(); return; }
    if (url.pathname === "/api/resources" && request.method === "POST") {
        const parts = [];
        request.on("data", (chunk) => parts.push(chunk));
        request.on("end", () => {
            uploads.push({ body: Buffer.concat(parts).toString(), authorization: request.headers.authorization });
            json({ resource: { id: "restored-render", kind: "image", status: "ready", publicUrl: "/api/resources/restored-render/file", mimeType: "image/png", size: 6 } });
        });
        return;
    }
    calls.push(`${request.method} ${url.pathname}`);
    if (!url.pathname.startsWith("/api/team/") || request.method !== "GET" || request.headers.authorization !== "Bearer fixture-private-token") {
        unexpected.push(`${request.method} ${url.pathname}`);
        send(403, "application/json", JSON.stringify({ code: 403, msg: "unexpected fixture request" }));
        return;
    }
    if (url.pathname === "/api/team/canvases") { json(projects); return; }
    if (url.pathname === "/api/team/canvases/current") { json(projects[0]); return; }
    if (url.pathname === "/api/team/me") { json({ id: "member", teamId: "team", login: "fixture", displayName: "Fixture", role: currentRole, active: true }); return; }
    if (url.pathname === "/api/team/canvases/current/drawings/sketch") {
        drawingReads++;
        if (scenario === "missing-drawing") { send(404, "application/json", JSON.stringify({ code: 404, msg: "fixture missing drawing" })); return; }
        json({ drawing: scenario === "concurrent" && drawingReads > 1 ? { ...drawing, revision: 4 } : drawing });
        return;
    }
    if (url.pathname === "/api/team/assets/asset-1") { json(asset); return; }
    if (url.pathname === "/api/team/resources/media") { json({ id: "media", kind: "image", status: "ready", mimeType: "image/png", size: 4, width: 1, height: 1, durationMs: 0, createdAt: "fixture" }); return; }
    if (url.pathname === "/api/team/resources/audio") { json({ id: "audio", kind: "audio", status: "ready", mimeType: "audio/mpeg", size: 3, width: 0, height: 0, durationMs: 1000, createdAt: "fixture" }); return; }
    if (url.pathname === "/api/team/resources/preview" || url.pathname === "/api/team/resources/render") {
        const id = url.pathname.endsWith("/preview") ? "preview" : "render";
        json({ id, kind: "image", status: "ready", mimeType: "image/png", size: id === "preview" ? 7 : 6, width: 8, height: 9, durationMs: 0, createdAt: "fixture" });
        return;
    }
    if (url.pathname === "/api/team/resources/preview/file" || url.pathname === "/api/team/resources/render/file") {
        if (scenario === "missing-preview") { send(404, "application/json", JSON.stringify({ code: 404, msg: "fixture missing drawing resource" })); return; }
        send(200, "image/png", url.pathname.includes("preview") ? "preview" : "render");
        return;
    }
    if (url.pathname === "/api/team/resources/media/file") {
        if (scenario === "missing") { send(404, "application/json", JSON.stringify({ code: 404, msg: "fixture missing" })); return; }
        send(200, "image/png", "data");
        return;
    }
    if (url.pathname === "/api/team/resources/audio/file") { send(200, "audio/mpeg", "abc"); return; }
    unexpected.push(`${request.method} ${url.pathname}`);
    send(404, "application/json", JSON.stringify({ code: 404, msg: "unexpected fixture request" }));
});

server.listen(0, "127.0.0.1");
await once(server, "listening");
const origin = `http://127.0.0.1:${server.address().port}`;
let browser;
try {
    browser = await chromium.launch({ headless: true });
    for (const [role, mode, scope] of [["editor", "success", "all"], ["viewer", "success", "all"], ["editor", "success", "current"], ["viewer", "success", "current"], ["editor", "cancel", "current"], ["editor", "switch", "all"], ["viewer", "missing", "current"], ["viewer", "missing", "all"], ["editor", "concurrent", "current"], ["viewer", "missing-drawing", "current"], ["viewer", "missing-preview", "all"], ["editor", "unguarded", "current"]]) {
        scenario = mode;
        currentRole = role;
        drawingReads = 0;
        const startCallIndex = calls.length;
        const buttonName = scope === "current" ? "导出当前画布" : "导出全部画布";
        const context = await browser.newContext({ acceptDownloads: true, serviceWorkers: "block" });
        const page = await context.newPage();
        const downloads = [];
        const pageErrors = [];
        page.on("download", (download) => downloads.push(download));
        page.on("pageerror", (error) => pageErrors.push(error.message));
        await page.route("**/*", async (route) => {
            if (new URL(route.request().url()).origin !== origin) { unexpected.push("external request"); await route.abort(); return; }
            await route.continue();
        });
        await page.goto(`${origin}/host?role=${role}&scenario=${mode}`);
        const frame = page.frameLocator("#canvas");
        await frame.locator("#result").getByText("ready").waitFor();
        if (mode === "success") {
            const pending = page.waitForEvent("download", { timeout: 15000 });
            await frame.getByRole("button", { name: buttonName }).click();
            const download = await pending;
            await frame.locator("#result").getByText("saved").waitFor();
            assert.match(download.suggestedFilename(), /^团队画布-.*\.zip$/);
            const stream = await download.createReadStream();
            const bytes = [];
            for await (const chunk of stream) bytes.push(chunk);
            const archiveBytes = Buffer.concat(bytes);
            const files = unzipSync(archiveBytes);
            const projectText = strFromU8(files["projects.json"]);
            const assetText = strFromU8(files["team-assets.json"]);
            const manifest = JSON.parse(projectText);
            const sidecar = JSON.parse(assetText);
            assert.equal(manifest.app, "infinite-canvas");
            assert.equal(manifest.version, 4);
            assert.equal(manifest.projects.length, scope === "current" ? 1 : 2);
            const current = manifest.projects.find((item) => item.project.id === "current");
            const second = manifest.projects.find((item) => item.project.id === "second");
            assert.equal(current.project.nodes[0].metadata.assetId, "asset-1");
            assert.equal(strFromU8(files[current.files[0].path]), "data");
            assert.equal(current.drawingDocuments.length, 1);
            const drawingDocument = current.drawingDocuments[0];
            assert.equal(drawingDocument.drawingId, "sketch");
            assert.deepEqual(drawingDocument.snapshot, drawing.snapshot);
            assert.equal(strFromU8(files[drawingDocument.previewPath]), "preview");
            assert.equal(strFromU8(files[drawingDocument.generationRender.path]), "render");
            assert.deepEqual({ pageId: drawingDocument.generationRender.pageId, width: drawingDocument.generationRender.width, height: drawingDocument.generationRender.height, mimeType: drawingDocument.generationRender.mimeType, background: drawingDocument.generationRender.background }, { pageId: "page", width: 8, height: 9, mimeType: "image/png", background: "white" });
            const scopeCalls = calls.slice(startCallIndex);
            if (scope === "current") {
                assert.equal(second, undefined);
                assert.equal(scopeCalls.filter((item) => item === "GET /api/team/canvases/current").length, 2);
                assert(!scopeCalls.includes("GET /api/team/canvases"));
                assert(!scopeCalls.some((item) => item.startsWith("GET /api/team/resources/audio")));
            } else {
                assert.equal(second.project.nodes[0].metadata.content, "保留的团队文档");
                assert.equal(strFromU8(files[second.files[0].path]), "abc");
                assert.equal(scopeCalls.filter((item) => item === "GET /api/team/canvases").length, 2);
            }
            assert.equal(sidecar.assets[0].document.id, "asset-1");
            assert.equal(sidecar.assets[0].document.data.description, "完整素材文档");
            assert.equal(strFromU8(files[sidecar.assets[0].files[0].path]), "data");
            assert(!projectText.includes("fixture-private-token"));
            assert(!assetText.includes("fixture-private-token"));
            const frameObject = page.frames().find((item) => item.url().includes("/frame?"));
            assert.equal(await frameObject.evaluate(() => window.getSaveAttempts()), 1);
            const uploadCount = uploads.length;
            const restored = await frameObject.evaluate((data) => window.restoreDownloaded(data), Array.from(archiveBytes));
            assert.equal(restored.result.count, scope === "current" ? 1 : 2);
            assert.equal(restored.drawings.length, 1);
            const restoredDrawing = restored.drawings[0];
            assert.deepEqual({ ...restoredDrawing, revision: undefined }, { snapshot: drawing.snapshot, preview: "preview", render: "render", pageId: "page", width: 8, height: 9, revision: undefined });
            assert(restored.media.includes("data"));
            if (scope === "all") assert(restored.media.includes("abc"));
            const importedDrawingNode = restored.projects[0].nodes.find((node) => node.type === "drawing");
            assert.equal(importedDrawingNode.metadata.drawingId, "sketch");
            assert.equal(importedDrawingNode.metadata.drawingRevision, restoredDrawing.revision);
            assert.equal(importedDrawingNode.metadata.drawingRevision, restored.renderRevision);
            assert.equal(importedDrawingNode.metadata.drawingShapeCount, drawing.shapeCount);
            assert.notEqual(importedDrawingNode.metadata.drawingRevision, drawing.revision);
            assert.equal(restored.staleRevisionRejected, true);
            assert.equal(restored.reference.storageKey, "resource:restored-render");
            assert.equal(restored.reference.type, "image/png");
            assert.equal(restored.publishedStorageKey, restored.reference.storageKey);
            assert.equal(uploads.length, uploadCount + 1);
            assert.equal(uploads[uploadCount].authorization, undefined);
            assert.match(uploads[uploadCount].body, /drawing-sketch-r\d+\.png/);
            assert.match(uploads[uploadCount].body, /\r\n\r\nrender\r\n/);
            if (scope === "current" && role === "editor") {
                const failed = await frameObject.evaluate((data) => window.restoreDownloaded(data, true), Array.from(archiveBytes));
                assert.equal(failed.corruptionApplied, true);
                assert.match(failed.error, /画布内容未完整保存到工作区/);
                assert.equal(failed.remainingProjects, 0);
                assert.equal(failed.durableProjects, 0);
            }
            assert.equal(await page.locator("#canvas").contentFrame().locator("#result").textContent(), "saved");
        } else {
            await frame.getByRole("button", { name: buttonName }).click();
            if (mode === "cancel" || mode === "switch") await frame.locator("#result").getByText("interrupted").waitFor();
            else await frame.locator("#result").getByText(/^error:/).waitFor();
            const frameObject = page.frames().find((item) => item.url().includes("/frame?"));
            assert.equal(await frameObject.evaluate(() => window.getSaveAttempts()), 0);
            assert.equal(downloads.length, 0);
        }
        assert.deepEqual(pageErrors, []);
        await context.close();
    }
    assert.deepEqual(projects, originalProjects);
    assert(calls.length > 0 && calls.every((item) => item.startsWith("GET /api/team/")));
    assert.deepEqual(unexpected, []);
    process.stdout.write("fixture passed: drawing restore concurrency all current editor viewer cancel switch missing\n");
} finally {
    await browser?.close();
    server.close();
    await once(server, "close");
}
