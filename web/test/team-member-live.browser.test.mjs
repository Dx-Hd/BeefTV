import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { chromium } from "playwright";

const { TEAM_FIXTURE_VITE: vite, TEAM_FIXTURE_BACKEND: backend, TEAM_FIXTURE_INVITE: invitation, TEAM_FIXTURE_SECOND_INVITE: secondInvitation, TEAM_FIXTURE_ADMIN_INVITE: adminInvitation, TEAM_FIXTURE_ID: teamId, TEAM_FIXTURE_PLAYBACK_INVITE: playbackInvitation } = process.env;

test("团队成员界面连接隔离后端", { skip: !vite || !backend || !invitation || !secondInvitation || !teamId, timeout: 90000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1100, height: 850 } });
    const page = await context.newPage();
    page.setDefaultTimeout(8000);
    const errors = [];
    const frame = page.frameLocator('iframe[title="团队画布"]');
    const canvasRow = target => target.getByRole("listitem").filter({ has: target.getByText("协作画布", { exact: true }) });
    const openCanvas = target => canvasRow(target).getByRole("button", { name: "打开", exact: true }).click();
    const waitForAuth = (target, action) => target.waitForResponse(response =>
        new URL(response.url()).pathname === `/api/team/${action}` && response.ok());
    let canvasId;
    let canvasCreates = 0;
    const seedLegacyDraft = async (target, auth) => {
        const response = await target.request.get(`${backend}/api/team/canvases/${canvasId}`, {
            headers: { Authorization: `Bearer ${auth.session}` },
        });
        assert.equal(response.status(), 200);
        const { id, revision, title, nodes, connections } = (await response.json()).data;
        assert.equal(id, canvasId);
        const key = `team-canvas-draft:${auth.member.teamId}:${auth.member.id}:${id}`;
        // The built app uses localForage's IndexedDB store. Seed only this member's legacy draft.
        await target.evaluate(({ key, draft }) => new Promise((resolve, reject) => {
            const opening = indexedDB.open("infinite-canvas");
            opening.onupgradeneeded = () => opening.result.createObjectStore("app_state");
            opening.onerror = () => reject(opening.error);
            opening.onsuccess = () => {
                const db = opening.result;
                const tx = db.transaction("app_state", "readwrite");
                tx.objectStore("app_state").put(draft, key);
                tx.oncomplete = () => { db.close(); resolve(); };
                tx.onabort = () => { db.close(); reject(tx.error); };
            };
        }), { key, draft: { revision, title, nodes: nodes || [], connections: connections || [] } });
    };
    const generationOperations = [];
    let droppedCanvasReceipt = false;
    let droppedProjectReceipt = false;
    let rejectedStaleQuote = false;
    let droppedGenerationReceipt = false;
    let failNextCanvasRead = false;
    let failedCanvasAfterGeneration = false;
    page.on("pageerror", error => errors.push(error.message));
    try {
        await page.route(`${vite}/api/**`, async route => {
            const request = route.request();
            const original = new URL(request.url());
            if (failNextCanvasRead && original.pathname.startsWith("/api/team/canvases/") && !original.pathname.endsWith("/revision") && request.method() === "GET") {
                failNextCanvasRead = false;
                failedCanvasAfterGeneration = true;
                await route.fulfill({ status: 400, contentType: "application/json", body: JSON.stringify({ code: 400, data: null, msg: "画布读取失败" }) });
                return;
            }
            const isCanvasCreate = original.pathname === "/api/team/canvases" && request.method() === "POST";
            if (isCanvasCreate) {
                canvasCreates++;
                canvasId = request.postDataJSON().document.id;
            }
            const isGeneration = original.pathname === "/api/team/generation/submit" && request.method() === "POST";
            if (isGeneration) {
                const body = request.postDataJSON();
                generationOperations.push(body.operationId);
                if (!rejectedStaleQuote) {
                    rejectedStaleQuote = true;
                    const response = await route.fetch({ url: `${backend}${original.pathname}${original.search}`, postData: JSON.stringify({ ...body, rateRevision: body.rateRevision + 1 }) });
                    assert.equal(response.status(), 409);
                    await route.fulfill({ response });
                    return;
                }
            }
            const response = await route.fetch({ url: `${backend}${original.pathname}${original.search}` });
            if (!droppedCanvasReceipt && isCanvasCreate && response.ok()) {
                droppedCanvasReceipt = true;
                await route.abort("failed");
                return;
            }
            if (!droppedProjectReceipt && original.pathname.endsWith("/project") && request.method() === "PUT" && response.ok()) {
                droppedProjectReceipt = true;
                await route.abort("failed");
                return;
            }
            if (isGeneration && response.ok()) {
                if (!droppedGenerationReceipt) {
                    droppedGenerationReceipt = true;
                    await route.abort("failed");
                    return;
                }
                if (!failedCanvasAfterGeneration) failNextCanvasRead = true;
            }
            await route.fulfill({ response });
        });
        await page.goto(`${vite}${vite === backend ? "/team" : "/team.html"}`);
        await page.getByRole("button", { name: "直接用邀请码加入", exact: true }).click();
        await page.getByLabel("邀请码").fill(invitation);
        await page.getByLabel("成员账号").fill("fixture-editor");
        await page.getByLabel("显示名称").fill("测试编辑");
        await page.getByLabel("密码").fill("fixture-password");
        const joined = waitForAuth(page, "join");
        await page.getByRole("button", { name: "加入团队", exact: true }).click();
        let auth = (await (await joined).json()).data;
        await page.locator(".team-member-balance").filter({ hasText: "500" }).waitFor();
        await page.getByLabel("新项目名称").fill("团队短剧项目");
        await page.getByRole("button", { name: "创建项目" }).click();
        await page.getByRole("listitem").getByText("团队短剧项目", { exact: true }).waitFor();
        await page.getByRole("listitem").filter({ hasText: "团队短剧项目" }).getByRole("button", { name: "重命名项目" }).click();
        await page.getByLabel("项目新名称").fill("团队短剧制作");
        await page.getByRole("button", { name: "保存名称" }).click();
        await page.getByRole("listitem").getByText("团队短剧制作", { exact: true }).waitFor();
        const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=", "base64");
        await page.getByLabel("选择文件").setInputFiles({ name: "fixture.png", mimeType: "image/png", buffer: png });
        await page.getByRole("button", { name: "上传文件" }).click();
        await page.getByText(/文件已上传/).waitFor();
        await page.getByLabel("素材名称").fill("测试图片");
        await page.getByRole("button", { name: "保存为素材" }).click();
        await page.getByText("测试图片", { exact: true }).waitFor();
        await page.getByRole("button", { name: "查看" }).click();
        await page.getByAltText("团队文件预览").waitFor();
        assert.doesNotMatch(await page.locator("body").innerText(), /[¥￥]|API 成本|0\.55/);
        await page.getByLabel("新画布名称").fill("协作画布");
        await page.getByRole("button", { name: "创建画布" }).click();
        await frame.locator("[data-canvas-editor]").waitFor();
        assert.equal(droppedCanvasReceipt, true);
        await frame.getByRole("button", { name: "打开画布菜单" }).click();
        await frame.getByRole("menuitem", { name: "返回团队", exact: true }).click();
        await canvasRow(page).waitFor();
        assert.equal(await canvasRow(page).count(), 1);
        assert.equal(canvasCreates, 1);
        await seedLegacyDraft(page, auth);
        await openCanvas(page);
        await frame.getByText(/发现之前未处理的团队草稿/).waitFor();
        await frame.getByText("已恢复本地草稿。", { exact: true }).waitFor();
        await frame.getByRole("button", { name: "添加文字节点" }).click();
        await frame.locator('textarea[aria-label^="文字内容 "]').fill("团队共享文字");
        await frame.getByRole("button", { name: "保存画布" }).click();
        await frame.getByText("画布已保存。").waitFor();
        const overview = frame.getByRole("region", { name: "团队画布概览" });
        const card = overview.getByRole("button", { name: /^画布节点/ }).first();
        await card.scrollIntoViewIfNeeded();
        const beforePosition = await card.evaluate(element => ({ left: element.parentElement.style.left, top: element.parentElement.style.top }));
        const box = await card.boundingBox();
        assert.ok(box);
        await page.mouse.move(box.x + box.width / 2, box.y + 15);
        await page.mouse.down();
        await page.mouse.move(box.x + box.width / 2 + 80, box.y + 55, { steps: 4 });
        await page.mouse.up();
        const afterPosition = await card.evaluate(element => ({ left: element.parentElement.style.left, top: element.parentElement.style.top }));
        assert.notDeepEqual(afterPosition, beforePosition);
        await frame.getByText(/本地草稿已保存/).waitFor();
        await frame.getByRole("button", { name: "保存画布" }).click();
        await frame.getByText("画布已保存。").waitFor();
        await overview.getByRole("button", { name: "放大团队画布" }).click();
        await overview.getByText("96%").waitFor();
        await frame.getByRole("button", { name: "返回团队" }).click();
        await page.getByRole("listitem").getByText("协作画布").waitFor();
        await page.getByLabel("协作画布所属项目").click();
        await page.getByTitle("团队短剧制作", { exact: true }).last().click();
        await page.getByText("画布项目归属已更新。").waitFor();
        assert.equal(droppedProjectReceipt, true);
        await page.getByRole("listitem").filter({ hasText: "团队短剧制作" }).getByText("1 个画布").waitFor();
        await seedLegacyDraft(page, auth);
        await openCanvas(page);
        assert.equal(await frame.locator('textarea[aria-label^="文字内容 "]').inputValue(), "团队共享文字");
        assert.deepEqual(await frame.getByRole("region", { name: "团队画布概览" }).getByRole("button", { name: /^画布节点/ }).first().evaluate(element => ({ left: element.parentElement.style.left, top: element.parentElement.style.top })), afterPosition);
        const second = await browser.newPage({ viewport: { width: 900, height: 800 } });
        second.setDefaultTimeout(8000);
        const secondFrame = second.frameLocator('iframe[title="团队画布"]');
        second.on("pageerror", error => errors.push(error.message));
        if (vite !== backend) {
            await second.route(`${vite}/api/**`, async route => {
                const original = new URL(route.request().url());
                const response = await route.fetch({ url: `${backend}${original.pathname}${original.search}` });
                await route.fulfill({ response });
            });
        }
        await second.goto(`${vite}${vite === backend ? "/team" : "/team.html"}`);
        await second.getByRole("button", { name: "直接用邀请码加入", exact: true }).click();
        await second.getByLabel("邀请码").fill(secondInvitation);
        await second.getByLabel("成员账号").fill("fixture-editor-two");
        await second.getByLabel("显示名称").fill("第二位编辑");
        await second.getByLabel("密码").fill("fixture-password");
        const secondJoined = waitForAuth(second, "join");
        await second.getByRole("button", { name: "加入团队", exact: true }).click();
        const secondAuth = (await (await secondJoined).json()).data;
        await second.getByLabel("素材名称").fill("协作新素材");
        await second.getByLabel("文字素材内容").fill("其他成员新增的文字");
        await second.getByRole("button", { name: "保存文字素材" }).click();
        await second.getByRole("listitem").getByText("协作新素材", { exact: true }).waitFor();
        const refreshedAssets = page.waitForResponse(response => new URL(response.url()).pathname === "/api/team/assets" && response.request().method() === "GET" && response.ok());
        await frame.getByRole("button", { name: "刷新团队素材" }).click();
        await refreshedAssets;
        await frame.getByLabel("选择团队文字").click();
        await frame.getByTitle("协作新素材", { exact: true }).last().click();
        assert.equal(await frame.getByRole("button", { name: "添加文字素材" }).isEnabled(), true);
        await seedLegacyDraft(second, secondAuth);
        await openCanvas(second);
        const secondText = secondFrame.locator('textarea[aria-label^="文字内容 "]');
        await secondText.fill("兼容入口临时编辑");
        await secondFrame.getByRole("button", { name: "撤销", exact: true }).click();
        await secondFrame.getByText(/无未保存修改/).waitFor();
        await frame.locator('textarea[aria-label^="文字内容 "]').fill("第一位编辑的版本");
        await frame.getByRole("button", { name: "保存画布" }).click();
        await frame.getByText("画布已保存。").waitFor();
        await secondFrame.getByText("已同步团队成员保存的更改。").waitFor();
        assert.equal(await secondFrame.locator('textarea[aria-label^="文字内容 "]').inputValue(), "第一位编辑的版本");
        await secondFrame.locator('textarea[aria-label^="文字内容 "]').fill("第二位编辑的草稿");
        await secondFrame.getByText(/本地草稿已保存/).waitFor();
        await frame.locator('textarea[aria-label^="文字内容 "]').fill("第一位编辑的后续版本");
        await frame.getByRole("button", { name: "保存画布" }).click();
        await frame.getByText("画布已保存。").waitFor();
        await secondFrame.getByText("有其他成员保存了新版本，本地草稿未被覆盖。").waitFor();
        await secondFrame.getByText("查看最新文字内容").click();
        await secondFrame.getByText("第一位编辑的后续版本", { exact: true }).waitFor();
        assert.equal(await secondFrame.locator('textarea[aria-label^="文字内容 "]').inputValue(), "第二位编辑的草稿");
        await secondFrame.getByRole("button", { name: "返回团队" }).click();
        await openCanvas(second);
        await secondFrame.getByText("已恢复本地草稿。").waitFor();
        assert.equal(await secondFrame.locator('textarea[aria-label^="文字内容 "]').inputValue(), "第二位编辑的草稿");
        await second.close();
        const sameAccount = await page.context().newPage();
        sameAccount.setDefaultTimeout(8000);
        const sameFrame = sameAccount.frameLocator('iframe[title="团队画布"]');
        sameAccount.on("pageerror", error => errors.push(error.message));
        if (vite !== backend) {
            await sameAccount.route(`${vite}/api/**`, async route => {
                const original = new URL(route.request().url());
                const response = await route.fetch({ url: `${backend}${original.pathname}${original.search}` });
                await route.fulfill({ response });
            });
        }
        await sameAccount.goto(`${vite}${vite === backend ? "/team" : "/team.html"}`);
        await sameAccount.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await sameAccount.getByLabel("团队编号").fill(teamId);
        await sameAccount.getByLabel("成员账号").fill("fixture-editor");
        await sameAccount.getByLabel("密码").fill("fixture-password");
        await sameAccount.getByRole("button", { name: "登录", exact: true }).click();
        await openCanvas(sameAccount);
        await sameFrame.getByText("此画布已在另一个标签页中编辑，请关闭后重试", { exact: true }).waitFor();
        assert.equal(await sameFrame.locator("[data-canvas-editor]").count(), 0);
        assert.equal(await sameFrame.getByLabel("画布名称", { exact: true }).count(), 0);
        await frame.getByRole("button", { name: "返回团队", exact: true }).click();
        await frame.owner().waitFor({ state: "detached" });
        await sameFrame.getByRole("button", { name: "返回团队", exact: true }).click();
        await seedLegacyDraft(sameAccount, auth);
        await openCanvas(sameAccount);
        await sameFrame.getByText("已恢复本地草稿。", { exact: true }).waitFor();
        assert.equal(await sameFrame.locator('textarea[aria-label^="文字内容 "]').inputValue(), "第一位编辑的后续版本");
        await sameAccount.close();
        await openCanvas(page);
        await frame.getByLabel("选择团队图片").click();
        await frame.getByTitle("测试图片", { exact: true }).last().click();
        await frame.getByRole("button", { name: "添加图片节点" }).click();
        await frame.getByRole("button", { name: "添加视频节点" }).click();
        const videoPrompt = frame.getByLabel(/^视频提示词 /);
        await videoPrompt.fill("测试视频场景");
        const videoNodeId = (await videoPrompt.getAttribute("aria-label")).replace(/^视频提示词 /, "");
        await frame.locator('[aria-label^="参考图片 "]').click();
        await frame.getByTitle("测试图片", { exact: true }).last().click();
        await frame.getByRole("button", { name: "保存画布" }).click();
        await frame.getByText("画布已保存。").waitFor();
        await frame.getByText("该模型尚未配置参考图视频积分，请联系管理员。", { exact: true }).waitFor();
        assert.equal(await frame.getByRole("button", { name: "查看积分并生成", exact: true }).isDisabled(), true);
        const unpricedQuote = await page.request.post(`${backend}/api/team/generation/quote`, {
            headers: { Authorization: `Bearer ${auth.session}` },
            data: { canvasId, nodeId: videoNodeId },
        });
        assert.equal(unpricedQuote.status(), 400);
        assert.match((await unpricedQuote.json()).msg, /尚未配置积分/);
        await frame.locator(".team-member-node").filter({ has: frame.getByAltText("团队图片") }).getByRole("button", { name: "删除节点" }).click();
        await frame.getByRole("dialog").getByRole("button", { name: "删除节点" }).click();
        await frame.locator(".team-member-node").getByAltText("团队图片").waitFor({ state: "detached" });
        await frame.getByRole("region", { name: "团队画布概览" }).getByAltText("团队图片").waitFor({ state: "detached" });
        await frame.getByRole("button", { name: "保存画布" }).click();
        await frame.getByText("画布已保存。").waitFor();
        await frame.getByRole("button", { name: "查看积分并生成" }).click();
        await frame.getByText(/本次生成将预留 405 积分/).waitFor();
        await frame.getByRole("button", { name: "确认生成" }).click();
        await frame.getByText("原生成操作未受理，画布已刷新；请核对画布后重新报价。", { exact: true }).waitFor();
        assert.equal(await frame.getByRole("button", { name: "核对生成" }).count(), 0);
        await frame.getByRole("button", { name: "查看积分并生成" }).click();
        await frame.getByText(/本次生成将预留 405 积分/).waitFor();
        await frame.getByRole("button", { name: "确认生成" }).click();
        await frame.getByText("生成结果尚未确认，请使用“核对生成”查看原操作，不要重复提交。").waitFor();
        assert.equal(droppedGenerationReceipt, true);
        await page.reload();
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill(teamId);
        await page.getByLabel("成员账号").fill("fixture-editor");
        await page.getByLabel("密码").fill("fixture-password");
        const rejoined = waitForAuth(page, "login");
        await page.getByRole("button", { name: "登录", exact: true }).click();
        auth = (await (await rejoined).json()).data;
        await seedLegacyDraft(page, auth);
        await openCanvas(page);
        await frame.getByText("上次生成结果待确认（405 积分），请核对原操作。", { exact: true }).waitFor();
        await frame.getByRole("button", { name: "核对生成" }).click();
        await frame.getByText("生成结果尚未确认，请使用“核对生成”查看原操作，不要重复提交。").waitFor();
        assert.equal(failedCanvasAfterGeneration, true);
        await frame.getByRole("button", { name: "核对生成" }).click();
        await frame.getByText("生成任务已提交，预留 405 积分。").waitFor();
        assert.equal(generationOperations.length, 4);
        assert.notEqual(generationOperations[0], generationOperations[1]);
        assert.equal(generationOperations[1], generationOperations[2]);
        assert.equal(generationOperations[1], generationOperations[3]);
        await frame.getByRole("button", { name: "取消生成" }).click();
        await frame.getByRole("dialog").getByRole("button", { name: "取消生成" }).click();
        await frame.getByText("任务已取消，积分已退还。").waitFor();
        await frame.getByRole("button", { name: "返回团队" }).click();
        await page.locator(".team-member-balance").filter({ hasText: "500" }).waitFor();
        await page.getByText("我的生成：已结算 0 · 待结算 0 · 已退还 405 积分", { exact: true }).waitFor();
        assert.doesNotMatch(await page.locator("body").innerText(), /[¥￥]|API 成本|0\.55/);
        await page.getByRole("button", { name: "退出" }).click();
        await page.getByLabel("团队编号").fill(teamId);
        await page.getByLabel("成员账号").fill("fixture-editor");
        await page.getByLabel("密码").fill("fixture-password");
        const loggedInAgain = waitForAuth(page, "login");
        await page.getByRole("button", { name: "登录", exact: true }).click();
        auth = (await (await loggedInAgain).json()).data;
        await page.getByText("测试图片", { exact: true }).waitFor();
        await seedLegacyDraft(page, auth);
        await openCanvas(page);
        await frame.getByRole("button", { name: "添加分镜节点", exact: true }).click();
        const storyboard = frame.getByRole("region", { name: /^分镜编辑 / });
        await storyboard.locator('textarea[aria-label$="画面描述"]').first().fill("真实后端分镜保存");
        await frame.getByRole("button", { name: "添加工作流节点", exact: true }).click();
        const workflow = frame.getByRole("region", { name: /^工作流编辑 / });
        await workflow.getByRole("button", { name: "添加工作流步骤", exact: true }).click();
        await workflow.locator('textarea[aria-label$="文字"]').fill("真实后端工作流保存");
        await workflow.getByRole("checkbox", { name: "作为输出", exact: true }).check();
        await workflow.getByRole("button", { name: "展开为画布节点", exact: true }).click();
        const liveBoard = frame.getByRole("region", { name: "团队画布概览" });
        const outputPort = liveBoard.getByRole("button", { name: "从 分镜脚本 连出", exact: true });
        const inputPort = liveBoard.getByRole("button", { name: "连接到 工作流", exact: true });
        await outputPort.scrollIntoViewIfNeeded();
        const outputBox = await outputPort.boundingBox(), inputBox = await inputPort.boundingBox();
        assert.ok(outputBox && inputBox);
        await page.mouse.move(outputBox.x + outputBox.width / 2, outputBox.y + outputBox.height / 2);
        await page.mouse.down();
        await page.mouse.move(inputBox.x + inputBox.width / 2, inputBox.y + inputBox.height / 2, { steps: 6 });
        await page.mouse.up();
        const liveEdge = liveBoard.getByRole("button", { name: "连线 分镜脚本 到 工作流", exact: true });
        await liveEdge.waitFor({ state: "attached" });
        await frame.getByRole("button", { name: "保存画布", exact: true }).click();
        await frame.getByText("画布已保存。", { exact: true }).waitFor();
        await frame.getByRole("button", { name: "撤销", exact: true }).click();
        assert.equal(await liveEdge.count(), 0);
        await frame.getByRole("button", { name: "保存画布", exact: true }).click();
        await frame.getByText("画布已保存。", { exact: true }).waitFor();
        await frame.getByRole("button", { name: "重做", exact: true }).click();
        await liveEdge.waitFor({ state: "attached" });
        await frame.getByRole("button", { name: "保存画布", exact: true }).click();
        await frame.getByText("画布已保存。", { exact: true }).waitFor();
        await frame.getByRole("button", { name: "返回团队", exact: true }).click();
        await seedLegacyDraft(page, auth);
        await openCanvas(page);
        assert.equal(await frame.getByRole("region", { name: /^分镜编辑 / }).locator('textarea[aria-label$="画面描述"]').first().inputValue(), "真实后端分镜保存");
        assert.equal(await frame.getByRole("region", { name: /^工作流编辑 / }).locator('textarea[aria-label$="文字"]').inputValue(), "真实后端工作流保存");
        assert.ok(await frame.getByRole("region", { name: "团队画布概览" }).getByRole("button", { name: "连线 分镜脚本 到 工作流", exact: true }).count());
        assert.deepEqual(errors, []);
    } finally {
        await page.close();
        await browser.close();
    }
});

