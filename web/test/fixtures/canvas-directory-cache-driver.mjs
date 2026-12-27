import { before, after, test } from "node:test";
import { strict as assert } from "node:assert";
import { chromium } from "playwright";

const url = new URL(process.env.BEEFTV_CACHE_FIXTURE_URL);
let browser;
before(async () => { browser = await chromium.launch({ headless: true, executablePath: process.env.CHROME_PATH || undefined }); });
after(async () => { await browser?.close(); });

async function openPage(context, scope = "account-a") {
    const page = await context.newPage();
    page.setDefaultTimeout(8000);
    page.on("pageerror", (err) => console.error("browser:", err.message));
    await page.route("**/*", (route) => new URL(route.request().url()).origin === url.origin ? route.continue() : route.abort());
    await page.addInitScript(() => {
        window.io = [];
        for (const name of ["get", "put", "delete"]) {
            const original = IDBObjectStore.prototype[name];
            IDBObjectStore.prototype[name] = function (...args) {
                const key = args[name === "put" ? 1 : 0];
                if (this.name === "app_state") window.io.push({ name, key });
                const result = original.apply(this, args);
                if (name === "put" && String(key).includes("canvas_store:user:") && sessionStorage.getItem("abort-write")) {
                    this.transaction.abort();
                }
                return result;
            };
        }
    });
    await page.goto(url + "?scope=" + scope);
    await ready(page);
    return page;
}
async function ready(page) { await page.waitForFunction(() => window.fixture); }
async function reload(page) { await page.reload(); await ready(page); }

test("旧缓存原子迁移，真实 IndexedDB 恢复单张，编辑不访问其余正文", async () => {
    const context = await browser.newContext();
    try {
        const page = await openPage(context);
        await page.evaluate(() => window.fixture.seed());
        await reload(page);
        const migrated = await page.evaluate(async () => ({
            header: JSON.parse(await window.fixture.raw()), list: window.fixture.list(), other: await window.fixture.other(),
            removed: await window.fixture.read("removed"),
        }));
        assert.equal(migrated.header.layout, "canvas-parts-v1");
        assert.equal(migrated.header.state, undefined);
        assert.equal(migrated.list.length, 50);
        assert.equal(migrated.other, "asset/history/drafts");
        assert.equal(migrated.removed.tombstones.projects.removed, 11);
        await reload(page);
        assert.deepEqual(await page.evaluate(() => window.fixture.current()), []);
        assert.equal(await page.evaluate(() => window.io.filter((r) => String(r.key).includes("canvas_store:body:")).length), 0);
        const loaded = await page.evaluate(() => window.fixture.open("c2"));
        assert.equal(loaded.nodes[0].metadata.taskId, "task-9");
        assert.deepEqual(loaded.nodes[0].metadata.generationEffectKeys, ["proof"]);
        assert.equal(loaded.chatSessions[0].messages[0].content, "原始对话");
        assert.deepEqual(await page.evaluate(() => window.fixture.current()), ["c2"]);
        await page.evaluate(async () => {
            window.io.length = 0;
            await window.fixture.edit("c2", "本地改名");
        });
        const io = await page.evaluate(() => window.io.filter((r) => String(r.key).includes("canvas_store:body:")));
        assert.equal(io.filter((r) => r.name === "put").length, 1);
        assert.ok(io.every((r) => r.key.includes(":body:c2:")));
        await reload(page);
        assert.equal(await page.evaluate(async () => (await window.fixture.open("c2")).title), "本地改名");
        assert.equal(await page.evaluate(async () => (await window.fixture.read("c2")).tombstones.nodes.c2.old), 9);
        const other = await openPage(context, "account-b");
        assert.deepEqual(await other.evaluate(() => window.fixture.list()), []);
        assert.equal(await other.evaluate(() => window.fixture.open("c2")), null);
    } finally { await context.close(); }
});

