import { afterAll, beforeAll, expect, test } from "bun:test";
import { chromium, type Browser, type Page } from "playwright";
import { unusedFFmpegAssetUrls } from "./helpers/unused-ffmpeg-asset-urls";

let browser: Browser;
let server: ReturnType<typeof Bun.serve>;

beforeAll(async () => {
    const build = await Bun.build({
        entrypoints: [import.meta.dir + "/fixtures/reference-shelf-harness.tsx"],
        target: "browser",
        plugins: [unusedFFmpegAssetUrls, { name: "alias", setup(builder) {
            builder.onResolve({ filter: /^@\// }, (args) => ({ path: Bun.resolveSync("../src/" + args.path.slice(2), import.meta.dir) }));
        } }],
        define: { "import.meta.env": "{}", "process.env.NODE_ENV": '"production"' },
    });
    if (!build.success) throw new Error(build.logs.join("\n"));
    const script = await build.outputs[0].text();
    server = Bun.serve({ port: 0, fetch: (request) => new URL(request.url).pathname === "/app.js"
        ? new Response(script, { headers: { "Content-Type": "text/javascript" } })
        : new Response('<div id="root"></div><script type="module" src="/app.js"></script>', { headers: { "Content-Type": "text/html" } }) });
    browser = await chromium.launch({ headless: true, executablePath: process.env.CHROME_PATH || undefined });
}, 30_000);

afterAll(async () => { await browser?.close(); server?.stop(true); }, 30_000);

async function open(video = false, assets = false): Promise<Page> {
    const page = await browser.newPage();
    await page.route("**/*", (route) => new URL(route.request().url()).origin === server.url.origin ? route.continue() : route.abort());
    await page.goto(server.url.toString() + (video ? `?video${assets ? "&assets" : ""}` : ""));
    await page.getByRole("group", { name: "已连接素材" }).waitFor();
    return page;
}

test("非视频模式保留缩略图插入和双击大图", async () => {
    const page = await open();
    try {
        const thumbnail = page.getByRole("button", { name: "点击插入 @角色参考图（双击预览大图）" });
        await thumbnail.click();
        expect(await page.getByTestId("inserted").textContent()).toBe("image-1");
        await thumbnail.dblclick();
        await page.locator(".ant-image-preview-img").waitFor({ state: "visible" });
        expect(await page.getByTestId("inserted").textContent()).toBe("image-1,image-1,image-1");
    } finally { await page.close(); }
}, 20_000);

test("素材库引用可放大、插入和移除，排序只传递画布节点", async () => {
    const page = await open(true, true);
    try {
        const asset = page.locator('[data-reference-id="asset:library"]');
        expect(await asset.locator(".canvas-node-reference-label").textContent()).toBe("图片3");
        expect(await asset.locator(".canvas-node-reference-drag-handle").count()).toBe(0);
        await page.getByRole("button", { name: "调整 图片1 的顺序；使用左右方向键也可移动" }).press("ArrowRight");
        expect(await page.getByTestId("reordered").textContent()).toBe("node-2,node-1,node-3");
        await asset.getByRole("button", { name: "预览 图片3" }).click();
        await page.locator(".ant-image-preview-img").waitFor({ state: "visible" });
        await page.keyboard.press("Escape");
        await page.locator(".ant-image-preview-img").waitFor({ state: "hidden" });
        await asset.locator('button[title="引用 图片3"]').click();
        expect(await page.getByTestId("inserted").textContent()).toBe("asset:library");
        await asset.getByRole("button", { name: "移除参考 图片3" }).click();
        expect(await page.getByTestId("removed").textContent()).toBe("asset:library");
    } finally { await page.close(); }
}, 20_000);

test("视频图片悬停、单击预览、关闭与移除互不触发插入", async () => {
    const page = await open(true);
    try {
        const thumbnail = page.getByRole("button", { name: "预览 图片1" });
        const shelf = page.getByRole("group", { name: "已连接素材" });
        expect(await shelf.locator(".canvas-node-reference-label").allTextContents()).toEqual(["图片1", "图片2", "文本1"]);
        expect(await shelf.innerText()).not.toContain("角色参考图");
        expect(await shelf.innerText()).not.toContain("@");
        expect(await shelf.locator(".canvas-node-reference-order").allTextContents()).toEqual(["1", "2", "1"]);
        await thumbnail.hover();
        const hoverPreview = page.getByRole("img", { name: "参考图悬停预览：图片1" });
        await hoverPreview.waitFor({ state: "visible" });
        expect(await hoverPreview.getAttribute("src")).toContain("data:image/svg+xml");
        expect(await page.getByTestId("inserted").textContent()).toBe("");
        await thumbnail.click();
        const largeImage = page.locator(".ant-image-preview-img");
        await largeImage.waitFor({ state: "visible" });
        expect(await largeImage.getAttribute("src")).toContain("data:image/svg+xml");
        expect(await page.getByTestId("inserted").textContent()).toBe("");
        await page.keyboard.press("Escape");
        await largeImage.waitFor({ state: "hidden" });
        await page.getByRole("button", { name: "移除参考 图片1" }).click();
        expect(await page.getByTestId("removed").textContent()).toBe("image-1");
        expect(await thumbnail.count()).toBe(0);
        expect(await page.getByRole("button", { name: "预览 图片2" }).count()).toBe(1);
        expect(await page.getByTestId("inserted").textContent()).toBe("");
        await page.locator('button[title="引用 图片2"]').click();
        expect(await page.getByTestId("inserted").textContent()).toBe("image-2");
        await page.getByRole("button", { name: "引用 文本1", exact: true }).first().click();
        expect(await page.getByTestId("inserted").textContent()).toBe("image-2,text-1");
    } finally { await page.close(); }
}, 20_000);