test("团队生成视频回到节点并播放", { skip: !vite || !backend || !playbackInvitation, timeout: 150000 }, async (t) => {
    for (const address of [vite, backend]) {
        const url = new URL(address);
        assert.equal(url.protocol, "http:");
        assert.equal(url.hostname, "127.0.0.1");
        assert.equal(url.origin, address);
    }
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1440, height: 960 }, serviceWorkers: "block", reducedMotion: "reduce" });
    const page = await context.newPage();
    page.setDefaultTimeout(20000);
    const frame = page.frameLocator('iframe[title="团队画布"]');
    const tile = id => frame.locator(`[data-node-id="${id}"]`);
    const nodes = [], connections = [], errors = [], submissions = [];
    const observe = (predicate) => {
        const response = page.waitForResponse(predicate);
        void response.catch(() => {});
        return response;
    };
    const post = path => observe(response => response.request().method() === "POST" && new URL(response.url()).pathname === path);
    const data = async (response) => {
        const result = await (await response).json();
        assert.equal(result.code, 0, result.msg);
        return result.data;
    };
    page.on("pageerror", error => errors.push(error.message));
    try {
        await context.route("**/*", async route => {
            const request = route.request();
            const url = new URL(request.url());
            if (url.origin !== vite) return route.abort();
            if (!url.pathname.startsWith("/api/")) return route.continue();
            if (!url.pathname.startsWith("/api/team/")) {
                errors.push(`unexpected personal call ${url.pathname}`);
                return route.abort();
            }
            if (request.method() === "POST" && url.pathname === "/api/team/generation/submit") submissions.push(request.postDataJSON().operationId);
            // Seed the saved graph through the real create endpoint, as in the unified canvas fixture.
            const postData = request.method() === "POST" && url.pathname === "/api/team/canvases"
                ? JSON.stringify({ document: { ...request.postDataJSON().document, nodes, connections } })
                : undefined;
            if (vite === backend) return route.continue({ postData });
            const response = await route.fetch({ url: `${backend}${url.pathname}${url.search}`, postData, maxRedirects: 0 });
            return route.fulfill({ response });
        });
        await page.goto(`${vite}${vite === backend ? "/team" : "/team.html"}`);
        await page.getByRole("button", { name: "直接用邀请码加入", exact: true }).click();
        await page.getByLabel("邀请码").fill(playbackInvitation);
        await page.getByLabel("成员账号").fill("playback-editor");
        await page.getByLabel("显示名称").fill("播放测试");
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: "加入团队", exact: true }).click();

        const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=", "base64");
        const referenceVideo = readFileSync(new URL("../../backend/internal/app/testdata/reference-fragmented-30fps.mp4", import.meta.url));
        const wav = Buffer.alloc(44 + 16000);
        wav.write("RIFF", 0); wav.writeUInt32LE(wav.length - 8, 4); wav.write("WAVEfmt ", 8); wav.writeUInt32LE(16, 16); wav.writeUInt16LE(1, 20); wav.writeUInt16LE(1, 22); wav.writeUInt32LE(8000, 24); wav.writeUInt32LE(16000, 28); wav.writeUInt16LE(2, 32); wav.writeUInt16LE(16, 34); wav.write("data", 36); wav.writeUInt32LE(16000, 40);
        const references = [
            ["image-a", "参考图片A", "reference.png", "image/png", png],
            ["image-b", "参考图片B", "reference-b.png", "image/png", Buffer.concat([png, Buffer.from([0])])],
            ["clip", "参考视频", "reference.mp4", "video/mp4", referenceVideo],
            ["voice", "参考音频", "reference.wav", "audio/wav", wav],
        ];
        for (const [index, [id, title, name, mimeType, buffer]] of references.entries()) {
            await page.getByLabel("选择文件").setInputFiles({ name, mimeType, buffer });
            const uploaded = post("/api/team/resources");
            await page.getByRole("button", { name: "上传文件" }).click();
            const resource = await data(uploaded);
            if (resource.kind !== "image") assert.ok(resource.durationMs > 0, `${title} missing duration`);
            if (resource.kind === "video") assert.ok(resource.width > 0 && resource.height > 0, `${title} missing dimensions`);
            await page.getByLabel("素材名称").fill(title);
            await page.getByRole("listitem").filter({ hasText: resource.id }).getByRole("button", { name: "保存为素材" }).click();
            await page.getByText(title, { exact: true }).waitFor();
            nodes.push({ id, title, type: resource.kind, position: { x: 60, y: 65 + index * 170 }, width: 140, height: resource.kind === "image" ? 140 : 112,
                metadata: { status: "success", storageKey: `resource:${resource.id}`, assetId: `team-${resource.id}`, mimeType, durationMs: resource.durationMs } });
        }
        const imageOrder = ["image-b", "image-a"];
        const mixedOrder = [...imageOrder, "clip", "voice"];
        const operations = [
            { id: "silent", type: "video", title: "混合参考视频", x: 335, y: 80, points: 405, refs: mixedOrder, metadata: { model: "fixture::video", prompt: "测试场景", size: "9:16", seconds: "15", vquality: "720p", generateAudio: "false" } },
            { id: "sound", type: "video", title: "有声视频", x: 650, y: 80, points: 135, refs: [], metadata: { model: "fixture::video", prompt: "有声测试场景", size: "16:9", seconds: "5", vquality: "720p", generateAudio: "true" } },
            { id: "combined", type: "video", title: "有声参考视频", x: 965, y: 80, points: 205, refs: mixedOrder, metadata: { model: "fixture::video", prompt: "有声参考场景", size: "9:16", seconds: "5", vquality: "720p", generateAudio: "true" } },
            { id: "image", type: "image", title: "生成图片", x: 365, y: 420, points: 12, refs: imageOrder, metadata: { model: "fixture::image", prompt: "测试图片场景", size: "1024x1024", quality: "standard" } },
            { id: "speech", type: "audio", title: "生成配音", x: 720, y: 420, points: 3, refs: [], metadata: { model: "fixture::speech", prompt: "你好🙂", audioVoice: "alloy", audioFormat: "wav", audioSpeed: "1" } },
        ];
        for (const { id, type, title, x, y, refs, metadata } of operations) {
            nodes.push({ id, type, title, position: { x, y }, width: 250, height: 150, metadata });
            for (const fromNodeId of refs) connections.push({ id: `${fromNodeId}-${id}`, fromNodeId, toNodeId: id });
        }
        await page.getByLabel("新画布名称").fill("视频画布");
        await page.getByRole("button", { name: "创建画布", exact: true }).click();
        await frame.locator("[data-canvas-editor]").waitFor();
        await tile("silent").waitFor();
        const agent = frame.getByRole("button", { name: "Agent", exact: true, pressed: true });
        if (await agent.isVisible()) await agent.click();
        const editor = await (await page.locator('iframe[title="团队画布"]').elementHandle()).contentFrame();
        const generate = frame.getByRole("button", { name: "生成", exact: true });
        const confirmation = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
        for (const { id, type, refs, points, metadata } of operations) {
            t.diagnostic(`Generating ${id}`);
            await tile(id).locator(".canvas-node-shell").click();
            assert.equal(await tile(id).getAttribute("data-node-selected"), "true", `selected ${id}`);
            await frame.getByRole("textbox", { name: /^(视频|图片|音频)提示词$/ }).waitFor();
            const quoted = post("/api/team/generation/quote");
            await generate.click();
            const quote = await data(quoted);
            assert.equal(quote.nodeId, id);
            assert.deepEqual(quote.referenceNodeIds ?? [], refs);
            assert.equal(quote.pricing.points, points);
            const summary = confirmation.getByText(new RegExp(`预计使用 ${points} 积分`));
            await summary.waitFor();
            if (type === "video") await confirmation.getByText(`生成声音：${metadata.generateAudio === "true" ? "开启" : "关闭"}。`, { exact: false }).waitFor();
            if (id === "speech") assert.equal(quote.pricing.textCharacters, 3);
            if (id === "silent") {
                await confirmation.getByRole("button", { name: "取消", exact: true }).click();
                assert.deepEqual(submissions, []);
                await generate.click();
                await summary.waitFor();
            }
            const submitted = post("/api/team/generation/submit");
            const terminal = observe(async response => {
                if (!response.ok() || !new URL(response.url()).pathname.startsWith("/api/team/generation/task/")) return false;
                const status = (await response.json()).data;
                return status?.charge.nodeId === id && ["succeeded", "failed", "cancelled"].includes(status.taskStatus) && status.outcome?.phase !== "fetching";
            });
            await confirmation.getByRole("button", { name: "确认生成", exact: true }).click();
            const { charge, replayed } = await data(submitted);
            assert.equal(replayed, false);
            assert.equal(charge.nodeId, id);
            const status = await data(terminal);
            assert.equal(status.charge.taskId, charge.taskId);
            assert.equal(status.taskStatus, "succeeded", status.error);
            assert.equal(status.outcome.phase, "ready");
            assert.equal(status.charge.status, "settled");
            await frame.locator(`[data-node-id="${id}"][data-media-role="result"]`).waitFor();
            t.diagnostic(`${id}: ${points} points, media visible on canvas, charge settled`);
        }
        assert.equal(submissions.length, operations.length);
        assert.equal(new Set(submissions).size, operations.length);

        await frame.getByRole("button", { name: "适合屏幕", exact: true }).click();
        const positionBeforePlayback = await tile("silent").evaluate(element => element.style.transform);
        await tile("silent").getByRole("button", { name: "播放 混合参考视频", exact: true }).click();
        await editor.waitForFunction(() => {
            const video = document.querySelector('[data-node-id="silent"] video');
            return video?.videoWidth > 0 && video.currentTime > 0;
        });
        assert.equal(await tile("silent").evaluate(element => element.style.transform), positionBeforePlayback);
        await editor.waitForFunction(() => document.querySelector('[data-node-id="image"] img')?.naturalWidth > 0);
        await tile("speech").getByRole("button", { name: "播放生成配音", exact: true }).click();
        await editor.waitForFunction(() => Number(document.querySelector('[data-node-id="speech"] input[type="range"]')?.value) > 0);
        t.diagnostic("Generated video and audio playback advanced; generated image decoded");
        assert.doesNotMatch(await frame.locator("body").innerText(), /[¥￥]|API 成本|人民币/);
        await frame.getByRole("button", { name: "打开画布菜单" }).click();
        await frame.getByRole("menuitem", { name: "返回团队" }).click();
        await page.locator(".team-member-balance").filter({ hasText: /\b140\b/ }).waitFor();
        assert.deepEqual(errors, []);
    } catch (error) {
        const editorText = (await frame.locator("body").allTextContents())[0];
        const canvasNodes = await frame.locator("[data-node-id]").evaluateAll(elements => elements.map(element => ({
            id: element.dataset.nodeId, selected: element.dataset.nodeSelected, role: element.dataset.mediaRole, position: element.style.transform,
        })));
        t.diagnostic(JSON.stringify({ errors, canvasNodes, editorText: editorText?.slice(0, 3000) }));
        throw error;
    } finally {
        await context.unrouteAll({ behavior: "ignoreErrors" });
        await context.close();
        await browser.close();
    }
});

