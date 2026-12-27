import { before, after, test } from "node:test";
import { strict as assert } from "node:assert";
import { chromium } from "playwright";

const url = new URL(process.env.BEEFTV_MEDIA_FIXTURE_URL);
let browser;
before(async () => { browser = await chromium.launch({ headless: true, executablePath: process.env.CHROME_PATH || undefined }); });
after(async () => { await browser?.close(); });

async function openPage(t) {
    const page = await browser.newPage();
    t.after(() => page.close());
    page.setDefaultTimeout(8000);
    page.on("pageerror", (err) => console.error("browser:", err.message));
    await page.route("**/*", (route) => new URL(route.request().url()).origin === url.origin ? route.continue() : route.abort());
    await page.goto(url.href);
    await page.waitForFunction(() => window.media);
    return page;
}
async function stats() { return (await fetch(new URL("/stats", url))).json(); }

test("项目卡视频封面不可读时转向下一候选，空项目只显示图标", async (t) => {
    const page = await openPage(t);
    await page.evaluate(() => window.media.project());
    await page.waitForFunction(() => document.querySelector(".gallery img")?.naturalWidth === 192);
    const items = await stats();
    assert.deepEqual(items.map(x => x.operation), ["thumbnail","thumbnail"]);
    assert.deepEqual(items.map(x => x.id), ["video-denied","video-poster"]);
    assert.equal(await page.locator(".gallery video").count(), 0);
    assert.equal(await page.locator(".canvas-project-empty svg").count(), 1);
    assert.equal(await page.locator(".canvas-project-empty").textContent(), "");
});

test("50 个素材，卡片只取缩略图，打开大图后读取原件", async (t) => {
    const page = await openPage(t);
    await page.evaluate(() => window.media.gallery());
    await page.waitForFunction(() => {
        const images = [...document.querySelectorAll(".gallery img")];
        return images.length === 50 && images.every((image) => image.naturalWidth === 192);
    });
    const list = await stats();
    console.log("50 cards", { bytes: list.reduce((n, r) => n + r.bytes, 0), file: list.filter((r) => r.operation === "file").length,
        thumbnail: list.filter((r) => r.operation === "thumbnail").length, total: list.length });
    assert.equal(list.filter((r) => r.operation === "file").length, 0);
    assert.equal(list.length, 50);
    assert.ok(list.every((r) => r.search === "?v=v1" && r.authorized && r.operation === "thumbnail"));
    await page.evaluate(() => window.media.image("image-0"));
    await page.waitForFunction(() => document.querySelector("img")?.naturalWidth === 1280);
    assert.deepEqual((await stats()).filter((r) => r.operation === "file").map((r) => r.id), ["image-0"]);
});

test("更换素材版本重新取图，缩略图 503 不取原件", async (t) => {
    const page = await openPage(t);
    for (const version of ["v1", "v2", "unavailable"]) {
        const response = page.waitForResponse((resp) => resp.url().endsWith("/video-1/thumbnail?v=" + version));
        await page.evaluate((v) => window.media.gallery(2, v), version);
        await response;
        if (version === "unavailable") await page.locator("[data-missing='1']").waitFor();
        else await page.waitForFunction(() => document.querySelectorAll("img").length === 2);
    }
    const list = await stats();
    assert.deepEqual(list.filter((r) => r.id === "video-1").map((r) => r.search), ["?v=v1", "?v=v2", "?v=unavailable"]);
    assert.ok(list.every((r) => r.operation === "thumbnail"));
});

test("缩放概览仅读取当前版本图片和视频的小图", async (t) => {
    const page = await openPage(t);
    for (const id of ["image-lod", "video-lod"]) {
        for (const version of ["v1", "v1", "v2"]) {
            const width = await page.evaluate(([id, v]) => window.media.lod(id, v), [id, version]);
            assert.ok(width > 0 && width <= 256);
        }
    }
    const requests = await stats();
    assert.ok(requests.every((r) => r.operation === "thumbnail"));
    assert.deepEqual(requests.map((r) => r.search), ["?v=v1", "?v=v2", "?v=v1", "?v=v2"]);
});

test("画布拖动不更新素材版本，精细查看才读取全分辨率图", async (t) => {
    const page = await openPage(t);
    await page.evaluate(() => window.media.node("image-main", false, 10, 1));
    await page.waitForFunction(() => document.querySelector("img")?.naturalWidth === 192);
    await page.evaluate(() => window.media.node("image-main", false, 50, 1));
    await page.waitForTimeout(150);
    assert.deepEqual((await stats()).map((r) => r.operation), ["thumbnail"]);
    await page.evaluate(() => window.media.node("image-main", false, 50, 4));
    await page.waitForFunction(() => document.querySelector("img")?.naturalWidth === 1280);
    assert.deepEqual((await stats()).map((r) => r.operation), ["thumbnail", "file"]);
});

test("已缓存的透明图片本地分级，DPR 升高时切换到原图且不联网", async (t) => {
    const page = await openPage(t);
    const result = await page.evaluate(() => window.checkImagePreviews());
    assert.equal(result.uniqueUrls, 1);
    assert.equal(result.oneTierDraws, 1);
    assert.equal(result.allDraws, 2);
    assert.deepEqual(result.small, [128, 85]);
    assert.deepEqual(result.large, [1024, 683]);
    assert.deepEqual(result.full, [1200, 800]);
    assert.deepEqual(result.transparent, [0, 0, 0, 0]);
    assert.ok(result.originalUnchanged && result.animatedUnchanged);
    await page.evaluate(() => window.mountDprImage());
    await page.waitForFunction(() => document.querySelector("#preview-dpr img")?.naturalWidth === 1024);
    const session = await page.context().newCDPSession(page);
    await session.send("Emulation.setDeviceMetricsOverride", {width:800, height:600, deviceScaleFactor:2, mobile:false});
    await page.waitForFunction(() => document.querySelector("#preview-dpr img")?.naturalWidth === 1200);
    assert.deepEqual(await stats(), []);
});

