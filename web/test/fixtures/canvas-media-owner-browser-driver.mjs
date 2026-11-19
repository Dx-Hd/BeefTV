import assert from "node:assert/strict";
import { chromium } from "playwright";

const url = process.argv[2];
if (!url || !url.startsWith("http://127.0.0.1:")) throw new Error("A loopback fixture URL is required");
const browser = await chromium.launch({ headless: true });
let cases = 0;
const tools = ["cropImageNode", "cropVideoNode", "saveAnnotatedImageNode", "extractVideoFrames", "confirmInlineVideoTrim", "extractAudioFromVideo", "mergeVideosByIds", "addPanoramaCaptureNode", "splitImageNode", "maskEditImageNode", "upscaleImageNode", "generateAngleNode", "generateEmotionNode"];

async function withPage(name, run) {
    const page = await browser.newPage();
    const errors = [];
    page.on("pageerror", error => errors.push(error.message));
    page.setDefaultTimeout(10_000);
    try {
        await page.goto(url);
        await page.waitForFunction(() => Boolean(window.__mediaTest?.start));
        await run(page);
        cases++;
    } catch (error) {
        console.error(`Failed case: ${name}`, errors);
        throw error;
    } finally { await page.close(); }
}

try {
    for (const tool of tools) {
        await withPage(`${tool}: same owner`, async page => {
            await page.evaluate(name => window.__mediaTest.start(name), tool);
            await page.waitForFunction(() => Boolean(window.__mediaTest.release) || window.__mediaTest.done);
            assert.equal(await page.evaluate(() => window.__mediaTest.error), null);
            assert.equal(await page.evaluate(() => Boolean(window.__mediaTest.release)), true);
            await page.evaluate(() => window.__mediaTest.release());
            await page.waitForFunction(() => window.__mediaTest.done);
            const result = await page.evaluate(() => window.__mediaTest.snapshot());
            assert.equal(result.error, null);
            assert.ok(result.nodes.length > 2);
            assert.ok(result.persisted > 0);
        });
        for (const mode of ["canvas", "canvas-back"]) {
            await withPage(`${tool}: ${mode} during first wait`, async page => {
                await page.evaluate(name => window.__mediaTest.start(name), tool);
                await page.waitForFunction(() => Boolean(window.__mediaTest.release) || window.__mediaTest.done);
                assert.equal(await page.evaluate(() => window.__mediaTest.error), null);
                assert.equal(await page.evaluate(() => Boolean(window.__mediaTest.release)), true);
                await page.evaluate(value => window.__mediaTest.switchOwner(value === "canvas-back" ? "canvas" : value), mode);
                await page.waitForFunction(() => window.__mediaTest.snapshot().nodes.every(node => node.title === "new-owner"));
                if (mode === "canvas-back") {
                    await page.evaluate(() => window.__mediaTest.switchOwner("canvas-return"));
                    await page.waitForFunction(() => window.__mediaTest.snapshot().projectId === "media-canvas-a");
                }
                const before = await page.evaluate(() => window.__mediaTest.snapshot());
                await page.evaluate(() => window.__mediaTest.release());
                await page.waitForFunction(() => window.__mediaTest.done);
                const after = await page.evaluate(() => window.__mediaTest.snapshot());
                assert.equal(after.error, null);
                assert.deepEqual(after.nodes, before.nodes);
                assert.deepEqual(after.connections, []);
                assert.deepEqual(after.calls, before.calls);
                assert.equal(after.persisted, 0);
                assert.equal(after.bound, 0);
                assert.equal(after.running, null);
            });
        }
    }
    for (const tool of ["cropImageNode", "cropVideoNode", "splitImageNode", "upscaleImageNode"]) {
        for (const ending of ["canvas", "unmount", "late-error"]) {
            await withPage(`${tool}: ${ending} during later wait`, async page => {
                await page.evaluate(name => window.__mediaTest.start(name, 2), tool);
                await page.waitForFunction(() => Boolean(window.__mediaTest.release) || window.__mediaTest.done);
                assert.equal(await page.evaluate(() => window.__mediaTest.calls.length), 2);
                assert.equal(await page.evaluate(() => window.__mediaTest.error), null);
                if (ending === "unmount") await page.evaluate(() => window.__mediaTest.unmount());
                else {
                    await page.evaluate(mode => window.__mediaTest.switchOwner(mode === "late-error" ? "canvas" : mode), ending);
                    await page.waitForFunction(() => window.__mediaTest.snapshot().nodes.every(node => node.title === "new-owner"));
                }
                const before = await page.evaluate(() => window.__mediaTest.snapshot());
                await page.evaluate(fail => fail ? window.__mediaTest.reject() : window.__mediaTest.release(), ending === "late-error");
                await page.waitForFunction(() => window.__mediaTest.done);
                const after = await page.evaluate(() => window.__mediaTest.snapshot());
                assert.deepEqual(after.nodes, before.nodes);
                assert.deepEqual(after.calls, before.calls);
                assert.equal(after.persisted, 0);
                assert.equal(after.bound, 0);
                assert.equal(after.error, null);
            });
        }
    }
    assert.equal(cases, 51);
    console.log(`canvas media ownership: ${cases} cases passed`);
} finally { await browser.close(); }
