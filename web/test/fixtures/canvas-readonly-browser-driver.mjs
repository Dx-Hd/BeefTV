import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { chromium } from "playwright";

let script = "";
for await (const chunk of process.stdin) script += chunk;
const chrome = "C:/Program Files/Google/Chrome/Application/chrome.exe";
const executablePath = process.env.CHROME_PATH || (process.platform === "win32" && existsSync(chrome) ? chrome : undefined);
const browser = await chromium.launch({ headless: true, executablePath, timeout: 15000 });
const context = await browser.newContext({ viewport: { width: 1600, height: 1100 } });
const page = await context.newPage();
const unexpectedRequests = [];
const pageErrors = [];
page.on("pageerror", error => pageErrors.push(error.message));
await page.route("**/*", route => {
    const url = new URL(route.request().url());
    if (url.hostname !== "canvas-readonly.test") {
        unexpectedRequests.push(url.origin + url.pathname);
        return route.abort();
    }
    if (url.pathname === "/app.js") return route.fulfill({ contentType: "text/javascript", body: script });
    if (url.pathname === "/") return route.fulfill({ contentType: "text/html", body: '<style>.absolute{position:absolute}.relative{position:relative}.hidden{display:none}.h-full{height:100%}.w-full{width:100%}.overflow-hidden{overflow:hidden}</style><div id="root"></div><script type="module" src="/app.js"></script>' });
    unexpectedRequests.push(url.pathname);
    return route.abort();
});

async function mount() {
    unexpectedRequests.length = 0;
    pageErrors.length = 0;
    await page.goto("https://canvas-readonly.test/", { waitUntil: "domcontentloaded" });
    try {
        await page.getByTestId("mode").waitFor({ timeout: 10000 });
    } catch (error) {
        throw new Error(`Fixture did not mount: ${JSON.stringify({ pageErrors, unexpectedRequests })}`, { cause: error });
    }
}
async function resetEvents() { await page.evaluate(() => { window.canvasEvents.length = 0; }); }
async function events() { return page.evaluate(() => window.canvasEvents); }
async function videoMetadata() {
    await page.getByTestId("synthetic-video").waitFor({ timeout: 10000 });
    await page.getByTestId("synthetic-video").evaluate(video => {
        Object.defineProperties(video, { videoWidth: { configurable: true, value: 640 }, videoHeight: { configurable: true, value: 360 }, duration: { configurable: true, value: 12 } });
        video.dispatchEvent(new Event("loadedmetadata"));
    });
}