test("原生写入中止完整保留旧大键，下一次载入可重新迁移", async () => {
    const context = await browser.newContext();
    try {
        const page = await openPage(context);
        await page.evaluate(async () => { await window.fixture.seed(); sessionStorage.setItem("abort-write", "true"); });
        const before = await page.evaluate(() => window.fixture.raw());
        await reload(page);
        assert.equal(await page.evaluate(() => window.fixture.raw()), before);
        assert.equal(await page.evaluate(async () => (await window.fixture.open("c5")).title), "画布c5");
        await page.evaluate(() => sessionStorage.removeItem("abort-write"));
        await reload(page);
        assert.equal(await page.evaluate(async () => JSON.parse(await window.fixture.raw()).layout), "canvas-parts-v1");
    } finally { await context.close(); }
});

test("跨标签页保留独立字段编辑和删除墓碑，失联旧分支不能复活已删画布", async () => {
    const context = await browser.newContext();
    try {
        const a = await openPage(context);
        await a.evaluate(() => window.fixture.seed());
        await reload(a);
        const b = await openPage(context);
        await Promise.all([a, b].map((p) => p.evaluate(() => window.fixture.open("c2"))));
        await Promise.all([
            a.evaluate(() => window.fixture.edit("c2", "标签 A")),
            b.evaluate(() => window.fixture.edit("c2", "", "标签 B")),
        ]);
        const latest = await a.evaluate(async () => (await window.fixture.read("c2")).state.projects[0]);
        assert.equal(latest.title, "标签 A");
        assert.equal(latest.nodes[0].title, "标签 B");
        await b.evaluate(() => window.fixture.edit("c2", "", "标签 B 二次修改"));
        assert.equal(await b.evaluate(async () => (await window.fixture.read("c2")).state.projects[0].title), "标签 A");
        await a.evaluate(() => window.fixture.remove("c2"));
        await b.evaluate(() => window.fixture.edit("c2", "旧分支"));
        const deleted = await a.evaluate(() => window.fixture.read("c2"));
        assert.equal(deleted.state.projects.length, 0);
        assert.ok(deleted.tombstones.projects.c2 >= 14);
    } finally { await context.close(); }
});

test("复制已关联项目的两张画布时副本保留分组，不再并回原项目", async () => {
    const context = await browser.newContext();
    try {
        const page = await openPage(context);
        await page.evaluate(() => {
            Object.assign(window.fixture.state, {online: true, linked: true});
            return window.fixture.render();
        });
        await page.getByRole("button", { name: "外部关联项目 画布操作" }).click();
        await page.getByText("创建副本", { exact: true }).click();
        await page.waitForFunction(() => window.fixture.state.copies.length >= 2);
        const copies = await page.evaluate(() => window.fixture.state.copies);
        assert.equal(copies.length, 2);
        assert.deepEqual(copies.map(c => c.source).sort(), ["root", "second"]);
        assert.equal(copies[0].title, "外部关联项目 副本");
        assert.ok(copies.every(c => !c.projectId && c.workspaceProjectId === copies[0].id));
        assert.ok(copies.every(c => !["root", "second", "domain"].includes(c.id)));
        assert.notEqual(copies[0].id, copies[1].id);
    } finally { await context.close(); }
});

test("复制第二张失败时保留已完成的画布并说明进度，重复点击不会多建项目", async () => {
    const context = await browser.newContext();
    try {
        const page = await openPage(context);
        await page.evaluate(() => {
            Object.assign(window.fixture.state, {online:true, linked:true, error:"second"});
            return window.fixture.render();
        });
        await page.getByRole("button", { name: "外部关联项目 画布操作" }).click();
        await page.getByText("创建副本", { exact:true }).evaluate((button) => { button.click(); button.click(); });
        await page.getByRole("alert").filter({ hasText: /项目复制未完成，已保留 1 张画布/ }).waitFor();
        assert.equal(await page.evaluate(() => window.fixture.state.copies.length), 1);
        assert.equal(await page.getByText(/项目副本已创建/).count(), 0);
    } finally { await context.close(); }
});

