import assert from "node:assert/strict";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { createServer } from "vite";
import { chromium } from "playwright";

const backend = process.env.BEEFTV_BATCH_TEST_ORIGIN;
const upstream = process.env.BEEFTV_BATCH_TEST_UPSTREAM;
// "retry" 和 "retrydrop" 使用服务端夹具令 shot-1 在请求发出前失败一次。
const retry = process.env.BEEFTV_BATCH_TEST_RETRY;
const loseReceipt = process.env.BEEFTV_BATCH_TEST_DROP === "1";
const count = Number(process.env.BEEFTV_BATCH_TEST_COUNT || "100");
const root = fileURLToPath(new URL("../", import.meta.url));

test("个人分镜真实执行器共用批次回执，分页恢复任务并回写原画布", { skip: !backend, timeout: 300_000 }, async () => {
    assert.match(backend, /^http:\/\/127\.0\.0\.1:\d+$/);
    assert.match(upstream, /^http:\/\/127\.0\.0\.1:\d+\/v1$/);
    const vite = await createServer({
        root, envDir: false, configFile: false, logLevel: "error", resolve: { alias: { "@": root + "src" } },
        esbuild: { jsx: "automatic" }, server: { host: "127.0.0.1", port: Number(process.env.BEEFTV_BATCH_TEST_PORT || 0), strictPort: true, hmr: false, proxy: { "/api": { target: backend, changeOrigin: false } } },
        plugins: [{ name: "fixture", configureServer(server) {
            server.middlewares.use("/batch-fixture", (_request, response) => {
                response.setHeader("Content-Type","text/html; charset=utf-8");
                response.end('<!doctype html><body><div id="root"></div><script type="module" src="/test/fixtures/personal-batch-harness.tsx"></script></body>');
            });
        }}],
    });
    let browser, page;
    const calls = [], problems = [];
    const counters = { bind: 0, revisionRequested: 0, bindBytes: 0, reduced: 0, patch: 0, patchBytes: 0, status: 0, statusBytes: 0 };
    const previous = new Map(), fields = new Map(), pending = [];
    async function record(res, path) {
        const req = res.request();
        if (path.endsWith("/changes")) {
            counters.status++;
            counters.statusBytes += (await res.body()).length;
        }
        if (req.method()==="PATCH" && path.startsWith("/api/canvas-projects/")) {
            counters.patch++;
            counters.patchBytes += req.postDataBuffer().length;
            for (const node of req.postDataJSON().delta.nodes?.upsert ?? []) {
                if (node.type!=="image") continue;
                const prior = previous.get(node.id), meta = node.metadata ?? {};
                if (prior) for (const key of new Set([...Object.keys(prior),...Object.keys(meta)])) {
                    if (JSON.stringify(prior[key])!==JSON.stringify(meta[key])) fields.set(key,(fields.get(key)??0)+1);
                }
                if (node.metadata?.taskBatchId && !counters.sample && meta.taskStatus==="succeeded") {
                    const shape = n => n && [n.status,n.taskStatus,n.taskStage,n.generationSubmissionState,n.taskClientOperationId?.split(":").map(part=>part.length),n.taskErrorCode];
                    counters.sample={ prior:shape(prior), current:shape(meta) };
                }
                previous.set(node.id,meta);
            }
        }
        if (path==="/api/ops/canvas.task.bind") {
            if (req.postDataJSON().projectionRevision) counters.revisionRequested++;
            const raw = await res.body();
            const receipt = JSON.parse(raw).data?.result;
            counters.bind++;
            counters.bindBytes += raw.length;
            if (!receipt?.canvas && receipt?.projectionRevision) counters.reduced++;
            for (const node of receipt?.canvas?.nodes ?? (receipt?.node ? [receipt.node] : [])) {
                if (node.type==="image") previous.set(node.id,node.metadata??{});
            }
        }
    }
    try {
        await vite.listen();
        const origin = "http://127.0.0.1:" + vite.httpServer.address().port;
        browser = await chromium.launch({ headless:true, executablePath: process.env.CHROME_PATH });
        const newContext = async () => {
            const ctx = await browser.newContext();
            await ctx.route("**/*",route => new URL(route.request().url()).origin === origin ? route.continue() : route.abort());
            return ctx;
        };
        let context = await newContext();
        const url = `${origin}/batch-fixture?count=${count}&upstream=${encodeURIComponent(upstream)}`;
        async function open(href) {
            page = await context.newPage();
            page.on("pageerror", error => problems.push(error.message.slice(0,200)));
            page.on("console", e => { if (e.type()==="error" && problems.length<10) problems.push(e.text().slice(0,150)); });
            page.on("requestfailed", req => { if (!req.url().includes("/api/") && problems.length<8) problems.push(new URL(req.url()).pathname+" "+req.failure()?.errorText); });
            page.on("response", res => {
                const { pathname } = new URL(res.url());
                if (res.status()>=400 && problems.length<8) {
                    problems.push(pathname+" "+res.status());
                    void res.json().then(body => problems.push([body.reason, body.msg].join(" ").slice(0,160))).catch(() => {});
                }
                if (res.ok() && pathname.startsWith("/api/")) pending.push(record(res, pathname).catch(()=>{}));
                if (pathname.startsWith("/api/")) calls.push({ path: pathname.replace(/^\/api\//,""), method:res.request().method(), status:res.status() });
            });
            await page.goto(href, {waitUntil:"domcontentloaded"});
            await page.waitForFunction(() => Boolean(document.querySelector("[data-qa=state]") || document.querySelector("vite-error-overlay") || !document.getElementById("root")), undefined, { timeout: 16_000 });
            await page.locator("[data-qa=state]").waitFor({ timeout: 2000 });
        }
        const state = async () => JSON.parse(await page.locator("[data-qa=state]").textContent());
        const click = label => page.getByRole("button",{name:label,exact:true}).click();
        const wait = (fn, timeout=40000) => page.waitForFunction(fn,count,{timeout});
        await open(url);
        const start = Date.now();
        const projectId = (await state()).projectId;
        let dropped = 0;
        if (retry) {
            if (retry === "rejected" || retry === "blocked") {
                await page.route(/\/api\/task-batches\/[^/]+$/, route => route.fulfill({
                    status: retry === "blocked" ? 400 : 429, json: retry === "blocked"
                        ? { code: 400, reason: "invalid_argument", msg: "第二镜参数无效，未受理", details: {batchItemIndex: 1} }
                        : { code: 429, reason: "rate_limit", msg: "限流，未提交", details: {batchItemIndex: 1} },
                }), { times: 1 });
            }
            await click("开始批次");
            await wait(n => {
                const s=JSON.parse(document.querySelector("[data-qa=state]").textContent);
                return s.media===n-1 && s.status==="partial_failed";
            },140000);
            const partial = await state();
            console.log("before retry", JSON.stringify(partial));
            assert.equal(partial.failed, 1);
            assert.equal(partial.failedStates[0].node, "shot-1");
            assert.equal(partial.failedStates[0].taskBound, retry !== "rejected" && retry !== "blocked");
            await click("保存");
            await wait(() => document.body.dataset.saved==="yes");
            await click("重试失败项");
            const confirm = page.getByRole("button",{name:"确认重试",exact:true});
            if (retry === "blocked") {
                assert.equal(partial.failedStates[0].confirm, true);
                await page.getByText(/需要先处理失败原因/).waitFor({timeout:4000});
                assert.equal(await confirm.count(),0);
                assert.equal(calls.filter(r=>r.path.endsWith("/control")).length,0);
                assert.equal(calls.filter(r=>r.method==="POST" && /^task-batches\/[^/]+$/.test(r.path)).length,2);
                assert.equal((await state()).failed,1);
                return;
            }
            await confirm.waitFor({timeout:4000});
            assert.equal(calls.filter(r => r.path.endsWith("/control")).length, 0);
            let accept;
            const received = new Promise((resolve, reject) => { accept={resolve,reject}; });
            if (retry !== "rejected") {
                await page.route(/\/api\/task-batches\/[^/]+\/control$/, async route => {
                    try {
                        const request = route.request().postDataJSON();
                        assert.equal(request.action, "retry");
                        assert.equal(Object.keys(request.failed).length, 1);
                        const result = await route.fetch();
                        assert.equal(result.status(), 200);
                        if (retry === "retrydrop") dropped++;
                        else await route.fulfill({response:result});
                        accept.resolve();
                    } catch (error) { accept.reject(error); }
                });
            }
            await confirm.click();
            if (retry !== "rejected") await received;
            if (retry !== "retrydrop") {
                await wait(n => JSON.parse(document.querySelector("[data-qa=state]").textContent).media===n);
                assert.equal((await state()).failed,0);
                await click("保存");
                await wait(() => document.body.dataset.saved==="yes");
            }
            await context.close();
            context = await newContext();
        } else if (loseReceipt) {
            let saved;
            const received = new Promise((resolve, reject) => { saved = { resolve, reject }; });
            await page.route(/\/api\/task-batches\/[^/]+$/, async route => {
                try {
                    const result = await route.fetch();
                    const data = await result.json();
                    assert.equal(result.status(), 200);
                    assert.equal(data.data.tasks.length, count);
                    dropped++;
                    saved.resolve();
                    // 保留服务端提交，关闭页面前不给发起方任何响应。
                } catch (error) { saved.reject(error); }
            });
            await click("开始批次");
            await received;
            await context.close();
            context = await newContext();
        } else {
            await click("开始批次");
            await wait(n => {
                const s=JSON.parse(document.querySelector("[data-qa=state]").textContent);
                return s.accepted===n || s.failed;
            });
            const initial = await state();
            console.log("submission",initial,Date.now()-start);
            assert.equal(initial.accepted, count);
            assert.equal(initial.failed,0);
            await click("暂停或继续");
            await wait(() => JSON.parse(document.querySelector("[data-qa=state]").textContent).server.state==="paused");
            await click("保存");
            await wait(() => document.body.dataset.saved==="yes");
            await page.close();
            await open(url+"&project="+encodeURIComponent(initial.projectId));
            await wait(() => JSON.parse(document.querySelector("[data-qa=state]").textContent).server?.state==="paused");
            await click("暂停或继续");
            await wait(() => JSON.parse(document.querySelector("[data-qa=state]").textContent).server?.state==="running");
            await page.close();
        }
        await open(url+"&project="+encodeURIComponent(projectId));
        if (retry) await page.evaluate(() => document.body.dataset.retryCase = "1");
        await wait(n => {
            const s=JSON.parse(document.querySelector("[data-qa=state]").textContent);
            return (s.media===n && s.status==="completed") || (s.failed && !document.body.dataset.retryCase);
        },retry ? 19000 : 140000);
        const final = await state();
        assert.equal(final.failed,0);
        assert.equal(final.media,count);
        assert.equal(final.connections,count);
        assert.equal(final.status,"completed");
        await click("保存");
        await wait(() => document.body.dataset.saved==="yes");
        const saved = await page.evaluate(async id => (await (await fetch("/api/canvas-projects/"+encodeURIComponent(id))).json()).data.project, projectId);
        assert.equal(saved.nodes.filter(n=>n.metadata?.storageKey && n.metadata?.status==="success").length,count);
        assert.equal(saved.connections.length,count);
        assert.equal(saved.nodes.filter(n => n.metadata?.status === "success" &&
            (n.metadata?.taskErrorCode || n.metadata?.taskFailureDiagnostics || n.metadata?.errorDetails)).length,0);
        const submits = calls.filter(r=>r.method==="POST" && /^task-batches\/[^/]+$/.test(r.path));
        assert.equal((loseReceipt ? dropped : 0) + submits.length, retry==="rejected" ? 3 : 1);
        assert.equal(submits.filter(s=>s.status>=400).length, retry==="rejected" ? 1 : 0);
        if (retry==="retrydrop") assert.equal(dropped,1);
        assert.equal(calls.filter(r=>r.path==="tasks" && r.method==="POST").length,0);
        await Promise.all(pending);
        console.log("traffic",JSON.stringify({counters,fields:Object.fromEntries(fields)}));
        console.log("completed",JSON.stringify({final,dropped, durationMs:Date.now()-start,
            changes:calls.filter(r=>r.path.endsWith("/changes")).length,
            taskQueries:calls.filter(r=>r.path.startsWith("tasks/")).length,
            httpErrors:calls.filter(r=>r.status>=400).length, problems:problems.slice(0,3) }));
    } catch(error) {
        if (page && !page.isClosed()) console.error("snapshot",(await page.locator("body").innerText().catch(()=>"")).slice(0,550));
        console.error("diagnostics",problems.slice(0,6),calls.filter(r=>r.status>=400).slice(0,5),calls.slice(-6));
        throw error;
    } finally {
        await browser?.close();
        await vite.close();
    }
});
