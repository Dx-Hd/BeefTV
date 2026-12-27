import { after, before, beforeEach, test } from "node:test";
import assert from "node:assert/strict";
import { setTimeout as sleep } from "node:timers/promises";
import { existsSync } from "node:fs";
import { chromium } from "playwright";

const chunks = [];
for await (const chunk of process.stdin) chunks.push(chunk);
const js = Buffer.concat(chunks).toString("utf8");
const origin = "http://127.0.0.1:38491";
// The hook receives persisted nodes from a later project snapshot. Only HTTP is simulated.
const canvas = "canvas-a";
const ids = ["left", "middle", "right"];
const taskId = "one-paid-generation";
const op = "batch:board:shot:0";
const now = "2026-12-22T00:00:00Z";
const image = (i) => ({
    status: "success", storageKey: "resource:output-" + i, content: "/api/resources/output-" + i + "/file",
    naturalWidth: 320 + i, naturalHeight: 180, mimeType: "image/png", bytes: 512,
});
function nodes(batch = true, hasReceipt = true) {
    const initial = {
        status: "loading", taskClientOperationId: op, generationSubmissionState: hasReceipt ? "accepted" : "submitting",
        ...(hasReceipt ? { taskId, taskStatus: "running" } : {}), ...(batch ? { taskBatchId: "board" } : {}),
    };
    const node = (id, metadata) => ({
        id, type: "image", title: id, position: { x: 0, y: 0 }, width: 320, height: 180, metadata: { ...initial, ...metadata },
    });
    return [node("group", { isBatchRoot: true, batchChildIds: ids, generationOutputNodeIds: ids }),
        ...ids.map((id, taskOutputIndex) => node(id, { batchRootId: "group", taskOutputIndex }))];
}
function receipt(failed = false) {
    return {
        id: taskId, type: "canvas_image", projectId: canvas, clientOperationId: op, clientContext: { nodeId: ids[0] },
        prompt: "fixture", attempts: 1, createdAt: now, updatedAt: now,
        inputJson: JSON.stringify({ metadata: { nodeId: ids[0], sourceNodeId: "group", outputNodeIds: ids } }),
        ...(failed ? { status: "failed", error: "模型拒绝请求", outcome: { phase: "failed", regenerate: "confirm", reason: "no_result" } }
            : { status: "succeeded", resultJson: JSON.stringify({ mode: "image", images: ids.map((_, i) => image(i)) }),
                outcome: { phase: "ready", regenerate: "allowed", reason: "result_ready" } }),
    };
}


let browser, page, persisted, requests, bindings, fail, barrier;
const send = data => Response.json({code: 0, data, msg: "ok"});
async function respond(req) {
    const path = new URL(req.url).pathname;
    if (path === "/test.js") return new Response(js, { headers: { "Content-Type": "text/javascript" } });
    if (!path.startsWith("/api/")) return new Response('<div id="root"></div><script type="module" src="/test.js"></script>', { headers: { "Content-Type": "text/html" } });
    requests.push(req.method + " " + path);
    if (path === "/api/task-batches/paused/changes") {
        if ((await req.json()).known?.["held-task"]) await sleep(100);
        return send({batch:{id:"paused",projectId:canvas,sourceNodeId:"other",state:"paused",revision:2},
            links:[{taskId:"held-task",nodeId:"pending",targetId:"pending",updatedAt:now}],total:1,more:false,
            tasks:[{...receipt(),id:"held-task",clientOperationId:"held-op",clientContext:{nodeId:"pending"},
                inputJson:JSON.stringify({metadata:{nodeId:"pending"}}),status:"queued",resultJson:""}]});
    }
    if (req.method === "POST" && path === "/api/tasks/" + taskId + "/recover") {
        return send({...receipt(),status:"queued",outcome:{phase:"fetching",regenerate:"blocked"},resultJson:""});
    }
    if (req.method === "GET" && path === "/api/tasks/" + taskId) {
        await barrier;
        return send(receipt(fail));
    }
    if (path === "/api/task-batches/board/changes") {
        await barrier;
        return send({ batch: { id: "board", projectId: canvas, sourceNodeId: "script", revision: 2, state: "running", concurrency: 2 },
            links: [{ taskId, nodeId: "group", targetId: ids[0], updatedAt: now }], total: 1, more: false, tasks: [receipt(fail)] });
    }
    if (path === "/api/ops/canvas.document.commit") {
        const body = await req.json();
        persisted = { ...body.params.document, id: canvas, revision: (persisted?.revision ?? 0) + 1 };
        return send({ op: "canvas.document.commit", opId: body.opId, result: { id: canvas, revision: persisted.revision }, revision: persisted.revision });
    }
    if (path === "/api/ops/canvas.task.bind") {
        const { params, opId } = await req.json();
        const { nodeId, outputIndex = 0 } = params;
        bindings.push([nodeId, outputIndex]);
        if (!persisted || params.taskId !== taskId || ids[outputIndex] !== nodeId) return Response.json({code:409, msg:"错误回填目标"}, {status:409});
        const media = image(outputIndex);
        persisted = { ...persisted, revision: persisted.revision + 1, nodes: persisted.nodes.map(node => node.id !== nodeId ? node : {
            ...node, metadata: { ...node.metadata, ...media, taskId, taskStatus:"succeeded", generationEffectKeys: [opId], errorDetails: undefined },
        }) };
        return send({ op: "canvas.task.bind", opId, revision: persisted.revision, result: {
            applied:true, bindingStatus:"bound", canvasId: canvas, nodeId, taskId, outputIndex,
            mediaType:"image", storageKey:media.storageKey, revision:persisted.revision, canvas:persisted,
        } });
    }
    if (path === "/api/canvas-projects/" + canvas) {
        if (req.method === "PUT") persisted = { ...(await req.json()).project, revision: (persisted?.revision ?? 0) + 1 };
        return send({ project: persisted });
    }
    return send([]);

}

