import { test } from "node:test";
import assert from "node:assert/strict";
import { createServer as createNetServer } from "node:net";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { createServer } from "vite";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const stages = ["analyze_art_scene", "review_art_composition", "review_art_color", "review_art_lighting", "review_art_structure"];
const digest = "a".repeat(64);
const scene = { imageType:"landscape", style:[], subjects:[], intendedFocus:"风景", compositionType:[], lightingType:[], mood:"平静", estimatedIntent:"空间感", sceneDepth:"medium" };

test("批改交付断线后恢复原报告，不再购买阶段", { timeout: 120000 }, async () => {
    const sandbox = await mkdtemp(path.join(tmpdir(), "team-art-critique-delivery-"));
    const port = await new Promise((resolve, reject) => { const server = createNetServer(); server.once("error", reject); server.listen(0, "127.0.0.1", () => { const selected = server.address().port; server.close(error => error ? reject(error) : resolve(selected)); }); });
    const vite = await createServer({ root, configFile:false, envDir:sandbox, cacheDir:path.join(sandbox,"vite"), envPrefix:"SYNTHETIC_FIXTURE_", resolve:{ alias:{ "@":path.join(root,"src") } }, esbuild:{ jsx:"automatic" }, server:{ host:"127.0.0.1", port, strictPort:true, watch:{ ignored:["**/*"] } }, logLevel:"silent" });
    let browser, closing = false;
    const errors = [], submissions = [], applications = [];
    const receipts = new Map();
    try {
        await vite.listen();
        const origin = `http://127.0.0.1:${vite.httpServer.address().port}`;
        browser = await chromium.launch({ headless:true });
        const context = await browser.newContext({ serviceWorkers:"block" });
        const page = await context.newPage();
        page.setDefaultTimeout(30000);
        page.on("pageerror", error => errors.push(error.message));
        await context.route("**/*", async route => {
            try {
                const request = route.request(), url = new URL(request.url());
                if (url.origin !== origin) { errors.push("external request"); return route.abort(); }
                if (url.pathname === "/_fixture") return route.fulfill({ contentType:"text/html", body:'<!doctype html><html><meta charset="utf-8"><body><div id="root"></div><script type="module" src="/test/fixtures/team-art-critique-run-harness.tsx"></script></body></html>' });
                if (!url.pathname.startsWith("/api/")) return route.continue();
                if (!url.pathname.startsWith("/api/team/") || request.headers().authorization !== "Bearer fixture-token") { errors.push(`unexpected API ${request.method()} ${url.pathname}`); return route.abort(); }
                const reply = data => route.fulfill({ json:{ code:0, data, msg:"ok" } });
                if (url.pathname === "/api/team/art-critique/active") return reply({ state:"missing", configRevision:0 });
                if (url.pathname === "/api/team/art-critique/lookup") {
                    const body = request.postDataJSON().request;
                    return reply(receipts.get(body.operationId) || { state:"missing" });
                }
                if (url.pathname === "/api/team/art-critique/quote") {
                    const body = request.postDataJSON();
                    return reply({ operationId:body.operationId, canvasId:body.canvasId, canvasRevision:body.canvasRevision, nodeId:body.nodeId, sourceNodeId:body.sourceNodeId, resourceId:"image", contentSha256:digest, configRevision:1, pricing:{ modelKey:body.modelKey, stage:body.stage, rateRevision:1, points:5 }, confirmation:digest });
                }
                if (url.pathname === "/api/team/art-critique/submit") {
                    const body = request.postDataJSON();
                    assert.equal(body.confirmed, true);
                    submissions.push(body.request.stage);
                    const result = body.request.stage === stages[0] ? { scene } : { candidates:[] };
                    const receipt = { state:"received", operationId:body.request.operationId, stage:body.request.stage, confirmation:digest, resourceId:"image", contentSha256:digest, canvasRevision:1, configRevision:1, response:{ content:"", toolCalls:[{ id:body.request.stage, type:"function", function:{ name:body.request.stage, arguments:JSON.stringify(result) } }] } };
                    receipts.set(body.request.operationId, receipt);
                    return reply({ receipt, replayed:false });
                }
                if (url.pathname === "/api/team/art-critique/apply") {
                    const body = request.postDataJSON();
                    applications.push(body);
                    if (applications.length === 1) return route.abort();
                    assert.deepEqual(body, applications[0]);
                    return reply({ runId:body.runId, canvasId:body.canvasId, nodeId:body.nodeId, revision:body.canvasRevision+1, replayed:true });
                }
                errors.push(`unexpected API ${request.method()} ${url.pathname}`);
                return route.abort();
            } catch (error) { if (!closing) { errors.push(String(error)); await route.abort().catch(() => {}); } }
        });
        await page.goto(`${origin}/_fixture`);
        await page.getByRole("button", { name:"开始或恢复" }).click();
        for (const stage of stages) {
            await page.waitForFunction(expected => document.querySelector('[data-testid="stage"]')?.textContent === expected, stage);
            await page.getByRole("button", { name:"确认 5 积分" }).click();
        }
        await page.waitForFunction(() => document.querySelector('[data-testid="status"]')?.textContent?.startsWith("失败："));
        assert.deepEqual(submissions, stages);
        assert.equal(applications.length, 1);
        await page.getByRole("button", { name:"开始或恢复" }).click();
        await page.getByText("已恢复交付").waitFor();
        assert.deepEqual(submissions, stages);
        assert.equal(applications.length, 2);
        assert.deepEqual(errors, []);
        closing = true;
        await context.close();
    } finally {
        closing = true;
        await browser?.close();
        await vite.close();
        await rm(sandbox, { recursive:true, force:true });
    }
});