test("切换版本后旧响应不覆盖当前封面", async (t) => {
    const page = await openPage(t);
    const start = page.waitForRequest((r) => r.url().endsWith("?v=slow"));
    await page.evaluate(() => window.media.gallery(1, "slow"));
    await start;
    await page.evaluate(() => window.media.gallery(1, "v2"));
    await page.waitForFunction(() => document.querySelector("img")?.naturalWidth === 192);
    const src = await page.locator("img").getAttribute("src");
    await page.waitForTimeout(750);
    assert.equal(await page.locator("img").getAttribute("src"), src);
    assert.deepEqual((await stats()).map((r) => r.search), ["?v=slow", "?v=v2"]);
});

test("团队项目和画布的直连图片在滚动到卡片后才加载", async (t) => {
    const page = await openPage(t);
    const direct = "https://example.invalid/cover.png";
    let requests = 0;
    await page.route(direct, (route) => {
        requests++;
        return route.fulfill({ contentType: "image/svg+xml", body: '<svg xmlns="http://www.w3.org/2000/svg" width="320" height="240"/>' });
    });
    await page.evaluate(() => window.media.directCovers());
    await page.locator("#direct-covers").waitFor({ state: "attached" });
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
    assert.equal(requests, 0);
    await page.locator("#direct-covers").scrollIntoViewIfNeeded();
    await page.waitForFunction(() => [...document.querySelectorAll("#direct-covers img")].filter(img => img.naturalWidth === 320).length === 2);
    for (const name of ["团队项目封面", "团队画布封面"]) {
        assert.equal(await page.getByRole("img", { name }).getAttribute("src"), direct);
    }
    assert.ok(requests > 0);
});

test("团队库离屏不取封面，打开视频才申请播放权限，403 不降级", async (t) => {
    const page = await openPage(t);
    await page.evaluate(() => window.media.board("video-team-library", true));
    await page.waitForTimeout(150);
    assert.deepEqual(await stats(), []);
    await page.getByRole("button", { name: "播放团队视频" }).scrollIntoViewIfNeeded();
    await page.waitForFunction(() => document.querySelectorAll("img").length === 2);
    assert.ok((await stats()).every((r) => r.operation === "thumbnail" && r.authorized && r.team));
    await page.getByRole("button", { name: "播放团队视频" }).click();
    await page.waitForFunction(() => document.querySelector("video")?.videoWidth === 640);
    assert.ok((await stats()).some((r) => r.operation === "file" && r.access && r.range));
    await page.evaluate(() => window.media.board("video-denied"));
    await page.getByRole("button", { name: "播放团队视频" }).click();
    await page.getByRole("alert").waitFor();
    assert.ok(!(await stats()).some((r) => r.id === "video-denied" && r.operation === "file"));
});

test("51 MiB 分片首片超过 4 秒、第二片已收后断连，按回执恢复只传一次", async (t) => {
    const page = await openPage(t);
    assert.equal(await page.evaluate(() => window.media.upload("resume.mp4")), "merged");
    const list = await stats();
    const puts = list.filter((r) => r.operation === "put");
    assert.deepEqual(puts.map((r) => r.index), [0, 1, 2, 3, 4, 5, 6]);
    assert.equal(puts.reduce((total, r) => total + r.bytes, 0), 51 << 20);
    assert.deepEqual(list.filter((r) => r.operation === "start").map((r) => r.received), [[], [0, 1]]);
    assert.equal(list.at(-1).operation, "complete");
});

test("浏览器点击取消可中断退避并撤销未完成分片会话", async (t) => {
    const page = await openPage(t);
    const first = page.waitForResponse((resp) => resp.url().endsWith("/chunks/0"));
    await page.evaluate(() => { window.upload = window.media.upload("cancel.mp4"); });
    await first;
    await page.getByRole("button", { name: "取消上传 cancel.mp4" }).click();
    assert.equal(await page.evaluate(() => window.upload), "AbortError");
    assert.deepEqual((await stats()).map((r) => r.operation), ["start", "put", "cancel"]);
});

for (const team of [false, true]) {
    test((team ? "成员" : "个人") + "画布静止只取封面，播放才使用原生 Range，没有后台二次整件缓存", async (t) => {
        const page = await openPage(t);
        if (team) await page.evaluate(() => window.media.team());
        await page.evaluate(() => window.media.poster("video-play"));
        await page.waitForFunction(() => document.querySelector("img")?.naturalWidth === 192);
        const still = await stats();
        assert.ok(still.length === 1 && still[0].operation === "thumbnail" && still[0].team === team && still[0].authorized);
        await page.evaluate((team) => team ? window.media.video("video-play") : window.media.node("video-play", true, 0, 1), team);
        await page.waitForFunction(() => document.querySelector("video")?.videoWidth === 640);
        await page.locator("video").evaluate(async (v) => { v.muted = true; await v.play(); });
        await page.waitForTimeout(4100);
        const list = await stats();
        const files = list.filter((r) => r.operation === "file");
        assert.ok(files.length && files.every((r) => r.team === team && r.range?.startsWith("bytes=") && r.search.includes("variant=playback") && r.search.includes("proxy=1")));
        assert.ok(list.every((r) => !r.search.includes("member-fixture")));
        if (team) {
            assert.ok(files.every((r) => r.access));
            assert.ok(list.some((r) => r.operation === "playback-access" && r.authorized));
        } else assert.ok(files.every((r) => r.search.includes("account=account-a")));
    });
}
