import assert from "node:assert/strict";
import { strFromU8, unzipSync } from "fflate";
import { chromium } from "playwright";

const origin = process.argv[2];
const browser = await chromium.launch({ headless: true });
try {
    const context = await browser.newContext({ serviceWorkers: "block" });
    const page = await context.newPage();
    const errors = [];
    let interrupted = false;
    page.on("pageerror", (error) => errors.push(error.message));
    await page.route("**/*", async (route) => {
        const request = route.request();
        if (new URL(request.url()).origin !== origin) { errors.push("external request"); await route.abort(); return; }
        if (request.method() === "POST" && request.url().includes("/api/team/canvas-imports/") && !interrupted) {
            interrupted = true;
            const response = await route.fetch();
            assert.equal(response.status(), 200);
            await route.abort("connectionreset");
            return;
        }
        await route.continue();
    });
    await page.goto(`${origin}/fixture?role=editor`);
    await page.locator("#status").getByText("ready").waitFor();
    const pendingDownload = page.waitForEvent("download", { timeout: 15000 });
    await page.getByRole("button", { name: "导出" }).click();
    const download = await pendingDownload;
    await page.locator("#status").getByText("saved").waitFor();
    const stream = await download.createReadStream();
    const chunks = [];
    for await (const chunk of stream) chunks.push(chunk);
    const archiveBytes = Buffer.concat(chunks);
    const files = unzipSync(archiveBytes);
    const manifest = JSON.parse(strFromU8(files["projects.json"]));
    const sidecar = JSON.parse(strFromU8(files["team-assets.json"]));
    assert.equal(manifest.app, "infinite-canvas");
    assert.equal(manifest.version, 4);
    assert.equal(manifest.projects.length, 1);
    assert.equal(sidecar.version, 1);
    assert.equal(sidecar.assets.length, 6);
    const exported = manifest.projects[0];
    assert.equal(exported.drawingDocuments.length, 1);
    const exportedDrawing = exported.drawingDocuments[0];
    assert.equal(exportedDrawing.snapshot.elements[0].id, "shape");
    for (const path of [exported.files[0].path, exportedDrawing.previewPath, exportedDrawing.generationRender.path]) {
        assert.deepEqual(Array.from(files[path].slice(0, 8)), [137, 80, 78, 71, 13, 10, 26, 10]);
    }
    await page.evaluate((bytes) => window.selectDownloadedArchive(bytes), Array.from(archiveBytes));
    await page.getByRole("button", { name: "导入" }).click();
    await page.locator("#status").getByText(/^error:/).waitFor();
    assert.equal(interrupted, true);
    await page.getByRole("button", { name: "核对原操作" }).click();
    await page.locator("#status").getByText("committed").waitFor();
    const first = await page.evaluate(() => window.importResult);
    assert.equal(first.projectIds.length, 1);
    assert.equal(first.assetIds.length, 6);
    assert.equal(first.resourceIds.length, 7);
    await page.getByRole("button", { name: "导入" }).click();
    await page.locator("#status").getByText("committed").waitFor();
    assert.deepEqual(await page.evaluate(() => window.importResult), first);
    assert.notEqual(first.projectIds[0], exported.project.id);
    const canvas = await page.evaluate(async (id) => (await (await fetch(`/api/team/canvases/${id}`)).json()).data, first.projectIds[0]);
    const importedAssets = await page.evaluate(async (ids) => Promise.all(ids.map(async (id) => {
        const response = await fetch(`/api/team/assets/${id}`);
        if (!response.ok) throw new Error(`asset fetch failed: ${response.status}`);
        return (await response.json()).data;
    })), first.assetIds);
    const textAsset = importedAssets.find((asset) => asset.kind === "text");
    const imageAsset = importedAssets.find((asset) => asset.title === "图片素材");
    assert(textAsset && imageAsset);
    const text = canvas.nodes.find((node) => node.id === "text");
    const image = canvas.nodes.find((node) => node.id === "image");
    const drawing = canvas.nodes.find((node) => node.id === "drawing");
    const group = canvas.nodes.find((node) => node.id === "group");
    assert.equal(group.type, "frame");
    assert.equal(text.parentId, group.id);
    assert.equal(text.metadata.content, `引用 @[asset:${textAsset.id}]`);
    assert.equal(image.metadata.assetId, imageAsset.id);
    assert(!sidecar.assets.some((item) => item.document.id === textAsset.id || item.document.id === imageAsset.id));
    for (const [name, mime] of [["jpeg", "image/jpeg"], ["webp", "image/webp"], ["wav", "audio/wav"], ["mp3", "audio/mpeg"]]) {
        const node = canvas.nodes.find((item) => item.id === name);
        const asset = importedAssets.find((item) => item.title === name);
        const sourceAsset = sidecar.assets.find((item) => item.document.title === name);
        assert(node && asset && sourceAsset);
        assert.equal(node.metadata.assetId, asset.id);
        assert.equal(node.metadata.storageKey, asset.data.storageKey);
        assert.notEqual(asset.id, sourceAsset.document.id);
        assert.equal(asset.data.mimeType, mime);
        const loaded = await page.evaluate(async ({ url, kind, expectedDuration }) => {
            const response = await fetch(url);
            if (!response.ok) throw new Error(`resource fetch failed: ${response.status}`);
            const blob = await response.blob();
            const bytes = await blob.arrayBuffer();
            if (kind === "audio") {
                const audio = new AudioContext();
                const decoded = await audio.decodeAudioData(bytes.slice(0));
                await audio.close();
                if (Math.abs(decoded.duration - expectedDuration) > 0.001) throw new Error("audio duration differs");
            } else {
                const image = await createImageBitmap(blob);
                if (image.width !== 2 || image.height !== 2) throw new Error("image dimensions differ");
                image.close();
            }
            return Array.from(new Uint8Array(bytes));
        }, { url: node.metadata.content, kind: node.type, expectedDuration: name === "mp3" ? 0.15 : 1 });
        assert.deepEqual(Buffer.from(loaded), Buffer.from(files[sourceAsset.files[0].path]));
    }
    assert.notEqual(drawing.metadata.drawingId, exportedDrawing.drawingId);
    const drawingRecord = await page.evaluate(async ({ id, drawingId }) => (await (await fetch(`/api/team/canvases/${id}/drawings/${drawingId}`)).json()).data.drawing, { id: first.projectIds[0], drawingId: drawing.metadata.drawingId });
    assert.equal(drawing.metadata.drawingRevision, drawingRecord.revision);
    assert.notEqual(drawingRecord.revision, 7);
    assert(drawingRecord.previewResourceId);
    assert(drawingRecord.render.resourceId);
    const reference = await page.evaluate(({ id, drawingId, revision, shapeCount }) => window.resolveRestoredDrawing(id, drawingId, revision, shapeCount), { id: first.projectIds[0], drawingId: drawing.metadata.drawingId, revision: drawing.metadata.drawingRevision, shapeCount: drawing.metadata.drawingShapeCount });
    assert.equal(reference.storageKey, `resource:${drawingRecord.render.resourceId}`);
    assert.match(reference.url, /^\/api\/team\/resources\/[^/]+\/file$/);
    assert.deepEqual(errors, []);
    await context.close();

    const viewerContext = await browser.newContext({ serviceWorkers: "block" });
    const viewer = await viewerContext.newPage();
    await viewer.route("**/*", async (route) => {
        if (new URL(route.request().url()).origin !== origin) { await route.abort(); return; }
        await route.continue();
    });
    await viewer.goto(`${origin}/fixture?role=viewer`);
    await viewer.locator("#status").getByText("ready").waitFor();
    await viewer.getByRole("button", { name: "导入" }).click();
    await viewer.locator("#status").getByText(/查看成员不能导入/).waitFor();
    const rejected = await viewer.evaluate(async () => {
        const archive = await (await fetch("/fixture.zip")).blob();
        return (await fetch("/api/team/canvas-imports/viewer-bypass", { method: "POST", body: archive })).status;
    });
    assert.equal(rejected, 403);
    await viewerContext.close();
    process.stdout.write("team import browser fixture passed\n");
} finally {
    await browser.close();
}