try {
    await mount();
    await page.getByText("可浏览的文字").waitFor();
    assert.equal(await page.getByRole("button", { name: "编辑节点名称：文字节点" }).count(), 0);
    assert.equal(await page.locator('[data-node-id="frame"] [aria-label="折叠背板"]').isDisabled(), true);
    await resetEvents();
    const shell = page.locator('[data-node-id="text"] .canvas-node-shell');
    await shell.dispatchEvent("mousedown", { button: 0 });
    await shell.dispatchEvent("dblclick");
    await shell.dispatchEvent("contextmenu", { button: 2 });
    await page.waitForFunction(() => document.querySelector('[data-testid="selection"]')?.textContent === "text");
    assert.deepEqual(await events(), ["select:text"]);
    assert.equal(await page.locator('[data-node-id="text"] textarea').count(), 0);
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(unexpectedRequests, []);

    await mount();
    const closedFrame = page.locator('[data-node-id="closed-frame"]');
    assert.equal(await page.locator('[data-node-id="frame-child"]').count(), 0);
    await resetEvents();
    await closedFrame.getByRole("button", { name: "展开背板" }).dispatchEvent("click");
    assert.equal(await closedFrame.getAttribute("data-canvas-frame-collapsed"), "false");
    assert.equal(await page.locator('[data-node-id="frame-child"]').count(), 1);
    await page.getByTestId("pan").dispatchEvent("click");
    assert.equal(await page.locator('[data-node-id="frame-child"]').count(), 0);
    await page.getByTestId("pan").dispatchEvent("click");
    assert.equal(await page.locator('[data-node-id="frame-child"]').count(), 1);
    assert.equal(await page.locator('[data-node-id="nested-child"]').count(), 0);
    const nestedFrame = page.locator('[data-node-id="nested-frame"]');
    await nestedFrame.getByRole("button", { name: "展开背板" }).dispatchEvent("click");
    assert.equal(await page.locator('[data-node-id="nested-child"]').count(), 1);
    assert.equal(await page.locator('[data-canvas-connection-id="inside-edge"]').count(), 1);
    await nestedFrame.getByRole("button", { name: "折叠背板" }).dispatchEvent("click");
    assert.equal(await page.locator('[data-node-id="nested-child"]').count(), 0);
    await closedFrame.locator('[aria-label="折叠背板"]').dispatchEvent("click");
    assert.equal(await page.locator('[data-node-id="frame-child"]').count(), 0);
    const folderNode = page.locator('[data-node-id="folder"]');
    await folderNode.getByRole("button", { name: "打开文件夹" }).dispatchEvent("click");
    assert.equal(await page.locator('[data-node-id="folder-child"]').count(), 1);
    await folderNode.getByRole("button", { name: "折叠背板" }).dispatchEvent("click");
    assert.equal(await page.locator('[data-node-id="folder-child"]').count(), 0);
    await page.locator('[data-node-id="linked-folder"]').getByRole("button", { name: "打开素材文件夹" }).dispatchEvent("click");
    await page.getByText("关联文字").waitFor();
    await page.getByRole("button", { name: "打开 关联文字" }).dispatchEvent("click");
    await page.getByRole("dialog", { name: "关联文字" }).getByText("合成关联内容").waitFor();
    await page.getByRole("dialog", { name: "关联文字" }).locator(".ant-modal-close").dispatchEvent("click");
    await page.getByRole("button", { name: "收起文件夹" }).dispatchEvent("click");
    assert.deepEqual(await events(), []);
    assert.equal(await page.evaluate(() => window.canvasDocument.find(node => node.id === "closed-frame").metadata.frame.collapsed), true);
    assert.equal(await page.evaluate(() => window.canvasDocument.find(node => node.id === "folder").metadata.frame.collapsed), true);
    await closedFrame.getByRole("button", { name: "展开背板" }).dispatchEvent("click");
    await page.getByTestId("mode").dispatchEvent("click");
    await page.getByTestId("mode").dispatchEvent("click");
    assert.equal(await closedFrame.getAttribute("data-canvas-frame-collapsed"), "true");
    assert.equal(await page.locator('[data-node-id="frame-child"]').count(), 0);
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(unexpectedRequests, []);

    await mount();
    const img = page.locator('img[alt="图片节点"]');
    await img.waitFor();
    await page.waitForFunction(() => document.querySelector('img[alt="图片节点"]')?.complete);
    await videoMetadata();
    await page.getByRole("button", { name: "播放音频节点" }).click();
    await page.getByRole("group", { name: "音频节点播放控件" }).getByText("00:01", { exact: true }).waitFor({ timeout: 8000 });
    assert.deepEqual((await events()).filter(value => /^(media|metadata|node):/.test(value)), []);
    await resetEvents();
    await page.getByTestId("mode").click();
    await page.waitForFunction(() => window.canvasEvents.includes("media:image"), null, { timeout: 8000 });
    await page.waitForFunction(() => window.canvasEvents.includes("metadata:audio"), null, { timeout: 8000 });
    await videoMetadata();
    await page.waitForFunction(() => window.canvasEvents.includes("media:video"), null, { timeout: 8000 });
    await resetEvents();
    await page.getByTestId("mode").click();
    await videoMetadata();
    assert.deepEqual((await events()).filter(value => /^(media|metadata|node):/.test(value)), []);
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(unexpectedRequests, []);

    await mount();
    const duration = page.getByLabel("镜头时长（秒）");
    const globalPrompt = page.getByLabel("全局提示词");
    assert.notEqual(await duration.getAttribute("readonly"), null);
    assert.notEqual(await globalPrompt.getAttribute("readonly"), null);
    assert.equal(await page.getByPlaceholder("描述这一镜发生的事").inputValue(), "第一镜");
    assert.equal(await page.getByRole("button", { name: "导入剧本" }).count(), 0);
    await resetEvents();
    await page.getByLabel("分镜内容列").selectOption("imageGenerationPrompt");
    assert.equal(await page.getByPlaceholder("描述首帧画面").count(), 1);
    assert.deepEqual((await events()).filter(value => value === "config" || value === "resize" || value.startsWith("generation:")), []);
    await page.getByTestId("mode").click();
    await duration.fill("7");
    await page.waitForFunction(() => window.canvasEvents.includes("generation:updateScriptRow"), null, { timeout: 8000 });
    await globalPrompt.fill("新提示词");
    await page.waitForFunction(() => window.canvasEvents.includes("generation:patchBatchTable"), null, { timeout: 8000 });
    assert.equal(await page.getByRole("button", { name: "编辑节点名称：文字节点" }).count(), 1);
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(unexpectedRequests, []);

    await mount();
    const frame = page.locator('[data-node-id="frame"]');
    await frame.dispatchEvent("mousedown", { button: 0 });
    await page.getByTestId("mode").dispatchEvent("click");
    await frame.getByRole("button", { name: "背板", exact: true }).dispatchEvent("dblclick");
    await frame.locator("input").fill("未提交背板");
    await resetEvents();
    await page.getByTestId("mode").dispatchEvent("click");
    assert.equal(await frame.locator("input").count(), 0);
    assert.equal((await events()).includes("title"), false);
    await page.getByTestId("mode").dispatchEvent("click");
    await frame.getByRole("button", { name: "调整背板尺寸" }).first().dispatchEvent("mousedown", { button: 0, clientX: 100, clientY: 100 });
    await resetEvents();
    await page.getByTestId("mode").dispatchEvent("click");
    await page.mouse.move(150, 150);
    assert.equal((await events()).includes("resize"), false);

    const folder = page.locator('[data-node-id="folder"]');
    await page.getByTestId("mode").dispatchEvent("click");
    await folder.getByRole("button", { name: "资料" }).dispatchEvent("click");
    await folder.locator("input").fill("未提交文件夹");
    await resetEvents();
    await page.getByTestId("mode").dispatchEvent("click");
    assert.equal(await folder.locator("input").count(), 0);
    assert.equal((await events()).includes("title"), false);
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(unexpectedRequests, []);

    await mount();
    await page.getByTestId("mode").dispatchEvent("click");
    const imageFile = await page.evaluateHandle(() => {
        const transfer = new DataTransfer();
        transfer.items.add(new File(["synthetic"], "image.png", { type: "image/png" }));
        return transfer;
    });
    await page.locator("[data-batch-reference-cell]").dispatchEvent("drop", { dataTransfer: imageFile });
    await page.waitForFunction(() => window.canvasEvents.includes("create-file"));
    await page.getByTestId("mode").dispatchEvent("click");
    await resetEvents();
    await page.evaluate(async () => { window.finishCanvasUpload(); await Promise.resolve(); await Promise.resolve(); });
    assert.equal((await events()).includes("generation:updateBatchRow"), false);

    await page.getByTestId("mode").dispatchEvent("click");
    await page.evaluate(() => {
        const input = document.querySelector('[data-node-id="script"] input[type="file"]');
        const file = new File(["synthetic"], "script.txt", { type: "text/plain" });
        Object.defineProperty(file, "arrayBuffer", { value: () => new Promise(resolve => { window.finishScriptImport = () => resolve(new TextEncoder().encode("合成剧本").buffer); }) });
        const transfer = new DataTransfer();
        transfer.items.add(file);
        input.files = transfer.files;
        input.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await page.waitForFunction(() => typeof window.finishScriptImport === "function");
    await page.getByTestId("mode").dispatchEvent("click");
    await resetEvents();
    await page.evaluate(async () => { window.finishScriptImport(); await Promise.resolve(); await Promise.resolve(); await Promise.resolve(); });
    assert.equal((await events()).includes("config"), false);
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(unexpectedRequests, []);

    await mount();
    assert.equal(await page.evaluate(() => window.startRealUpload()), null);
    assert.equal(await page.evaluate(() => window.uploadPhase || ""), "");
    await page.getByTestId("mode").dispatchEvent("click");
    await page.evaluate(() => { window.uploadPhase = ""; window.realUploadPending = window.startRealUpload(); });
    await page.waitForFunction(() => window.uploadPhase === "transport" && window.uploadNodes().length === 1);
    const beforePermissionChange = await page.evaluate(() => JSON.stringify(window.uploadNodes()));
    await page.evaluate(() => { window.deferUploadUpdate = true; window.uploadProgress(); });
    await page.waitForFunction(() => typeof window.flushUploadUpdate === "function");
    await page.getByTestId("mode").dispatchEvent("click");
    await page.getByTestId("mode").dispatchEvent("click");
    await resetEvents();
    assert.equal(await page.evaluate(async () => { window.flushUploadUpdate(); window.finishTransport(); return await window.realUploadPending; }), null);
    assert.equal(await page.evaluate(() => JSON.stringify(window.uploadNodes())), beforePermissionChange);
    assert.equal((await events()).includes("upload-write"), false);
    assert.equal(await page.evaluate(() => window.uploadPhase), "transport");

    await page.evaluate(() => { window.uploadPhase = ""; window.realUploadPending = window.startRealUpload(); });
    await page.waitForFunction(() => window.uploadPhase === "transport" && window.uploadNodes().length === 2);
    await page.evaluate(() => window.finishTransport());
    await page.waitForFunction(() => window.uploadPhase === "asset");
    const beforeAssetRevocation = await page.evaluate(() => JSON.stringify(window.uploadNodes()));
    await page.getByTestId("mode").dispatchEvent("click");
    assert.equal(await page.evaluate(() => window.uploadAssetSignal.aborted), true);
    await resetEvents();
    assert.equal(await page.evaluate(async () => { window.finishAsset(); return await window.realUploadPending; }), null);
    assert.equal(await page.evaluate(() => JSON.stringify(window.uploadNodes())), beforeAssetRevocation);
    assert.equal((await events()).includes("upload-write"), false);

    await page.getByTestId("mode").dispatchEvent("click");
    await page.evaluate(() => { window.uploadPhase = ""; window.realUploadPending = window.startRealUpload(); });
    await page.waitForFunction(() => window.uploadPhase === "transport" && window.uploadNodes().length === 3);
    await page.evaluate(() => window.finishTransport());
    await page.waitForFunction(() => window.uploadPhase === "asset");
    const uploadedId = await page.evaluate(async () => { window.finishAsset(); return await window.realUploadPending; });
    await page.waitForFunction((id) => window.uploadNodes().some(node => node.id === id && node.metadata?.assetId === "fixture-asset"), uploadedId);
    assert.equal(typeof uploadedId, "string");
    await page.evaluate(() => window.seedScript());
    await page.waitForFunction(() => window.uploadNodes().some(node => node.id === "replacement-script"));
    await page.evaluate(() => { window.replacementPending = window.startScriptReplacement(); });
    await page.waitForFunction(() => typeof window.finishReplacement === "function");
    await page.getByTestId("mode").dispatchEvent("click");
    await resetEvents();
    assert.equal(await page.evaluate(async () => { window.finishReplacement(); return await window.replacementPending; }), false);
    assert.equal(await page.evaluate(() => window.uploadNodes().find(node => node.id === "replacement-script").metadata.composerContent), "原内容");
    assert.equal((await events()).includes("upload-write"), false);
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(unexpectedRequests, []);
    console.log("只读画布行为验证通过");
} finally {
    await browser.close();
}