test("团队管理员管理成员和分组", { skip: !vite || !backend || !adminInvitation, timeout: 30000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const page = await browser.newPage({ viewport: { width: 1100, height: 850 } });
    page.setDefaultTimeout(8000);
    const errors = [];
    page.on("pageerror", error => errors.push(error.message));
    try {
        if (vite !== backend) {
            await page.route(`${vite}/api/**`, async route => {
                const original = new URL(route.request().url());
                const response = await route.fetch({ url: `${backend}${original.pathname}${original.search}` });
                await route.fulfill({ response });
            });
        }
        await page.goto(`${vite}${vite === backend ? "/team" : "/team.html"}`);
        await page.getByRole("button", { name: "直接用邀请码加入", exact: true }).click();
        await page.getByLabel("邀请码").fill(adminInvitation);
        await page.getByLabel("成员账号").fill("fixture-admin");
        await page.getByLabel("显示名称").fill("测试管理员");
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: "加入团队", exact: true }).click();
        await page.getByRole("heading", { name: "团队管理" }).waitFor();
        await page.getByLabel("测试编辑启用状态").waitFor();
        await page.getByRole("listitem").filter({ hasText: "测试编辑" }).getByText("已结算 0 · 待结算 0 · 已退还 405 积分").waitFor();
        await page.getByRole("button", { name: "创建邀请码" }).click();
        const inviteCode = page.getByLabel("邀请码", { exact: true });
        await inviteCode.waitFor();
        assert.equal((await inviteCode.inputValue()).length, 43);
        await page.getByLabel("新分组名称").fill("分镜组");
        await page.getByRole("button", { name: "创建分组" }).click();
        await page.getByLabel("选择分组").waitFor();
        await page.getByRole("checkbox", { name: "测试编辑", exact: true }).click();
        await page.waitForFunction(() => [...document.querySelectorAll("label")].find(label => label.textContent === "测试编辑")?.querySelector("input")?.checked === true);
        await page.getByLabel("测试编辑启用状态").click();
        await page.waitForFunction(() => document.querySelector('[aria-label="测试编辑启用状态"]')?.getAttribute("aria-checked") === "false");
        await page.getByLabel("分组新名称").fill("制作组");
        await page.getByRole("button", { name: "重命名分组" }).click();
        await page.getByTitle("制作组", { exact: true }).waitFor();
        assert.equal(await page.getByRole("checkbox", { name: "测试编辑", exact: true }).isChecked(), true);
        await page.getByRole("button", { name: "删除分组" }).click();
        await page.getByRole("dialog").getByRole("button", { name: "删除分组" }).click();
        await page.getByLabel("选择分组").waitFor({ state: "detached" });
        await page.getByLabel("测试编辑启用状态").waitFor();
        const projectRow = page.getByRole("listitem").filter({ hasText: "团队短剧制作", has: page.getByRole("button", { name: "删除项目" }) });
        await projectRow.getByRole("button", { name: "删除项目" }).click();
        await page.getByRole("dialog").getByRole("button", { name: "删除项目" }).click();
        await projectRow.waitFor({ state: "detached" });
        await page.getByText("项目已删除，关联画布和素材已保留。").waitFor();
        const canvasRow = page.getByRole("listitem").filter({ has: page.getByText("协作画布", { exact: true }) });
        await canvasRow.getByRole("button", { name: "打开", exact: true }).waitFor();
        await canvasRow.getByText("未归入项目", { exact: true }).waitFor();
        await page.getByRole("listitem").getByText("测试图片", { exact: true }).waitFor();
        assert.equal(await page.getByLabel("测试管理员启用状态").isDisabled(), true);
        assert.equal(await page.getByRole("button", { name: "发放积分" }).count(), 0);
        assert.deepEqual(errors, []);
    } finally {
        await page.close();
        await browser.close();
    }
});

