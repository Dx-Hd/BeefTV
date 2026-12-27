import { before, after, test } from "node:test";
import { strict as assert } from "node:assert";
import { chromium } from "playwright";
import { existsSync } from "node:fs";

const url = process.env.BEEFTV_CUT_FIXTURE_URL;
const { origin } = new URL(url);
let browser;
before(async () => {
    const executablePath = [process.env.CHROME_PATH, "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe", "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"]
        .find((item) => Boolean(item && existsSync(item)));
    browser = await chromium.launch({ headless: true, executablePath });
});
after(async () => { await browser?.close(); });

async function mount(query = "") {
    const page = await browser.newPage({ viewport: { width: 1260, height: 820 } });
    page.on("pageerror", (error) => console.error(error.message));
    page.setDefaultTimeout(6500);
    await page.route("**/*", (route) => new URL(route.request().url()).origin === origin ? route.continue() : route.abort());
    await page.goto(url + query);
    await page.getByRole("button", { name: "更多操作", exact: true }).waitFor();
    return page;
}

async function action(page, label) {
    await page.getByRole("button", { name: "更多操作", exact: true }).click();
    await page.getByText(label, { exact: true }).click();
}
async function rowMenu(page, shot) {
    await page.getByRole("button", { name: "镜头 " + shot + " 操作", exact: true }).click();
}

test("100 镜分镜从 98 镜预览补齐后重新合成，不再提交生成任务", async () => {
    const page = await mount();
    try {
        await action(page, "合成部分预览（98/100 镜）");
        await page.getByText("部分预览 98/100", { exact: true }).waitFor();
        await page.evaluate(() => window.cuts.fill());
        await page.getByText("待更新", { exact: true }).waitFor();
        await action(page, "重新合成正式成片（100 镜）");
        await page.getByText("正式成片", { exact: true }).waitFor();
        const snapshot = await page.evaluate(() => {
            const { media, cuts } = window;
            return { calls: media.calls, saves: media.saves, submissions: media.submissions, outputs: cuts.outputs, rows: cuts.rows };
        });
        assert.deepEqual(snapshot.calls.map((c) => c.length), [98, 100]);
        assert.deepEqual(snapshot.calls[1].map((v) => v.id), Array.from({ length: 100 }, (_, i) => "v" + i));
        assert.partialDeepStrictEqual(snapshot.calls[1][0], { hasAudio: true, durationMs: 3200 });
        assert.equal(snapshot.calls[1][1].hasAudio, false);
        assert.equal(snapshot.saves, 2);
        assert.equal(snapshot.submissions, 0);
        assert.equal(snapshot.rows[4].videoMotionPrompt, "保留运镜4");
        assert.equal((snapshot.outputs[0].metadata.videoMergeSourceNodeIds).length, 98);
        assert.partialDeepStrictEqual(snapshot.outputs[1].metadata.videoComposition.shots[0], {
            rowId: "r0", nodeId: "v0", media: { taskId: "t0", trim: { startMs: 200, endMs: 3400 }, audio: { hasAudio: true } },
        });
        await page.evaluate(() => { window.cuts.reopen(); window.cuts.move(); });
        await page.getByRole("button", { name: "更多操作", exact: true }).click();
        const complete = page.getByRole("menuitem", { name: "正式成片已完成" });
        await complete.waitFor();
        assert.equal(await complete.isDisabled(), true);
    } finally { await page.close(); }
});

test("行菜单能固定版本并排除镜头，重新加入后可更新正式成片", async () => {
    const page = await mount("?small&dark");
    try {
        await rowMenu(page, 1);
        await page.getByText("成片选版", { exact: true }).hover();
        await page.getByText("选用版本 B", { exact: true }).click();
        await page.getByText("从成片排除", { exact: true }).waitFor({ state: "hidden" });
        await page.getByText("版本 B", { exact: true }).waitFor();
        for (const index of [2, 3]) {
            await rowMenu(page, index);
            await page.getByRole("menuitem", { name: "从成片排除", exact: true }).click();
            await page.getByText("从成片排除", { exact: true }).waitFor({ state: "hidden" });
        }
        await action(page, "合成正式成片（1 镜）");
        await page.getByText("正式成片", { exact: true }).waitFor();
        assert.deepEqual(await page.evaluate(() => window.media.calls[0].map((v) => v.id)), ["alternative"]);
        await rowMenu(page, 3);
        await page.getByText("重新加入成片", { exact: true }).click();
        await page.getByText("待更新", { exact: true }).waitFor();
        await page.evaluate(() => window.cuts.reorder());
        await action(page, "重新合成正式成片（2 镜）");
        await page.getByText("正式成片", { exact: true }).waitFor();
        assert.deepEqual(await page.evaluate(() => window.media.calls[1].map((v) => v.id)), ["v2", "alternative"]);
        await page.evaluate(() => window.cuts.lock());
        await page.getByRole("button", { name: "更多操作", exact: true }).waitFor({ state: "hidden" });
        assert.equal(await page.getByRole("button", { name: "镜头 1 操作" }).count(), 0);
    } finally { await page.close(); }
});

test("异步合成中顺序变化、切换画布或保存失败时，不覆盖人工操作也不宣告成功", async () => {
    const page = await mount("?small");
    try {
        await page.evaluate(() => { window.media.pause = true; });
        await action(page, "合成正式成片（3 镜）");
        await page.getByText("合成中", { exact: true }).waitFor();
        await page.evaluate(() => window.cuts.reorder());
        await page.waitForFunction(() => window.cuts.rows[0].id === "r2");
        await page.evaluate(() => window.media.release());
        const dialog = page.getByRole("dialog");
        await dialog.getByText("分镜顺序或素材已变化，请核对后重新合成", { exact: true }).waitFor();
        await dialog.getByText("知道了").click();
        await dialog.waitFor({ state: "hidden" });
        assert.equal(await page.evaluate(() => window.media.uploads), 0);
        await page.evaluate(() => { window.media.pause = false; window.media.failSave = true; });
        await action(page, "合成正式成片（3 镜）");
        await dialog.getByText("模拟保存失败", { exact: true }).waitFor();
        await dialog.getByText("知道了").click();
        await dialog.waitFor({ state: "hidden" });
        assert.equal(await page.evaluate(() => window.cuts.outputs.length), 0);
        await page.evaluate(() => { window.media.pause = true; window.media.failSave = false; });
        await action(page, "合成正式成片（3 镜）");
        await page.getByText("合成中", { exact: true }).waitFor();
        await page.evaluate(() => window.cuts.switch());
        await page.waitForFunction(() => window.cuts.rows[0].id === "r0");
        await page.evaluate(() => window.media.release());
        await page.waitForFunction(() => !document.body.innerText.includes("合成中"));
        assert.equal((await page.evaluate(() => window.cuts.outputs)).length, 0);
        assert.equal(await page.evaluate(() => window.media.saves), 0);
        assert.equal(await page.evaluate(() => window.media.uploads), 1);
    } finally { await page.close(); }
});
