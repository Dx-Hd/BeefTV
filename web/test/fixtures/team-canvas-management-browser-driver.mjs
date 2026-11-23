import assert from "node:assert/strict";
import { chromium } from "playwright";

const chunks = [];
for await (const chunk of process.stdin) chunks.push(chunk);
const script = Buffer.concat(chunks).toString();

async function fixture(page, role) {
    const calls = [];
    const unexpected = [];
    const documents = new Map();
    const source = {
        id: "source", title: "团队画布", revision: 1, createdAt: "fixture", updatedAt: "fixture",
        nodes: [{ id: "node", type: "text", title: "文本", position: { x: 0, y: 0 }, width: 100, height: 100, metadata: { content: "保留内容", status: "success" } }],
        connections: [], chatSessions: [], activeChatId: null, backgroundMode: "grid", showImageInfo: false, viewport: { x: 0, y: 0, k: 1 }, directorScenes: [],
    };
    documents.set("source", source);
    documents.set("other", { ...source, id: "other", title: "其他画布" });
    await page.route("**/*", async (route) => {
        const request = route.request();
        const url = new URL(request.url());
        if (url.origin !== "http://127.0.0.1:4318") { unexpected.push(url.origin); await route.abort(); return; }
        if (url.pathname === "/host") {
            await route.fulfill({ contentType: "text/html", body: `<!doctype html><html><body><output id="switched"></output><iframe id="frame" src="/frame?role=${role}"></iframe><script>window.addEventListener('message',function(e){if(e.origin===location.origin&&e.source===document.getElementById('frame').contentWindow&&e.data.type==='dxtv-team-canvas-switch')document.getElementById('switched').textContent=e.data.canvasId})</script></body></html>` });
            return;
        }
        if (url.pathname === "/frame") {
            await route.fulfill({ contentType: "text/html", body: '<!doctype html><html><body><div id="root"></div><script type="module" src="/app.js"></script></body></html>' });
            return;
        }
        if (url.pathname === "/app.js") { await route.fulfill({ contentType: "text/javascript", body: script }); return; }
        if (url.pathname === "/favicon.ico") { await route.fulfill({ status: 204 }); return; }
        calls.push(`${request.method()} ${url.pathname}`);
        if (!url.pathname.startsWith("/api/team/") || request.headers().authorization !== "Bearer fixture-token") {
            unexpected.push(`${request.method()} ${url.pathname}`);
            await route.fulfill({ status: 403, json: { code: 403, msg: "unexpected fixture request" } });
            return;
        }
        const respond = (data) => route.fulfill({ json: { code: 0, data, msg: "" } });
        if (url.pathname === "/api/team/canvases" && request.method() === "GET") {
            await respond([...documents.values()].map((item) => ({ id: item.id, title: item.title })));
            return;
        }
        if (url.pathname === "/api/team/canvases" && request.method() === "POST") {
            const document = request.postDataJSON().document;
            documents.set(document.id, { ...document, revision: 1, createdAt: "server", updatedAt: "server", projectId: "", folderId: "", viewport: { x: 0, y: 0, k: 1 } });
            await respond({ id: document.id, revision: 1 });
            return;
        }
        const id = decodeURIComponent(url.pathname.slice("/api/team/canvases/".length));
        if (request.method() === "GET" && documents.has(id)) { await respond(documents.get(id)); return; }
        unexpected.push(`${request.method()} ${url.pathname}`);
        await route.fulfill({ status: 404, json: { code: 404, msg: "unexpected fixture request" } });
    });
    await page.goto("http://127.0.0.1:4318/host");
    const frame = page.frameLocator("#frame");
    await frame.getByRole("button", { name: "其他画布" }).waitFor();
    return { frame, calls, unexpected, documents };
}

const browser = await chromium.launch({ headless: true, timeout: 20_000 });
try {
    if (process.argv[2] === "editor") {
        const page = await browser.newPage();
        const { frame, calls, unexpected, documents } = await fixture(page, "editor");
        await frame.getByRole("button", { name: "复制当前画布" }).click();
        await frame.getByText("画布副本已创建").waitFor();
        await frame.getByRole("button", { name: "团队画布 副本" }).waitFor();
        const copy = [...documents.values()].find((document) => document.id !== "source" && document.id !== "other");
        assert.deepEqual(copy.nodes, documents.get("source").nodes);
        assert.equal(calls.filter((call) => call === "POST /api/team/canvases").length, 1);
        await frame.getByRole("button", { name: "其他画布" }).click();
        await page.waitForFunction(() => document.getElementById("switched")?.textContent === "other");
        assert.deepEqual(unexpected, []);
        await page.close();
    } else {
        const editorPage = await browser.newPage();
        const editor = await fixture(editorPage, "editor");
        await editor.frame.getByRole("button", { name: "制造未保存编辑" }).click();
        await editor.frame.getByRole("button", { name: "其他画布" }).click();
        await editor.frame.getByText("画布内容在保存期间发生变化，请再次保存后重试").waitFor();
        assert.equal(await editorPage.locator("#switched").textContent(), "");
        assert.deepEqual(editor.unexpected, []);
        await editorPage.close();

        const viewerPage = await browser.newPage();
        const viewer = await fixture(viewerPage, "viewer");
        assert.equal(await viewer.frame.getByRole("button", { name: "复制当前画布" }).count(), 0);
        await viewer.frame.getByRole("button", { name: "其他画布" }).click();
        await viewerPage.waitForFunction(() => document.getElementById("switched")?.textContent === "other");
        assert(viewer.calls.every((call) => call.startsWith("GET /api/team/")));
        assert.deepEqual(viewer.unexpected, []);
        await viewerPage.close();
    }
    process.stdout.write("fixture passed\n");
} finally {
    await browser.close();
}
