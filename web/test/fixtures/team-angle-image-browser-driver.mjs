import assert from "node:assert/strict";
import { chromium } from "playwright";

function overlaps(a, b) {
    return a.position.x < b.position.x + b.width && a.position.x + a.width > b.position.x && a.position.y < b.position.y + b.height && a.position.y + a.height > b.position.y;
}

const browser = await chromium.launch({ headless: true });
try {
    const page = await browser.newPage();
    page.setDefaultTimeout(10000);
    page.setDefaultNavigationTimeout(60000);
    const errors = [], unexpected = [];
    let maskUploads = 0, holdUpload = false, releaseUpload, signalUploadStarted, uploadHeld, uploadGate;
    function holdNextUpload() {
        holdUpload = true;
        uploadHeld = new Promise(resolve => { signalUploadStarted = resolve; });
        uploadGate = new Promise(resolve => { releaseUpload = resolve; });
    }
    async function waitForUpload() {
        let uploadTimeout;
        try { await Promise.race([uploadHeld, new Promise((_, reject) => { uploadTimeout = setTimeout(() => reject(new Error("蒙版上传没有开始")), 10000); })]); }
        finally { clearTimeout(uploadTimeout); }
    }
    page.on("pageerror", error => errors.push(error.message));
    await page.route("**/api/**", async route => {
        const request = route.request(), path = new URL(request.url()).pathname;
        if (!path.startsWith("/api/")) return route.continue();
        if (request.method() === "POST" && path === "/api/team/resources") {
            maskUploads++;
            if (holdUpload) { holdUpload = false; signalUploadStarted(); await uploadGate; }
            const size = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=", "base64").length;
            return route.fulfill({ json: { code: 0, data: { id: "fixture-mask", kind: "image", status: "ready", mimeType: "image/png", size, width: 1, height: 1 }, msg: "ok" } });
        }
        const data = path === "/api/team/models" ? { models: [{ modelKey: "fixture::image", displayName: "合成图片", capability: "image", protocol: "openai-image" }] }
            : path === "/api/team/image-point-rates" ? [{ modelKey: "fixture::image", size: "1024x1024", quality: "standard", pointsPerImage: 8, allowReferenceImage: true }]
            : path === "/api/team/point-rates" || path === "/api/team/audio-point-rates" || path === "/api/team/text-models" ? (path.endsWith("text-models") ? { models: [] } : []) : null;
        if (request.method() !== "GET" || data === null) { unexpected.push(`${request.method()} ${path}`); return route.fulfill({ status: 403, json: { code: 403, msg: "未配置的测试请求" } }); }
        return route.fulfill({ json: { code: 0, data, msg: "ok" } });
    });
    await page.goto(`${process.env.TEAM_ANGLE_FIXTURE_URL}/test/fixtures/team-angle-image-browser.html`);
    try { await page.getByTestId("node-count").waitFor(); } catch (error) { throw new Error(`测试页面未就绪: ${JSON.stringify(errors)} ${JSON.stringify(unexpected)} ${String(error)}`); }
    await page.evaluate(() => window.angleFixture.startEmotion());
    const emotion = await page.evaluate(() => ({ error: window.angleFixture.error, calls: window.angleFixture.calls, snapshot: window.angleFixture.snapshot() }));
    assert.equal(emotion.error, "团队表情编辑暂不可用");
    assert.equal(emotion.calls.length, 0);
    assert.equal(emotion.snapshot.nodes.length, 1);
    assert.equal(emotion.snapshot.connections.length, 0);
    await page.evaluate(() => { const f = window.angleFixture; void f.start(); void f.start(); });
    try { await page.waitForFunction(() => window.angleFixture.calls.length === 1, null, { timeout: 10000 }); } catch (error) { throw new Error(`团队生成未接收节点: ${JSON.stringify(await page.evaluate(() => window.angleFixture.error))} ${JSON.stringify(errors)} ${JSON.stringify(unexpected)} ${String(error)}`); }
    const call = await page.evaluate(() => window.angleFixture.calls[0]);
    assert.equal(call.nodes.length, 2);
    assert.equal(call.connections.length, 1);
    assert.equal(call.connections[0].fromNodeId, "source");
    assert.equal(call.connections[0].toNodeId, call.nodeId);
    assert.equal(call.preparedNodeId, call.nodeId);
    assert.deepEqual(call.references.image, ["source"]);
    const child = call.nodes.find(node => node.id === call.nodeId);
    assert.equal(child?.type, "image");
    assert.equal(child.metadata.model, "fixture::image");
    assert.equal(child.metadata.generatedFromNodeId, "source");
    assert.equal(child.metadata.status, "idle");
    assert.equal(child.metadata.count, 1);
    assert.ok(call.prompt.length > 0);
    await page.evaluate(() => window.angleFixture.release());
    await page.reload();
    await page.getByTestId("node-count").waitFor();
    await page.evaluate(() => window.angleFixture.addObstacles());
    await page.waitForFunction(() => window.angleFixture.snapshot().nodes.length === 3);
    await page.evaluate(() => { void window.angleFixture.start(); });
    await page.waitForFunction(() => window.angleFixture.calls.length === 1);
    const angleWithObstacles = await page.evaluate(() => window.angleFixture.calls[0]);
    const angleResult = angleWithObstacles.nodes.find(node => node.id === angleWithObstacles.nodeId);
    for (const existing of angleWithObstacles.nodes.filter(node => node.id !== angleResult.id)) assert.equal(overlaps(angleResult, existing), false);
    await page.evaluate(() => window.angleFixture.release());
    await page.reload();
    await page.getByTestId("node-count").waitFor();
    await page.evaluate(() => { void window.angleFixture.startMask(); void window.angleFixture.startMask(); });
    try { await page.waitForFunction(() => window.angleFixture.calls.length === 1, null, { timeout: 10000 }); } catch (error) { throw new Error(`团队蒙版生成未就绪: ${JSON.stringify(await page.evaluate(() => window.angleFixture.error))} ${JSON.stringify(errors)} ${JSON.stringify(unexpected)} ${String(error)}`); }
    const maskCall = await page.evaluate(() => window.angleFixture.calls[0]);
    assert.equal(maskUploads, 1);
    assert.deepEqual(maskCall.references.image, ["source"]);
    const maskTarget = maskCall.nodes.find(node => node.id === maskCall.nodeId);
    const maskNode = maskCall.nodes.find(node => node.id === maskTarget?.metadata.imageMaskNodeId);
    assert.equal(maskNode?.metadata.storageKey, "resource:fixture-mask");
    assert.equal(maskNode?.metadata.mimeType, "image/png");
    assert.equal(maskNode?.metadata.assetId, `asset-${maskNode.id}`);
    assert.equal(await page.evaluate(() => window.angleFixture.persisted.length), 1);
    assert.equal(maskCall.preparedNodeId, maskCall.nodeId);
    assert.equal(maskCall.connections.length, 1);
    assert.equal(maskCall.connections[0].fromNodeId, "source");
    await page.evaluate(() => window.angleFixture.release());
    await page.reload();
    await page.getByTestId("node-count").waitFor();
    await page.evaluate(() => { void window.angleFixture.startMask(2); });
    try { await page.waitForFunction(() => window.angleFixture.calls.length === 1, null, { timeout: 10000 }); } catch (error) { throw new Error(`团队批量蒙版未就绪: ${JSON.stringify(await page.evaluate(() => window.angleFixture.error))} ${String(error)}`); }
    const batchCall = await page.evaluate(() => window.angleFixture.calls[0]);
    const batchTarget = batchCall.preparedNodes.find(node => node.id === batchCall.preparedNodeId);
    const batchMaskId = batchCall.nodes.find(node => node.id === batchCall.nodeId).metadata.imageMaskNodeId;
    assert.equal(batchCall.count, 2);
    assert.equal(batchTarget?.metadata.imageMaskNodeId, batchMaskId);
    assert.deepEqual(batchCall.references.image, ["source"]);
    assert.equal(maskUploads, 2);
    await page.evaluate(() => window.angleFixture.release());
    await page.reload();
    await page.getByTestId("node-count").waitFor();
    await page.evaluate(() => window.angleFixture.addObstacles());
    await page.waitForFunction(() => window.angleFixture.snapshot().nodes.length === 3);
    await page.evaluate(() => { void window.angleFixture.startMask(); });
    await page.waitForFunction(() => window.angleFixture.calls.length === 1);
    const maskWithObstacles = await page.evaluate(() => window.angleFixture.calls[0]);
    const placedTarget = maskWithObstacles.nodes.find(node => node.id === maskWithObstacles.nodeId);
    const placedMask = maskWithObstacles.nodes.find(node => node.id === placedTarget.metadata.imageMaskNodeId);
    for (const existing of maskWithObstacles.nodes.filter(node => node.id !== placedTarget.id && node.id !== placedMask.id)) {
        assert.equal(overlaps(placedTarget, existing), false);
        assert.equal(overlaps(placedMask, existing), false);
    }
    assert.equal(overlaps(placedTarget, placedMask), false);
    assert.equal(maskUploads, 3);
    await page.evaluate(() => window.angleFixture.release());
    await page.reload();
    await page.getByTestId("node-count").waitFor();
    holdNextUpload();
    await page.evaluate(() => { window.angleFixture.maskRun = window.angleFixture.startMask(); });
    await waitForUpload();
    await page.evaluate(() => window.angleFixture.moveSource());
    await page.waitForFunction(() => window.angleFixture.snapshot().nodes.find(node => node.id === "source").position.x === 500);
    releaseUpload();
    await page.waitForFunction(() => window.angleFixture.calls.length === 1);
    const moved = await page.evaluate(() => window.angleFixture.calls[0]);
    const movedTarget = moved.nodes.find(node => node.id === moved.nodeId);
    const movedMask = moved.nodes.find(node => node.id === movedTarget.metadata.imageMaskNodeId);
    assert.deepEqual(movedTarget.position, { x: 796, y: 500 });
    assert.deepEqual(movedMask.position, { x: 500, y: 796 });
    await page.evaluate(() => window.angleFixture.release());
    await page.evaluate(() => window.angleFixture.maskRun);
    await page.reload();
    await page.getByTestId("node-count").waitFor();
    holdNextUpload();
    await page.evaluate(() => { window.angleFixture.maskRun = window.angleFixture.startMask(); });
    await waitForUpload();
    await page.evaluate(() => { window.angleFixture.current = false; });
    releaseUpload();
    await page.evaluate(() => window.angleFixture.maskRun);
    const abandoned = await page.evaluate(() => ({ calls: window.angleFixture.calls, snapshot: window.angleFixture.snapshot() }));
    assert.equal(abandoned.calls.length, 0);
    assert.equal(abandoned.snapshot.nodes.length, 1);
    assert.equal(abandoned.snapshot.connections.length, 0);
    await page.reload();
    await page.getByTestId("node-count").waitFor();
    await page.evaluate(async () => { window.angleFixture.emptyPersist = true; await window.angleFixture.startMask(); });
    const unsaved = await page.evaluate(() => ({ error: window.angleFixture.error, calls: window.angleFixture.calls, snapshot: window.angleFixture.snapshot() }));
    assert.equal(unsaved.error, "蒙版素材尚未确认保存，请核对后重试");
    assert.equal(unsaved.calls.length, 0);
    assert.equal(unsaved.snapshot.nodes.length, 1);
    assert.equal(unsaved.snapshot.connections.length, 0);
    assert.deepEqual(unexpected, []);
    assert.deepEqual(errors, []);
    console.log("team angle handoff passed");
} finally {
    await browser.close();
}
