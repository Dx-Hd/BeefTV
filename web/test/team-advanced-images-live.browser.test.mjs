import { test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const { TEAM_ADVANCED_VITE: vite, TEAM_ADVANCED_BACKEND: backend, TEAM_ADVANCED_INVITE: invitation, TEAM_ADVANCED_MASK: encodedMask } = process.env;

async function choose(page, select, label) {
    await select.click();
    const listId = await select.getAttribute("aria-controls");
    assert.ok(listId);
    const popup = page.locator(".ant-select-dropdown").filter({ has: page.locator(`[id="${listId}"]`) });
    await popup.locator(".ant-select-item-option-content").filter({ hasText: label }).click();
}

test("团队图片蒙版与透明背景使用真实隔离服务", { skip: !vite || !backend || !invitation || !encodedMask, timeout: 90000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on("pageerror", error => errors.push(error.message));
    try {
        await page.route(vite + "/api/**", async route => {
            const url = new URL(route.request().url());
            const response = await route.fetch({ url: backend + url.pathname + url.search });
            await route.fulfill({ response });
        });
        await page.goto(vite + "/team.html");
        await page.getByRole("button", { name: "直接用邀请码加入", exact: true }).click();
        await page.getByLabel("邀请码").fill(invitation);
        await page.getByLabel("成员账号").fill("advanced-image-editor");
        await page.getByLabel("显示名称").fill("图片编辑");
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: "加入团队", exact: true }).click();
        await page.locator(".team-member-balance").filter({ hasText: "100" }).waitFor();
        const picture = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=", "base64");
        for (const [title, name, buffer] of [["源图片", "source.png", picture], ["PNG 蒙版", "mask.png", Buffer.from(encodedMask, "base64")]]) {
            await page.getByLabel("选择文件").setInputFiles({ name, mimeType: "image/png", buffer });
            const upload = page.waitForResponse(response => new URL(response.url()).pathname === "/api/team/resources" && response.request().method() === "POST");
            await page.getByRole("button", { name: "上传文件", exact: true }).click();
            assert.equal((await upload).status(), 200);
            await page.getByLabel("素材名称", { exact: true }).fill(title);
            await page.getByRole("button", { name: "保存为素材", exact: true }).click();
            await page.getByRole("listitem").getByText(title, { exact: true }).waitFor();
        }
        await page.getByLabel("新画布名称", { exact: true }).fill("高级图片");
        await page.getByRole("button", { name: "创建画布", exact: true }).click();
        for (const title of ["源图片", "PNG 蒙版"]) {
            await choose(page, page.getByLabel("选择团队图片", { exact: true }), new RegExp("^" + title + "$"));
            await page.getByRole("button", { name: "添加图片节点", exact: true }).click();
        }
        for (const variant of [{ title: "透明图片", transparent: true, mask: false, points: 10 }, { title: "局部重绘", transparent: false, mask: true, points: 16 }, { title: "透明局部重绘", transparent: true, mask: true, points: 20 }]) {
            await page.getByRole("button", { name: "添加生成图片节点", exact: true }).click();
            const node = page.locator(".team-member-node").filter({ has: page.locator('textarea[aria-label^="图片提示词 "]') }).last();
            await node.locator('input[aria-label^="节点名称 "]').fill(variant.title);
            await node.locator('textarea[aria-label^="图片提示词 "]').fill(variant.title);
            if (variant.mask) {
                await choose(page, node.locator('[aria-label^="图片参考图 "]'), /^源图片$/);
                await node.locator('input[aria-label^="节点名称 "]').click();
                await choose(page, node.locator('[aria-label^="图片蒙版 "]'), /^PNG 蒙版$/);
            }
            if (variant.transparent) await node.getByRole("checkbox", { name: /^透明背景 / }).check();
            await node.getByText(new RegExp(variant.points + " 积分/张输出$")).waitFor();
            await page.getByRole("button", { name: "保存画布", exact: true }).click();
            await page.getByText("画布已保存。", { exact: true }).waitFor();
            await node.getByRole("button", { name: "查看积分并生成", exact: true }).click();
            const dialog = page.getByRole("dialog");
            await dialog.getByText(new RegExp("预留 " + variant.points + " 积分")).waitFor();
            if (variant.mask) await dialog.getByText(/局部重绘，蒙版：PNG 蒙版/).waitFor();
            if (variant.transparent) await dialog.getByText(/透明背景/).waitFor();
            await dialog.getByRole("button", { name: "确认生成", exact: true }).click();
            await page.getByText(`生成任务已提交，预留 ${variant.points} 积分。`, { exact: true }).waitFor();
            await node.getByAltText("团队图片").waitFor({ timeout: 20000 });
            await node.getByRole("button", { name: "复制图片配置", exact: true }).waitFor({ timeout: 20000 });
        }
        await page.getByRole("button", { name: "返回团队", exact: true }).click();
        await page.locator(".team-member-balance").filter({ hasText: "54" }).waitFor();
        await page.getByRole("listitem").filter({ hasText: "高级图片", has: page.getByRole("button", { name: "打开", exact: true }) }).getByRole("button", { name: "打开", exact: true }).click();
        await page.locator('textarea[aria-label^="图片提示词 "]').nth(2).waitFor();
        await page.locator(".team-member-node").getByAltText("团队图片").nth(4).waitFor();
        assert.equal(await page.locator('textarea[aria-label^="图片提示词 "]').count(), 3);
        assert.equal(await page.locator(".team-member-node").getByAltText("团队图片").count(), 5);
        assert.doesNotMatch(await page.locator("body").innerText(), /[¥￥]|API 成本/);
        assert.deepEqual(errors, []);
    } finally {
        await page.unrouteAll({ behavior: "ignoreErrors" });
        await page.close();
        await browser.close();
    }
});
