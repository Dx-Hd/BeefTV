import { after, before, test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { createServer } from "vite";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
let vite, browser, origin, scratch;
before(async () => {
    scratch = await mkdtemp(path.join(tmpdir(), "beeftv-editing-"));
    const video = await readFile(path.resolve(root, "../assets/readme/beeftv-agent-drama-shot-6-web.mp4"));
    vite = await createServer({
        root,
        configFile: false,
        envDir: scratch,
        cacheDir: path.join(scratch, "vite"),
        logLevel: "error",
        resolve: { alias: { "@": path.join(root, "src") } },
        define: { __APP_VERSION__: '"test"', __BEEFTV_HEAVY_MEDIA_ENABLED__: "false" },
        server: { host: "127.0.0.1", port: 0, watch: null, fs: { allow: [root, scratch] } },
        plugins: [
            {
                name: "test-pages",
                configureServer(server) {
                    server.middlewares.use((req, res, next) => {
                        const page = req.url.split("?")[0];
                        if (page === "/long-fixture.mp4") {
                            const range = /^bytes=(\d+)-(\d*)$/.exec(req.headers.range || "");
                            const start = range ? Number(range[1]) : 0,
                                end = range?.[2] ? Math.min(video.length - 1, Number(range[2])) : video.length - 1;
                            res.setHeader("Content-Type", "video/mp4");
                            res.setHeader("Accept-Ranges", "bytes");
                            if (range) {
                                res.statusCode = 206;
                                res.setHeader("Content-Range", `bytes ${start}-${end}/${video.length}`);
                            }
                            res.end(video.subarray(start, end + 1));
                            return;
                        }
                        if (!["/settings-test", "/tasks", "/team-test", "/compare-test", "/edit-test"].includes(page)) return next();
                        res.setHeader("Content-Type", "text/html; charset=utf-8");
                        res.end('<!doctype html><html><head><meta charset="utf-8"></head><body><div id="root"></div><script type="module" src="/test/fixtures/production-editing-harness.tsx"></script></body></html>');
                    });
                },
            },
        ],
    });
    await vite.listen();
    origin = "http://127.0.0.1:" + vite.httpServer.address().port;
    browser = await chromium.launch({ headless: true, args: ["--autoplay-policy=no-user-gesture-required"] });
});
after(async () => {
    await browser?.close();
    await vite?.close();
    if (scratch) await rm(scratch, { recursive: true, force: true });
});

async function openPage(t, api) {
    const page = await browser.newPage({ viewport: { width: 1560, height: 1000 } });
    t.after(() => page.close());
    page.setDefaultTimeout(15000);
    page.on("pageerror", (error) => console.error("页面错误", error.message));
    page.on("console", (msg) => {
        if (msg.type() === "error") console.error("浏览器", msg.text().slice(0, 240));
    });
    page.on("response", (response) => {
        if (response.status() >= 400 && !response.url().includes("/api/")) console.error(response.status(), new URL(response.url()).pathname.slice(-130));
    });
    await page.route(
        (url) => url.pathname.startsWith("/api/"),
        async (route) => {
            const pathname = new URL(route.request().url()).pathname;
            const reply = (data, status = 200) => route.fulfill({ status, json: { code: status === 200 ? 0 : status, msg: status === 200 ? "ok" : "测试读取失败", data } });
            await api(pathname, route, reply);
        },
    );
    return page;
}

test("模型测试收据打开指定任务，刷新仍显示该次原图及失败原因", async (t) => {
    let failed = false;
    const page = await openPage(t, async (name, route, reply) => {
        if (name === "/api/resources/result-image/file") return route.fulfill({ contentType: "image/png", body: Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=", "base64") });
        if (name === "/api/tasks/model-result")
            return reply({
                id: "model-result",
                type: "canvas_image",
                status: failed ? "failed" : "succeeded",
                prompt: "指定测试图",
                createdAt: "2026-01-10T10:00:00Z",
                progress: 100,
                ...(failed ? { error: "测试素材读取失败", stage: "failed" } : { outputs: [{ outputIndex: 0, mediaType: "image", resourceId: "result-image" }] }),
            });
        return reply([]);
    });
    await page.goto(origin + "/settings-test");
    await page.getByRole("link", { name: "查看本次任务" }).click();
    await page.waitForURL("**/tasks?taskId=model-result");
    await page.waitForFunction(() => document.querySelector('img[alt="生成结果 1"]')?.naturalWidth === 1);
    await page.reload();
    await page.waitForFunction(() => document.querySelector('img[alt="生成结果 1"]')?.naturalWidth === 1);
    failed = true;
    await page.reload();
    await page.getByText("测试素材读取失败", { exact: false }).first().waitFor();
    await page.goto(origin + "/settings-test?draft=1");
    await page.getByRole("link", { name: "查看本次任务" }).click();
    const preview = page.getByRole("dialog", { name: "本次模型测试" });
    await preview.getByText("测试素材读取失败").waitFor();
    assert.match(page.url(), /settings-test\?draft=1$/);
    await preview.getByRole("button", { name: "返回模型配置" }).click();
    await page.getByRole("link", { name: "查看本次任务" }).waitFor();
});

test("团队积分等待和素材失败时画布可用，仅重试失败区域", async (t) => {
    const hits = new Map();
    let release;
    const pending = new Promise((r) => {
        release = r;
    });
    t.after(release);
    const page = await openPage(t, async (name, route, reply) => {
        hits.set(name, (hits.get(name) || 0) + 1);
        if (name === "/api/team/account/me") return reply(null, 401);
        if (name === "/api/team/login") return reply({ session: "test-token", member: { id: "me", teamId: "group", role: "editor", active: true, displayName: "测试编辑" } });
        if (name === "/api/team/points") {
            await pending;
            return reply({ account: { balance: 12 }, events: [] });
        }
        if (name === "/api/team/assets") return hits.get(name) === 1 ? reply(null, 503) : reply([{ id: "asset", kind: "text", title: "重试读取的素材", data: { content: "内容" } }]);
        if (name === "/api/team/projects") return reply([{ id: "project", name: "排期项目", revision: 1, status: "active" }]);
        if (name === "/api/team/canvases") return reply([{ id: "canvas", title: "测试画布", revision: 1, nodes: [], projectId: "project" }]);
        return reply([]);
    });
    await page.goto(origin + "/team-test");
    await page.getByRole("button", { name: "按团队编号登录" }).click();
    await page.getByLabel("团队编号").fill("group");
    await page.getByLabel("成员账号").fill("editor");
    await page.getByLabel("密码").fill("fixture-only");
    await page.getByRole("button", { name: /^登\s*录$/ }).click();
    const open = page.getByRole("button", { name: "打开", exact: true });
    await open.waitFor();
    assert.equal(await open.isEnabled(), true);
    const before = hits.get("/api/team/canvases");
    await page.getByRole("button", { name: "重试" }).click();
    await page.getByText("重试读取的素材").waitFor();
    assert.equal(hits.get("/api/team/canvases"), before);
    assert.equal(hits.get("/api/team/assets"), 2);
    release();
    await open.click();
    await page.frameLocator("iframe").owner().waitFor();
});

test("视频比较同步定位、播放和暂停，并在较短版本末尾停止", async (t) => {
    const page = await openPage(t, (_name, _route, reply) => reply([]));
    await page.goto(origin + "/compare-test");
    const slider = page.getByRole("slider", { name: "同步播放位置" });
    await page.waitForFunction(() => Array.from(document.querySelectorAll("video")).length === 2 && Array.from(document.querySelectorAll("video")).every((v) => v.readyState >= 3));
    await slider.fill("3");
    await page.waitForFunction(() => Array.from(document.querySelectorAll("video")).every((v) => Math.abs(v.currentTime - 3) < 0.06));
    await page.getByRole("button", { name: "同步播放" }).click();
    await page.waitForFunction(() => Array.from(document.querySelectorAll("video")).every((v) => !v.paused && v.currentTime > 3.2));
    await page.getByRole("button", { name: "同步暂停" }).click();
    assert.ok(await page.locator("video").evaluateAll((vs) => vs.every((v) => v.paused) && Math.abs(vs[0].currentTime - vs[1].currentTime) < 0.15));
    await slider.fill("6.84");
    await page.getByRole("button", { name: "同步播放" }).click();
    await page.getByText("已到两版共同播放区间的末尾").waitFor();
    await page.getByRole("button", { name: "设为主版本" }).last().click();
    assert.ok(await page.getByRole("button", { name: "当前主版本" }).isDisabled());
});

test("图片与配音混选后可预览、调时长、保存并重开", async (t) => {
    const page = await openPage(t, (_name, _route, reply) => reply([]));
    await page.goto(origin + "/edit-test");
    let picker = page.getByRole("button", { name: "素材库", exact: true });
    await page.getByRole("dialog").waitFor();
    if (!(await picker.count()) || !(await picker.first().isVisible())) {
        await page.getByRole("button", { name: "更多" }).click();
        picker = page.getByText("素材库", { exact: true });
    }
    await picker.first().click();
    await page.getByRole("button", { name: "插入两张分镜图和一条配音" }).click();
    await page.getByRole("img", { name: "分镜甲" }).waitFor();
    await page.locator("[data-timeline-clip-id]").filter({ hasText: "分镜甲" }).first().click();
    const duration = page.getByRole("spinbutton", { name: "片段时长（毫秒）" });
    await duration.fill("5000");
    await duration.press("Enter");
    await page.getByRole("button", { name: /^保\s*存$/ }).click();
    await page.waitForFunction(() => !!sessionStorage.getItem("fixture-timeline"));
    const saved = await page.evaluate(() => JSON.parse(sessionStorage.getItem("fixture-timeline")));
    assert.deepEqual(
        saved.clips.map((c) => [c.kind, c.title, c.startMs, c.durationMs]),
        [
            ["image", "分镜甲", 0, 5000],
            ["image", "分镜乙", 5000, 4000],
            ["audio", "配音", 0, 2000],
        ],
    );
    await page.reload();
    await page.getByRole("img", { name: "分镜甲" }).waitFor();
    assert.equal(await page.getByRole("button", { name: "导出成片" }).isEnabled(), true);
});
