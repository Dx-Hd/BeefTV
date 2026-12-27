import { strict as assert } from "node:assert";
import { existsSync } from "node:fs";
import { chromium } from "playwright";

const bytes = [];
for await (const chunk of process.stdin) bytes.push(chunk);
const js = Buffer.concat(bytes);
const executablePath = [process.env.CHROME_PATH, "C:/Program Files/Google/Chrome/Application/chrome.exe", "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe"].find((p) => Boolean(p && existsSync(p)));
const browser = await chromium.launch({ executablePath, headless: true });
const errors = [];
const origin = "http://127.0.0.1:38889";
const context = await browser.newContext();
const requests = [];
let release;
const hold = new Promise((resolve) => { release = resolve; });
await context.route("**/*", async (route) => {
    const url = new URL(route.request().url());
    if (url.origin !== origin) return route.abort();
    if (url.pathname === "/") return route.fulfill({ contentType: "text/html", body: '<script type="module" src="/app.js"></script>' });
    if (url.pathname === "/app.js") return route.fulfill({ contentType: "text/javascript", body: js });
    if (url.pathname === "/api/canvas-projects/same" && route.request().method() === "GET") {
        return route.fulfill({ json: { code: 0, msg: "ok", data: { project: {
            id: "same", revision: 1, title: "服务器版本", nodes: [], connections: [], chatSessions: [],
            createdAt: "2026-01-01", updatedAt: "2026-01-02",
        } } } });
    }
    if (url.pathname.startsWith("/api/") && ["POST", "PATCH"].includes(route.request().method())) {
        const body = route.request().postDataJSON();
        const id = body.params?.canvasId || url.pathname.split("/").at(-1);
        const first = !requests.some((r) => r.id === id);
        requests.push({ id, body });
        if (first && id === "overlap") await hold;
        if (first && id === "receipt") return route.abort("failed");
        const result = { canvasId: id, revision: 2 };
        return route.fulfill({ json: { code: 0, msg: "ok", data: { result, revision: 2, opId: body.opId, replayed: !first } } });
    }
    return route.abort();
});
async function open(scope = "drafts", noLocks = false) {
    const page = await context.newPage();
    page.setDefaultTimeout(8000);
    page.on("pageerror", (err) => { errors.push(err.message); console.error(err.message); });
    await page.addInitScript((noLocks) => {
        if (noLocks) Object.defineProperty(navigator, "locks", { value: undefined });
        window.io = [];
        for (const op of ["get", "put", "delete"]) {
            const original = IDBObjectStore.prototype[op];
            IDBObjectStore.prototype[op] = function (...args) {
                const key = String(args[op === "put" ? 1 : 0]);
                if (this.name === "app_state") window.io.push({ op, key });
                const result = original.apply(this, args);
                if (op === "get" && window.holdDraft && key.includes(":sync-drafts:") && this.transaction.mode === "readonly") {
                    window.holdDraft = false;
                    const tx = this.transaction;
                    const complete = tx.oncomplete;
                    tx.oncomplete = (event) => { window.resumeDraft = () => complete.call(tx, event); };
                }
                if (op === "put" && key.includes(":sync-drafts:") && window.failDraft) this.transaction.abort();
                return result;
            };
        }
    }, noLocks);
    await page.goto(origin + "/?scope=" + scope);
    await page.waitForFunction(() => window.fixture);
    return page;
}
const edit = (page, id, change) => page.evaluate(([id, change]) => window.fixture.edit(id, change), [id, change]);
const read = (page, id) => page.evaluate((id) => window.fixture.read(id), id);
const check = async (name, run) => {
    try {
        await run();
        console.log("ok", name);
    } catch (error) {
        console.error("failed", name, error.message);
        process.exitCode = 1;
    }
};
try {
    const a = await open();
    const ids = ["same", "mixed", "edit-drop", "drop-edit", "removed", "remove", "retry", "op", "op2", "op3", "independent", "overlap", "receipt", "race"];
    await a.evaluate((ids) => window.fixture.seed([...ids, "idle"]), ids);
    const b = await open();
    await Promise.all([a, b].map((p) => p.evaluate((ids) => window.fixture.open(ids), ids)));
    await check("独立提交不能接管另一标签在途请求，即使中间读取了日记", async () => {
        await a.evaluate(() => window.fixture.confirm("overlap", 1));
        await b.evaluate(() => window.fixture.journal("overlap"));
        await edit(a, "overlap", { title: "甲正在提交" });
        await a.evaluate(() => { window.saving = window.fixture.sync("overlap"); });
        try {
            await a.waitForFunction(async () => Boolean((await window.fixture.journal("overlap")).inFlight));
            await edit(b, "overlap", { text: "乙的离线编辑" });
            await b.evaluate(() => window.fixture.journal("overlap"));
            await assert.rejects(b.evaluate(() => window.fixture.sync("overlap")));
        } finally {
            release();
            await a.evaluate(() => window.saving);
            await a.evaluate(() => window.fixture.flush());
        }
        assert.equal(requests.filter((r) => r.id === "overlap").length, 1);
        assert.equal((await read(b, "overlap")).phase, "conflict");
        assert.ok((await read(a, "overlap")).drafts.some((p) => p.nodes[0].title === "乙的离线编辑"));
    });
    await check("丢失回执刷新后原样重放增量，只确认一个版本", async () => {
        const sender = await open();
        await sender.evaluate(() => window.fixture.open(["receipt"]));
        await sender.evaluate(() => window.fixture.confirm("receipt", 1));
        await edit(sender, "receipt", { title: "已发送但无回执" });
        await assert.rejects(sender.evaluate(() => window.fixture.sync("receipt")));
        await sender.reload();
        await sender.waitForFunction(() => window.fixture);
        await sender.evaluate(() => window.fixture.open(["receipt"]));
        await sender.evaluate(() => window.fixture.sync("receipt"));
        await sender.evaluate(() => window.fixture.flush());
        const matching = requests.filter((r) => r.id === "receipt");
        assert.equal(matching.length, 2);
        assert.ok(matching[0].body.delta);
        assert.deepEqual(matching[0].body, matching[1].body);
        const journal = await sender.evaluate(() => window.fixture.journal("receipt"));
        assert.equal(journal.confirmedRevision, 2);
        assert.equal(journal.inFlight, null);
    });
    await check("无 Web Locks 时保存冲突草稿不能覆盖同时新建的手工备份", async () => {
        const [c, d] = await Promise.all([open("drafts", true), open("drafts", true)]);
        await Promise.all([c, d].map((p) => p.evaluate(() => window.fixture.open(["race"]))));
        await edit(c, "race", { title: "甲" });
        await d.evaluate(() => {
            window.holdDraft = true;
            window.commit = window.fixture.edit("race", { title: "乙" });
        });
        await d.waitForFunction(() => window.resumeDraft);
        await c.evaluate(() => window.fixture.backup("race", "手工备份"));
        await d.evaluate(() => { window.resumeDraft(); return window.commit; });
        assert.deepEqual((await read(d, "race")).drafts.map((p) => p.title).sort(), ["甲", "乙", "手工备份"].sort());
    });
    await check("在途操作号不会因旧标签收到较早的回执而丢失", async () => {
        await a.evaluate(() => window.fixture.confirm("op", 1));
        await b.evaluate(() => window.fixture.journal("op"));
        await a.evaluate(() => window.fixture.submit("op", "original"));
        await b.evaluate(() => window.fixture.confirm("op", 2, "different"));
        const inspect = await open();
        const journal = await inspect.evaluate(() => window.fixture.journal("op"));
        assert.equal(journal.confirmedRevision, 2);
        assert.equal(journal.inFlight?.operationId, "original");
    });
    await check("旧标签不能借用他人确认的较新版本签发请求或复活旧回执", async () => {
        await a.evaluate(() => window.fixture.confirm("op2", 1));
        await b.evaluate(() => window.fixture.journal("op2"));
        await a.evaluate(() => window.fixture.confirm("op2", 2));
        await b.evaluate(() => window.fixture.submit("op2", "stale").catch(() => {}));
        const inspect = await open();
        const journal = await inspect.evaluate(() => window.fixture.journal("op2"));
        assert.equal(journal.confirmedRevision, 2);
        assert.equal(journal.inFlight, null);
    });
    await check("无 Web Locks 时并发修改同一提交日记也只有一个操作号", async () => {
        const [c, d] = await Promise.all([open("drafts", true), open("drafts", true)]);
        await c.evaluate(() => window.fixture.confirm("op3", 1));
        await Promise.all([c, d].map((p) => p.evaluate(() => window.fixture.open(["op3"]))));
        await c.evaluate(() => {
            window.fixture.hold();
            window.submission = window.fixture.submit("op3", "late").catch(() => {});
        });
        await c.waitForFunction(() => window.waiting);
        await d.evaluate(() => window.fixture.submit("op3", "first"));
        await c.evaluate(() => { window.release(); return window.submission; });
        const inspect = await open();
        assert.equal((await inspect.evaluate(() => window.fixture.journal("op3"))).inFlight.operationId, "first");
    });
    await check("同版本独立修改正常合并，后续保存不回滚另一标签", async () => {
        await edit(a, "independent", { title: "甲" });
        await edit(b, "independent", { text: "乙" });
        await edit(a, "independent", { title: "甲的新标题" });
        const saved = await read(a, "independent");
        assert.equal(saved.active.title, "甲的新标题");
        assert.equal(saved.active.nodes[0].title, "乙");
        assert.equal(saved.drafts.length, 0);
        assert.notEqual(saved.phase, "conflict");
    });
    await check("同字段冲突显示暂停，原稿、最新编辑与原草稿可读，重复 flush 不重试", async () => {
        await b.evaluate(() => window.fixture.backup("same"));
        await edit(a, "same", { title: "甲" });
        await edit(b, "same", { title: "乙" });
        const saved = await read(b, "same");
        assert.equal(saved.phase, "conflict");
        assert.equal(saved.active.title, "甲");
        assert.equal(saved.live.title, "乙");
        assert.equal(saved.queued, false);
        assert.ok(saved.drafts.some((p) => p.title === "乙"));
        await edit(b, "same", { text: "乙的续写" });
        await b.evaluate(async () => {
            window.io = [];
            for (let i = 0; i < 4; ++i) await window.fixture.flush();
        });
        assert.equal(await b.evaluate(() => window.io.length), 0);
        const inspect = await open();
        const drafts = await inspect.evaluate(() => window.fixture.allDrafts());
        assert.ok(drafts.some((p) => p.title === "原画布"));
        assert.ok(drafts.some((p) => p.title === "乙" && p.nodes[0].title === "乙的续写"));
        assert.equal((await read(inspect, "same")).active.title, "甲");
        assert.deepEqual(await (await open("other")).evaluate(() => window.fixture.allDrafts()), []);
    });
    await check("v1 旧标签不能覆盖 v2 的未提交正文，也不能盗用新版号", async () => {
        await edit(a, "mixed", { revision: 2 });
        await edit(a, "mixed", { text: "新版正文" });
        await edit(b, "mixed", { title: "旧版改名" });
        const saved = await read(b, "mixed");
        assert.equal(saved.active.revision, 2);
        assert.equal(saved.active.nodes[0].title, "新版正文");
        assert.equal(saved.live.revision, 1);
        assert.equal(saved.phase, "conflict");
        assert.ok(saved.drafts.some((p) => p.revision === 1 && p.title === "旧版改名"));
    });
    await check("明确采用服务器版本后可以解除暂停，两份离线稿仍在", async () => {
        await b.evaluate(() => window.fixture.resolve("same"));
        await b.evaluate(() => window.fixture.flush());
        const saved = await read(b, "same");
        assert.equal(saved.active.title, "服务器版本");
        assert.equal(saved.phase, "done");
        assert.ok(saved.drafts.some((p) => p.title === "甲"));
        assert.ok(saved.drafts.some((p) => p.title === "乙" && p.nodes[0].title === "乙的续写"));
    });
    for (const [id, remove] of [["edit-drop", "drop"], ["drop-edit", "drop"], ["removed", "remove"], ["remove", "remove"]]) {
        await check("删除与编辑均可恢复 " + id, async () => {
            const changes = [{ text: "要保留的正文" }, { [remove]: true }];
            if (id === "drop-edit" || id === "removed") changes.reverse();
            await edit(a, id, changes[0]);
            await edit(b, id, changes[1]);
            const saved = await read(b, id);
            assert.equal(saved.phase, "conflict");
            assert.ok(saved.drafts.some((p) => p.nodes[0]?.title === "要保留的正文"));
            if (remove === "remove") {
                assert.equal(saved.active, undefined);
                assert.ok(saved.dead);
            } else {
                assert.ok(saved.drafts.some((p) => p.nodes.length === 0));
            }
        });
    }
    await check("草稿写入失败整批回滚，显式重试一次成功，不读写其他正文", async () => {
        await edit(a, "retry", { title: "甲" });
        await b.evaluate(() => { window.failDraft = true; });
        await assert.rejects(edit(b, "retry", { title: "乙" }));
        const interrupted = await read(b, "retry");
        assert.equal(interrupted.active.title, "甲");
        assert.equal(interrupted.phase, "conflict");
        assert.match(interrupted.message, /失败/);
        assert.equal(interrupted.queued, true);
        assert.deepEqual(interrupted.drafts, []);
        await b.evaluate(() => { window.failDraft = false; return window.fixture.flush(); });
        const saved = await read(b, "retry");
        assert.equal(saved.queued, false);
        assert.equal(saved.phase, "conflict");
        assert.ok(saved.drafts.some((p) => p.title === "乙"));
        assert.equal(await b.evaluate(() => window.io.some(({ key }) => key.includes("canvas_store:body:idle"))), false);
    });
    assert.deepEqual(errors, []);
} finally {
    await browser.close();
}