test("自助注册账号创建团队并通过邀请码加入", { skip: !process.env.TEAM_ACCOUNT_FIXTURE_URL, timeout: 90000 }, async () => {
    const origin = process.env.TEAM_ACCOUNT_FIXTURE_URL;
    const browser = await chromium.launch({ headless: true, executablePath: process.env.TEAM_ACCOUNT_CHROME || undefined });
    const contexts = [];
    const errors = [];
    const newPage = async () => {
        const context = await browser.newContext();
        contexts.push(context);
        const page = await context.newPage();
        page.setDefaultTimeout(8000);
        page.on("pageerror", error => errors.push(error.message));
        await page.goto(`${origin}/team`);
        return page;
    };
    const register = async (page, login, displayName) => {
        await page.getByRole("button", { name: "注册账号", exact: true }).click();
        await page.getByLabel("账号", { exact: true }).fill(login);
        await page.getByLabel("显示名称", { exact: true }).fill(displayName);
        await page.getByLabel("密码", { exact: true }).fill("fixture-password-123");
        await page.getByRole("button", { name: "注册并登录", exact: true }).click();
        await page.getByRole("heading", { name: `你好，${displayName}` }).waitFor();
    };
    try {
        const owner = await newPage();
        await register(owner, "founder", "创建者");
        await owner.getByLabel("新团队名称").fill("隔离验证团队");
        await owner.getByRole("button", { name: "创建团队", exact: true }).click();
        await owner.getByRole("heading", { name: "团队管理" }).waitFor();
        assert.match(await owner.locator(".team-member-balance").innerText(), /0\s*积分/);
        const teamMatch = (await owner.locator(".team-member-content").innerText()).match(/团队编号：\s*([a-f0-9]{32})/);
        assert.ok(teamMatch);
        await owner.getByRole("button", { name: "创建邀请码", exact: true }).click();
        const inviteInput = owner.getByLabel("邀请码", { exact: true });
        await inviteInput.waitFor();
        const invitation = await inviteInput.inputValue();
        assert.equal(invitation.length, 43);

        const member = await newPage();
        await register(member, "member", "加入者");
        await member.getByLabel("团队邀请码").fill(invitation);
        await member.getByRole("button", { name: "使用邀请码加入", exact: true }).click();
        await member.locator(".team-member-header").getByText("加入者 · 编辑成员").waitFor();
        await member.getByRole("button", { name: "退出", exact: true }).click();
        await member.getByRole("heading", { name: "你好，加入者" }).waitFor();
        await member.getByText("隔离验证团队", { exact: false }).first().waitFor();
        await member.getByLabel("团队邀请码").fill(invitation);
        await member.getByRole("button", { name: "使用邀请码加入", exact: true }).click();
        await member.locator(".ant-alert").waitFor();
        await member.getByRole("button", { name: "退出登录", exact: true }).click();
        await member.getByRole("heading", { name: "登录", exact: true }).waitFor();
        await member.getByLabel("账号", { exact: true }).fill("member");
        await member.getByLabel("密码", { exact: true }).fill("fixture-password-123");
        await member.getByRole("button", { name: "登录", exact: true }).click();
        await member.getByRole("heading", { name: "你好，加入者" }).waitFor();
        await member.getByRole("button", { name: "进入团队", exact: true }).click();
        await member.locator(".team-member-header").getByText("加入者 · 编辑成员").waitFor();

        await owner.getByRole("button", { name: "创建邀请码", exact: true }).click();
        await owner.waitForFunction(previous => {
            const input = document.querySelector('input[aria-label="邀请码"]');
            return input && input.value !== previous && input.value.length === 43;
        }, invitation);
        const legacyInvitation = await inviteInput.inputValue();
        const legacy = await newPage();
        await legacy.getByRole("button", { name: "直接用邀请码加入", exact: true }).click();
        await legacy.getByLabel("邀请码", { exact: true }).fill(legacyInvitation);
        await legacy.getByLabel("成员账号", { exact: true }).fill("legacy");
        await legacy.getByLabel("显示名称", { exact: true }).fill("旧入口成员");
        await legacy.getByLabel("密码", { exact: true }).fill("fixture-password-123");
        await legacy.getByRole("button", { name: "加入团队", exact: true }).click();
        await legacy.locator(".team-member-header").getByText("旧入口成员 · 编辑成员").waitFor();
        await legacy.getByRole("button", { name: "退出", exact: true }).click();
        await legacy.getByLabel("团队编号").fill(teamMatch[1]);
        await legacy.getByLabel("成员账号", { exact: true }).fill("legacy");
        await legacy.getByLabel("密码", { exact: true }).fill("fixture-password-123");
        await legacy.getByRole("button", { name: "登录", exact: true }).click();
        await legacy.locator(".team-member-header").getByText("旧入口成员 · 编辑成员").waitFor();

        const invalid = await newPage();
        await invalid.getByRole("button", { name: "注册账号", exact: true }).click();
        await invalid.getByLabel("账号", { exact: true }).fill("short");
        await invalid.getByLabel("显示名称", { exact: true }).fill("短密码");
        await invalid.getByLabel("密码", { exact: true }).fill("short");
        await invalid.getByRole("button", { name: "注册并登录", exact: true }).click();
        await invalid.locator(".ant-alert").waitFor();
        assert.deepEqual(errors, []);
    } finally {
        for (const context of contexts) await context.close();
        await browser.close();
    }
});