test("旧版画布确认删除发送所见版本，遇到冲突保留原稿和本地缓存", async () => {
    const context = await browser.newContext();
    try {
        const page = await openPage(context);
        await page.evaluate(() => window.fixture.seed("server"));
        await reload(page); // 完成旧缓存的首次迁移后再模拟只打开一张的页面。
        await reload(page);
        await page.evaluate(() => window.fixture.open("c0"));
        assert.deepEqual(await page.evaluate(() => window.fixture.current()), ["c0"]);
        await assert.rejects(() => page.evaluate(() => window.fixture.deleteConfirmed(["c0"])), /画布已有新版本/);
        assert.deepEqual(await page.evaluate(() => window.fixture.state.calls.map((s) => JSON.parse(s))),
            [{ path: "/canvas-projects/c0", expectedRevision: 1 }]);
        assert.deepEqual(await page.evaluate(() => window.fixture.current()), ["c0"]);
        await reload(page);
        assert.equal(await page.evaluate(async () => (await window.fixture.open("c0")).title), "画布c0");
    } finally { await context.close(); }
});

test("仅缓存已编辑的第一张，离线不冒充整组，单张和纯本地项目仍可导出", async () => {
    const context = await browser.newContext();
    try {
        const page = await openPage(context);
        await page.evaluate(() => window.fixture.seed("incomplete"));
        await reload(page);
        await page.evaluate(async () => {
            await window.fixture.open("c0");
            await window.fixture.edit("c0", "已编辑的服务器项目");
            await window.fixture.manifest(true);
        });
        await reload(page);
        await assert.rejects(() => page.evaluate(() => window.fixture.exportIds("c0")), /无法核对整个项目/);
        assert.deepEqual(await page.evaluate(() => window.fixture.exportIds("c0", true)), ["c0"]);
        await page.evaluate(() => window.fixture.manifest());
        await assert.rejects(() => page.evaluate(() => window.fixture.exportIds("c0")), /1 张画布未缓存/);
        const local = await openPage(context, "local");
        await local.evaluate(() => window.fixture.seed("local"));
        await reload(local);
        assert.deepEqual(await local.evaluate(() => window.fixture.exportIds("c0")), ["c0", "c1"]);
    } finally { await context.close(); }
});

test("完整成员清单允许离线整组导出，拒绝将越权、缺页和重复页当成离线", async () => {
    const context = await browser.newContext();
    try {
        const page = await openPage(context);
        await page.evaluate(() => window.fixture.seed("server"));
        await reload(page);
        await page.evaluate(() => window.fixture.manifest());
        await reload(page);
        assert.deepEqual(await page.evaluate(() => window.fixture.exportIds("c1")), ["c0", "c1"]);
        for (const [error, reason] of [["denied", /无权访问/], ["incomplete", /目录不完整/], ["repeat", /目录已变化/]]) {
            await page.evaluate((error) => Object.assign(window.fixture.state, { online: true, error }), error);
            await assert.rejects(() => page.evaluate(() => window.fixture.exportIds("c0")), reason);
        }
    } finally { await context.close(); }
});

for (const total of [120, 1000]) test(total+" 张画布首屏共享一次摘要请求，组导出完整，打开仅取一个正文", async () => {
    const context = await browser.newContext();
    try {
        const page = await openPage(context);
        const first = await page.evaluate(async (total) => {
            const data = await window.fixture.bootstrap(total);
            return { calls: window.fixture.state.calls, count: data.projects.length, total: data.total, bodies: window.fixture.current() };
        }, total);
        assert.equal(first.total, total);
        assert.equal(first.calls.length, 1);
        assert.equal(first.count, 50);
        assert.deepEqual(first.bodies, []);
        await page.evaluate(() => window.fixture.render());
        await page.getByLabel("打开画布 模拟项目 #0", { exact: true }).first().waitFor();
        assert.equal(await page.evaluate(() => window.fixture.state.calls.length), 1);
        const group = await page.evaluate(() => window.fixture.members());
        assert.equal(new Set(group.ids).size, 101);
        assert.equal(group.first, "root");
        const last = await page.evaluate(async (n) => (await window.fixture.page(1, { query: "#" + (n - 1) })).projects[0].id, total);
        assert.equal(last, "root-" + (total - 1));
        const open = await page.evaluate(async (id) => {
            const items = await Promise.all([window.fixture.open(id), window.fixture.open(id)]);
            return { details: window.fixture.state.calls.filter((key) => key.startsWith("/canvas-projects/")), revisions: items.map((item) => item.revision) };
        }, last);
        assert.deepEqual(open.details, ["/canvas-projects/" + last]);
        assert.deepEqual(open.revisions, [3, 3]);
    } finally { await context.close(); }
});