before(async () => {
    const executablePath = [process.env.CHROME_PATH, "C:/Program Files/Google/Chrome/Application/chrome.exe",  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"]
        .find((p) => Boolean(p && existsSync(p)));
    browser = await chromium.launch({ executablePath, headless:true, args: ["--disable-background-networking"] });

});
beforeEach(async () => {
    await page?.close();
    requests = []; bindings = []; persisted = undefined; barrier = undefined; fail = false;
    page = await browser.newPage();
    page.on("pageerror", error => console.error("canvas harness",error.message));
    page.on("requestfailed", request => console.error("failed request",new URL(request.url()).pathname,request.failure()?.errorText));
    await page.route("**/*", async route => {
        const req = route.request();
        if (new URL(req.url()).origin !== origin) return route.abort();
        const response = await respond(new Request(req.url(), { method: req.method(), body: req.postDataBuffer() || undefined }));
        await route.fulfill({ status:response.status, headers:Object.fromEntries(response.headers), body:Buffer.from(await response.arrayBuffer()) });
    });
    await page.goto(origin, { waitUntil:"domcontentloaded", timeout:8000 });
    await page.waitForFunction(() => Boolean(window.candidateHarness), undefined, { timeout:8000 });
});
after(async () => { await browser?.close(); });
async function load(input) {
    await page.evaluate(items => window.candidateHarness.remoteLoad(items), input);
}
async function state() {
    const result = await page.evaluate(() => window.candidateHarness.snapshot().nodes);
    return Object.fromEntries(result.map(node => [node.id, node.metadata]));
}
async function waitFor(condition) {
    for (let i = 0; i < 100; i++) {
        if (condition(await state())) return;
        await sleep(40);
    }
    throw new Error(JSON.stringify({ meta: await state(), bindings, requests }));
}

function checkReceipt(expected,batch=true) {
    assert.deepEqual(bindings, expected);
    assert.equal(requests.filter(p => p === (batch ? "POST /api/task-batches/board/changes" : "GET /api/tasks/" + taskId)).length,1);
    assert.deepEqual(requests.filter(path => path === "POST /api/tasks" || path === "POST /api/task-batches/board" || /\/(retry|recover|query-provider)$/.test(path)),[]);
}
test("one persisted generation fills every output once and projects the first result onto its group", async () => {
    await load(nodes());
    await waitFor(meta => meta.group?.status === "success" && ids.every((id,i) => meta[id]?.storageKey === image(i).storageKey));
    const meta = await state();
    assert.equal(meta.group?.primaryImageId,ids[0]);
    assert.equal(meta.group?.storageKey,image(0).storageKey);
    checkReceipt(ids.map((id,i) => [id,i]));
});

test("a missing HTTP receipt resumes by operation without replacing an existing manual selection", async () => {
    const restored = nodes(true,false);
    for (const index of [0,2]) Object.assign(restored[index].metadata, image(1), { taskId, taskStatus:"succeeded", generationSubmissionState:"accepted" });
    Object.assign(restored[0].metadata, { primaryImageId:"middle" });
    await load(restored);
    await waitFor(meta => meta.left?.storageKey === image(0).storageKey && meta.right?.storageKey === image(2).storageKey);
    const meta = await state();
    assert.equal(meta.group?.primaryImageId,"middle");
    assert.equal(meta.group?.storageKey,image(1).storageKey);
    checkReceipt([["left",0],["right",2]]);
});

test("late candidates reuse a single original task read and ignore a superseded generation", async () => {
    let release;
    barrier = new Promise(resolve => {release=resolve;});
    const restored = nodes(false);
    try {
        await load(restored.slice(0,2));
        await waitFor(() => requests.includes("GET /api/tasks/" + taskId));
        await load(restored.slice(2));
        await page.evaluate(() => window.candidateHarness.regenerate("middle"));
    } finally { release(); }
    await waitFor(meta => meta.left?.storageKey === image(0).storageKey && meta.right?.storageKey === image(2).storageKey);
    assert.equal((await state()).middle?.storageKey, undefined);
    checkReceipt([["left",0],["right",2]],false);
});

test("all placeholders see the failed receipt and retain its billing decision", async () => {
    fail=true;
    await load(nodes());
    await waitFor(meta => ids.every(id => meta[id]?.status === "error") && meta.group?.batchFailedCount === 3);
    const meta = await state();
    for (const id of ids) assert.equal(meta[id]?.taskOutcome?.regenerate,"confirm");
    checkReceipt([]);
});

test("a paused unrelated batch does not hold up projection or hide the restored receipt", async () => {
    const group = nodes(true, false);
    group.push({ ...group[1], id: "pending", metadata: {
        taskBatchId: "paused", taskClientOperationId: "held-op", taskId: "held-task", status: "loading", taskStatus: "queued",
    } });
    await load(group);
    await waitFor(meta => meta.group?.status === "success" && meta.right?.storageKey === image(2).storageKey);
    const meta = await state();
    assert.equal(meta.group.taskId, taskId);
    assert.equal(meta.group.generationSubmissionState, "accepted");
    assert.equal(meta.pending.status, "loading");
    checkReceipt(ids.map((id,i) => [id,i]));
});

test("a changed output slot cannot borrow a sibling image", async () => {
    const group = nodes();
    group[2].metadata.taskOutputIndex = 0;
    await load(group);
    await waitFor(meta => meta.group?.status === "success" && meta.right?.storageKey === image(2).storageKey && meta.middle.status === "error");
    const meta = await state();
    assert.equal(meta.middle.storageKey, undefined);
    assert.equal(meta.group.batchFailedCount, 1);
    checkReceipt([["left",0],["right",2]]);
});
test("manual retrieval accepts one queued recovery and fills only still-empty candidates", async () => {
    const group = nodes();
    for (const node of group) Object.assign(node.metadata, {status:"error",taskStatus:"failed",taskOutcome:{phase:"retrievable",regenerate:"blocked",reason:"delivery_pending"}});
    for (const i of [0,2]) Object.assign(group[i].metadata,image(1),{taskStatus:"succeeded"});
    Object.assign(group[0].metadata,{primaryImageId:"middle"});
    await page.evaluate(items=>window.candidateHarness.refreshMerge(items),group);
    await waitFor(meta=>meta.middle?.status==="success" && meta.right?.status==="error");
    await page.evaluate(task=>window.candidateHarness.retrieve(task),receipt(true));
    await waitFor(meta=>meta.left?.storageKey===image(0).storageKey && meta.right?.storageKey===image(2).storageKey);
    assert.equal((await state()).group.primaryImageId,"middle");
    assert.deepEqual(bindings,[["left",0],["right",2]]);
    assert.equal(requests.filter(p=>p==="POST /api/task-batches/board/changes").length,1);
    assert.deepEqual(requests.filter(p=>p.startsWith("POST /api/tasks")),["POST /api/tasks/"+taskId+"/recover"]);
});
