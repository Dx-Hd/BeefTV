import { test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.TEAM_TEXT_REFERENCE_ORIGIN;
const team = process.env.TEAM_TEXT_REFERENCE_TEAM;
const otherTeam = process.env.TEAM_TEXT_REFERENCE_OTHER_TEAM;
const fixtureKey = process.env.TEAM_TEXT_REFERENCE_FIXTURE_KEY;

const expected = {
    connected: "概括连接文字\n\n连接节点原文",
    asset: "阅读 【文本1】\n\n【文本1】\n团队素材原文",
    recovery: "恢复 【文本1】\n\n【文本1】\n团队素材原文",
};

test("真实团队画布的文字引用、确认、恢复与作用域隔离", { skip: !origin || !team || !otherTeam || !fixtureKey, timeout: 440_000 }, async () => {
    const url = new URL(origin);
    assert.equal(url.protocol, "http:");
    assert.equal(url.hostname, "127.0.0.1");
    assert.equal(url.username + url.password, "");
    const browser = await chromium.launch({ headless: true, args: ["--disable-background-networking", "--disable-component-update", "--no-first-run"] });
    const contexts = [];
    const errors = [];
    const calls = [];
    let releaseQuote;
    let holdQuote = false;
    let quoteReceived;
    let quoteFinished;
    let quoteReady = new Promise(resolve => { quoteReceived = resolve; });
    let quoteSettled;
    let loseReceipt = false;
    const submitted = [];
    const createPage = async () => {
        const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, serviceWorkers: "block" });
        contexts.push(context);
        const page = await context.newPage();
        page.setDefaultTimeout(20000);
        page.on("pageerror", error => errors.push(error.message));
        await context.route("**/*", async route => {
            const request = route.request();
            const target = new URL(request.url());
            if (target.origin !== origin) return route.abort();
            if (target.pathname.startsWith("/api/")) calls.push(`${request.method()} ${target.pathname}`);
            if (request.method() === "POST" && target.pathname === "/api/team/text-generation/submit") {
                submitted.push(request.postDataJSON());
                if (loseReceipt) {
                    loseReceipt = false;
                    const response = await route.fetch();
                    assert.equal(response.status(), 200);
                    return route.abort("connectionreset");
                }
            }
            if (holdQuote && request.method() === "POST" && target.pathname === "/api/team/text-generation/quote") {
                holdQuote = false;
                const response = await route.fetch();
                quoteReceived();
                await new Promise(resolve => { releaseQuote = resolve; });
                try { await route.fulfill({ response }); } catch { /* navigation may cancel the old request */ }
                quoteFinished();
                return;
            }
            return route.continue();
        });
        return page;
    };
    const fixture = async (page, action = "snapshot", method = "GET") => {
        const response = await page.request.fetch(`${origin}/__text_reference_fixture__/${action}`, { method, headers: { "X-Text-Reference-Fixture": fixtureKey } });
        assert.equal(response.status(), method === "GET" ? 200 : 204);
        return method === "GET" ? response.json() : undefined;
    };
    const login = async (page, teamId = team, member = "reference-editor") => {
        await page.goto(`${origin}/team`);
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill(teamId);
        await page.getByLabel("成员账号").fill(member);
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
    };
    const open = async (page, title, { readOnly = false } = {}) => {
        await page.getByRole("listitem").filter({ hasText: title }).getByRole("button", { name: "打开", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        await frame.locator('[data-node-id="target"]').click();
        if (readOnly) await frame.locator('[data-canvas-readonly="true"]').waitFor();
        else await frame.getByRole("textbox", { name: "文本提示词" }).waitFor();
        return frame;
    };
    const quote = async (page, frame) => {
        const response = page.waitForResponse(r => r.request().method() === "POST" && new URL(r.url()).pathname === "/api/team/text-generation/quote");
        const blocked = frame.getByRole("dialog").filter({ hasText: "团队生成提示" });
        const resultPromise = Promise.race([
            response,
            blocked.waitFor().then(async () => { throw new Error(await blocked.innerText()); }),
        ]);
        void resultPromise.catch(() => {});
        await frame.getByRole("button", { name: "生成", exact: true }).click();
        const result = await resultPromise;
        assert.equal(result.status(), 200);
        const data = (await result.json()).data;
        assert.equal(data.pricing.points, 7);
        assert.match(data.referenceFingerprint, /^[a-f0-9]{64}$/);
        const dialog = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
        await dialog.getByText(/预计使用 7 积分/).waitFor();
        return { data, dialog };
    };
    const cancel = async dialog => {
        await dialog.getByRole("button", { name: "取消", exact: true }).click();
        await dialog.waitFor({ state: "hidden" });
    };
    const leaveCanvasAndTeam = async (page, frame) => {
        await frame.getByRole("button", { name: "打开画布菜单" }).click();
        await frame.getByRole("link", { name: "返回团队" }).click();
        await page.getByRole("button", { name: "退出", exact: true }).click();
    };
    try {
        const page = await createPage();
        await login(page);
        let frame = await open(page, "连接文字验收");
        let initial = await fixture(page);
        let first = await quote(page, frame);
        assert.equal(first.data.effectivePrompt, expected.connected);
        await first.dialog.getByText(expected.connected, { exact: true }).waitFor();
        await cancel(first.dialog);
        assert.deepEqual(await fixture(page), initial);
        first = await quote(page, frame);
        const connectedSubmit = page.waitForResponse(r => r.request().method() === "POST" && new URL(r.url()).pathname === "/api/team/text-generation/submit");
        await first.dialog.getByRole("button", { name: "确认生成", exact: true }).click();
        assert.equal((await connectedSubmit).status(), 200);
        assert.equal(submitted.at(-1).referenceFingerprint, first.data.referenceFingerprint);
        await frame.getByText("隔离模型生成的文字", { exact: true }).first().waitFor({ timeout: 60000 });
        let after = await fixture(page);
        assert.equal(after.charges.length, 1);
        assert.equal(after.balance, 93);
        assert.equal(after.modelRequests.length, 1);
        assert.equal(after.modelRequests[0].messages[0].content, expected.connected);

        const assetPage = await createPage();
        await login(assetPage);
        frame = await open(assetPage, "团队素材验收");
        const assetQuote = await quote(assetPage, frame);
        assert.equal(assetQuote.data.effectivePrompt, expected.asset);
        await assetQuote.dialog.getByText(expected.asset, { exact: true }).waitFor();
        await cancel(assetQuote.dialog);
        const confirmedAsset = await quote(assetPage, frame);
        const assetSubmit = assetPage.waitForResponse(r => r.request().method() === "POST" && new URL(r.url()).pathname === "/api/team/text-generation/submit");
        await confirmedAsset.dialog.getByRole("button", { name: "确认生成", exact: true }).click();
        assert.equal((await assetSubmit).status(), 200);
        assert.equal(submitted.at(-1).referenceFingerprint, confirmedAsset.data.referenceFingerprint);
        await frame.getByText("隔离模型生成的文字", { exact: true }).first().waitFor({ timeout: 60000 });
        after = await fixture(assetPage);
        assert.equal(after.charges.length, 2);
        assert.equal(after.balance, 86);
        assert.equal(after.modelRequests.length, 2);
        assert.equal(after.modelRequests[1].messages[0].content, expected.asset);

        const changePage = await createPage();
        await login(changePage);
        frame = await open(changePage, "引用变化验收");
        const stale = await quote(changePage, frame);
        initial = await fixture(changePage);
        await fixture(changePage, "change-asset", "POST");
        const staleSubmit = changePage.waitForResponse(r => r.request().method() === "POST" && new URL(r.url()).pathname === "/api/team/text-generation/submit");
        await stale.dialog.getByRole("button", { name: "确认生成", exact: true }).click();
        const rejected = await staleSubmit;
        const rejectedBody = await rejected.json();
        assert.ok(rejected.status() >= 400 || rejectedBody.code !== 0);
        after = await fixture(changePage);
        assert.equal(after.charges.length, initial.charges.length);
        assert.equal(after.balance, initial.balance);
        assert.equal(after.modelRequests.length, initial.modelRequests.length);

        const recoverPage = await createPage();
        await login(recoverPage);
        frame = await open(recoverPage, "回执恢复验收");
        const recoveryQuote = await quote(recoverPage, frame);
        assert.equal(recoveryQuote.data.effectivePrompt, expected.recovery);
        loseReceipt = true;
        const beforeRecovery = submitted.length;
        await recoveryQuote.dialog.getByRole("button", { name: "确认生成", exact: true }).click();
        await frame.getByText(/文本生成结果尚未确认/).first().waitFor();
        const original = submitted[beforeRecovery];
        assert.equal(original.referenceFingerprint, recoveryQuote.data.referenceFingerprint);
        const pending = frame.getByRole("dialog").filter({ hasText: "团队生成提示" });
        await pending.getByRole("button", { name: "稍后" }).click();
        await recoverPage.locator('iframe[title="团队画布"]').evaluate(element => element.contentWindow.location.reload());
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        const notice = frame.getByRole("dialog").filter({ hasText: "已核对原生成操作" });
        await notice.waitFor({ timeout: 60000 });
        await notice.getByRole("button", { name: "知道了" }).click();
        await frame.getByText("隔离模型生成的文字", { exact: true }).first().waitFor({ timeout: 60000 });
        assert.ok(submitted.length > beforeRecovery + 1);
        for (const request of submitted.slice(beforeRecovery)) assert.deepEqual(request, original);
        after = await fixture(recoverPage);
        assert.equal(after.charges.length, 3);
        assert.equal(after.balance, 79);
        assert.equal(after.modelRequests.length, 3);
        assert.equal(after.modelRequests[2].messages[0].content, expected.recovery);

        const cancelPage = await createPage();
        await login(cancelPage);
        frame = await open(cancelPage, "取消任务验收");
        const cancelQuote = await quote(cancelPage, frame);
        const cancelSubmit = cancelPage.waitForResponse(r => r.request().method() === "POST" && new URL(r.url()).pathname === "/api/team/text-generation/submit");
        await cancelQuote.dialog.getByRole("button", { name: "确认生成", exact: true }).click();
        assert.equal((await cancelSubmit).status(), 200);
        const entered = await cancelPage.request.get(`${origin}/__text_reference_fixture__/await-cancel-model`, { headers: { "X-Text-Reference-Fixture": fixtureKey }, timeout: 30000 });
        assert.equal(entered.status(), 204);
        const taskPanel = frame.getByRole("region", { name: "当前画布生成任务" });
        await taskPanel.getByRole("button", { name: /生成任务/ }).first().click();
        await taskPanel.locator("article button").first().click();
        await taskPanel.getByRole("button", { name: "取消任务", exact: true }).click();
        const cancelDialog = frame.getByRole("dialog").filter({ hasText: "取消生成任务" });
        await cancelDialog.getByText(/积分是否退还取决于任务状态/).waitFor();
        const cancelled = cancelPage.waitForResponse(r => r.request().method() === "POST" && /\/api\/team\/text-generation\/task\/[^/]+\/cancel$/.test(new URL(r.url()).pathname));
        await cancelDialog.getByRole("button", { name: "取消任务", exact: true }).click();
        assert.equal((await cancelled).status(), 200);
        after = await fixture(cancelPage);
        assert.equal(after.charges.length, 4);
        assert.equal(after.charges.find(charge => charge.canvasId === "reference-cancel").status, "reserved");
        assert.equal(after.balance, 72);
        assert.equal(after.modelRequests.length, 4);
        await fixture(cancelPage, "release-cancel-model", "POST");

        const viewer = await createPage();
        await login(viewer, team, "reference-viewer");
        const viewerFrame = await open(viewer, "引用变化验收", { readOnly: true });
        const viewerGenerate = viewerFrame.getByRole("button", { name: "生成", exact: true });
        if (await viewerGenerate.count()) assert.equal(await viewerGenerate.isEnabled(), false);
        const beforeScope = await fixture(viewer);
        const switchWhileQuoting = async (nextTeam, nextMember, nextCanvas) => {
            const scopePage = await createPage();
            await login(scopePage);
            const scopeFrame = await open(scopePage, "切换作用域验收");
            quoteReady = new Promise(resolve => { quoteReceived = resolve; });
            quoteSettled = new Promise(resolve => { quoteFinished = resolve; });
            holdQuote = true;
            await scopeFrame.getByRole("button", { name: "生成", exact: true }).click();
            await quoteReady;
            await leaveCanvasAndTeam(scopePage, scopeFrame);
            await login(scopePage, nextTeam, nextMember);
            await open(scopePage, nextCanvas);
            releaseQuote();
            releaseQuote = undefined;
            await quoteSettled;
            assert.equal(await scopePage.frameLocator('iframe[title="团队画布"]').getByRole("dialog").filter({ hasText: "确认团队积分生成" }).count(), 0);
            const afterScope = await fixture(scopePage);
            assert.equal(afterScope.charges.length, beforeScope.charges.length);
            assert.equal(afterScope.balance, beforeScope.balance);
            assert.equal(afterScope.modelRequests.length, beforeScope.modelRequests.length);
        };
        await switchWhileQuoting(team, "reference-editor-two", "切换作用域验收");
        await switchWhileQuoting(otherTeam, "other-editor", "另一团队画布");

        const resultPage = await createPage();
        await login(resultPage);
        const resultFrame = await open(resultPage, "结果切换验收");
        const resultQuote = await quote(resultPage, resultFrame);
        const resultSubmit = resultPage.waitForResponse(r => r.request().method() === "POST" && new URL(r.url()).pathname === "/api/team/text-generation/submit");
        await resultQuote.dialog.getByRole("button", { name: "确认生成", exact: true }).click();
        assert.equal((await resultSubmit).status(), 200);
        const scopeEntered = await resultPage.request.get(`${origin}/__text_reference_fixture__/await-scope-model`, { headers: { "X-Text-Reference-Fixture": fixtureKey }, timeout: 30000 });
        assert.equal(scopeEntered.status(), 204);
        await leaveCanvasAndTeam(resultPage, resultFrame);
        await login(resultPage, otherTeam, "other-editor");
        const otherFrame = await open(resultPage, "另一团队画布");
        const untouchedCanvas = await fixture(resultPage, "other-canvas");
        await fixture(resultPage, "release-scope-model", "POST");
        await resultPage.waitForFunction(async key => {
            const response = await fetch("/__text_reference_fixture__/snapshot", { headers: { "X-Text-Reference-Fixture": key } });
            return response.ok && (await response.json()).scopeSubmissionState === "received";
        }, fixtureKey, { timeout: 60000 });
        assert.deepEqual(await fixture(resultPage, "other-canvas"), untouchedCanvas);
        assert.equal(await otherFrame.getByText("隔离模型生成的文字", { exact: true }).count(), 0);

        const characterPage = await createPage();
        await login(characterPage);
        const characterFrame = await open(characterPage, "当前角色验收");
        const current = await quote(characterPage, characterFrame);
        const latestPrompt = "续写 【角色1】\n\n【角色1】\n【角色卡：阿甲】\n当前设定";
        const previousPrompt = "续写 【角色1】\n\n【角色1】\n【角色卡：阿甲】\n旧设定";
        assert.equal(current.data.effectivePrompt, latestPrompt);
        const beforeCharacter = await fixture(characterPage);
        await fixture(characterPage, "change-character-version", "POST");
        const changedSubmit = characterPage.waitForResponse(r => r.request().method() === "POST" && new URL(r.url()).pathname === "/api/team/text-generation/submit");
        await current.dialog.getByRole("button", { name: "确认生成", exact: true }).click();
        const changedResponse = await changedSubmit;
        const changedBody = await changedResponse.json();
        assert.ok(changedResponse.status() >= 400 || changedBody.code !== 0);
        let afterCharacter = await fixture(characterPage);
        assert.equal(afterCharacter.charges.length, beforeCharacter.charges.length);
        assert.equal(afterCharacter.balance, beforeCharacter.balance);
        assert.equal(afterCharacter.modelRequests.length, beforeCharacter.modelRequests.length);
        const staleNotice = characterFrame.getByRole("dialog").filter({ hasText: "团队生成提示" });
        await staleNotice.getByRole("button", { name: "知道了" }).click();
        await staleNotice.waitFor({ state: "hidden" });

        const currentAgain = await quote(characterPage, characterFrame);
        assert.equal(currentAgain.data.effectivePrompt, previousPrompt);
        assert.notEqual(currentAgain.data.referenceFingerprint, current.data.referenceFingerprint);
        const currentSubmit = characterPage.waitForResponse(r => r.request().method() === "POST" && new URL(r.url()).pathname === "/api/team/text-generation/submit");
        await currentAgain.dialog.getByRole("button", { name: "确认生成", exact: true }).click();
        assert.equal((await currentSubmit).status(), 200);
        await characterFrame.getByText("隔离模型生成的文字", { exact: true }).first().waitFor({ timeout: 60000 });
        afterCharacter = await fixture(characterPage);
        assert.equal(afterCharacter.charges.length, beforeCharacter.charges.length + 1);
        assert.equal(afterCharacter.balance, beforeCharacter.balance - 7);
        assert.equal(afterCharacter.modelRequests.length, beforeCharacter.modelRequests.length + 1);
        assert.equal(afterCharacter.modelRequests.at(-1).messages[0].content, previousPrompt);

        const pinnedPage = await createPage();
        await login(pinnedPage);
        const pinnedFrame = await open(pinnedPage, "固定角色验收");
        const pinned = await quote(pinnedPage, pinnedFrame);
        assert.equal(pinned.data.effectivePrompt, latestPrompt);
        const pinnedSubmit = pinnedPage.waitForResponse(r => r.request().method() === "POST" && new URL(r.url()).pathname === "/api/team/text-generation/submit");
        await pinned.dialog.getByRole("button", { name: "确认生成", exact: true }).click();
        assert.equal((await pinnedSubmit).status(), 200);
        await pinnedFrame.getByText("隔离模型生成的文字", { exact: true }).first().waitFor({ timeout: 60000 });
        const afterPinned = await fixture(pinnedPage);
        assert.equal(afterPinned.charges.length, afterCharacter.charges.length + 1);
        assert.equal(afterPinned.balance, afterCharacter.balance - 7);
        assert.equal(afterPinned.modelRequests.length, afterCharacter.modelRequests.length + 1);
        assert.equal(afterPinned.modelRequests.at(-1).messages[0].content, latestPrompt);
        assert.deepEqual(errors, []);
    } catch (error) {
        console.error({ calls, submissions: submitted.length, errors });
        throw error;
    } finally {
        releaseQuote?.();
        await Promise.all(contexts.map(context => context.close()));
        await browser.close();
    }
});
