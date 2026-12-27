import { strict as assert } from "node:assert";
import { existsSync } from "node:fs";
import { chromium } from "playwright";

const bytes = [];
for await (const chunk of process.stdin) bytes.push(chunk);
const js = Buffer.concat(bytes).toString("utf8");
const executablePath = [process.env.CHROME_PATH, "C:/Program Files/Google/Chrome/Application/chrome.exe", "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe"].find((p) => Boolean(p && existsSync(p)));
const browser = await chromium.launch({ executablePath, headless: true });
try {
    const page = await browser.newPage();
    page.setDefaultTimeout(12_000);
    const errors = [];
    page.on("pageerror", error => { errors.push(error.message); console.error(error.message); });
    const origin = "http://127.0.0.1:38999";
    const calls = [], starts = [], retries = [];
    let current = { id:"run", status:"running", version:2, steps:[{ nodeId:"scene", status:"running" }], outputs:[] };
    let wake;
    const advance = (status) => {
        current = { ...current, status, version: current.version + 1, steps:[{ nodeId:"scene", status:status === "paused" ? "running" : status }] };
        wake?.();
    };
    await page.route("**/*", async route => {
        const request = route.request();
        const url = new URL(request.url());
        if (url.origin !== origin) return route.abort();
        if (url.pathname === "/") return route.fulfill({ contentType:"text/html; charset=utf-8", body:'<!doctype html><div id="root"></div><script type="module" src="/app.js"></script>' });
        if (url.pathname === "/app.js") return route.fulfill({ contentType:"text/javascript", body:js });
        if (!url.pathname.startsWith("/api/") || request.method() !== "POST") return route.abort();
        const input = request.postDataJSON();
        const path = url.pathname.slice(4);
        calls.push(path);
        const result = (data) => route.fulfill({ json: { code:0, data, msg:"ok" } });
        if (path === "/canvas-workflows/template/runs") {
            starts.push(input.clientOperationId);
            if (starts.length === 1) return route.abort("failed");
        } else if (path === "/canvas-workflow-runs/changes") {
            const version = input.items[0].version;
            if (version === current.version) await new Promise(resolve => { wake = resolve; });
            return result({ runs: [current] });
        } else if (path === "/canvas-workflow-runs/run/pause") advance("paused");
        else if (path === "/canvas-workflow-runs/run/resume") advance("running");
        else if (path === "/canvas-workflow-runs/run/retry") {
            retries.push(input.expectedVersion);
            advance("succeeded");
        } else return route.abort();
        return result(current);
    });
    const button = (name) => page.getByRole("button", { name });
    await page.goto(origin);
    await button(/运行工作流/).click();
    await button(/确认上次提交/).waitFor();
    await page.reload();
    await button(/确认上次提交/).click();
    await button(/暂\s*停/).click();
    await button(/继续运行/).click();
    await button(/暂\s*停/).waitFor();
    advance("failed");
    await button(/重试失败步骤/).click();
    await button(/取\s*消/).click();
    assert.deepEqual(retries, []);
    await button(/重试失败步骤/).click();
    await button(/确认继续/).click();
    await page.getByText("已完成", { exact: true }).waitFor();
    assert.equal(starts.length, 2);
    assert.ok(starts[0]);
    assert.equal(starts[0], starts[1]);
    assert.deepEqual(retries,[5]);
    assert.deepEqual(calls.filter(path => !path.endsWith("/changes")), ["/canvas-workflows/template/runs", "/canvas-workflows/template/runs",
        "/canvas-workflow-runs/run/pause", "/canvas-workflow-runs/run/resume", "/canvas-workflow-runs/run/retry"]);
    assert.deepEqual(errors, []);
} finally { await browser.close(); }
