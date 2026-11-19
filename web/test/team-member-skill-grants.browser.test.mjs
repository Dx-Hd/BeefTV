import { test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.TEAM_UNIFIED_FIXTURE_URL;

test("管理员技能授权、失败刷新与会话隔离", { skip: !origin, timeout: 90_000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
    const page = await context.newPage();
    page.setDefaultTimeout(12_000);
    const errors = [], requests = [], writes = [];
    let lostGrant = true, conflictRevoke = true, delayMemberB = false, releaseMemberB;
    const candidates = [
        { skillId: "skill-a", name: "合成分镜技能", description: "文本分镜参考", versionId: "version-a", version: "1.0", contentHash: "a".repeat(64), active: false },
        { skillId: "skill-b", name: "合成镜头技能", description: "镜头参考", versionId: "version-b", version: "2.0", contentHash: "b".repeat(64), active: false },
    ];
    const grants = new Map([["member-a", []], ["member-b", []], ["member-disabled", []]]);
    page.on("pageerror", (error) => errors.push(error.message));
    await context.route("**/*", async (route) => {
        const request = route.request(), url = new URL(request.url());
        if (url.origin !== origin) return route.abort();
        if (url.pathname === "/fixture-team-skill-grants") return route.fulfill({ contentType: "text/html", body: '<!doctype html><html><meta name="viewport" content="width=device-width"><link rel="stylesheet" href="/src/pages/team/member-page.css"><body><div id="root"></div><script type="module">import RefreshRuntime from "/@react-refresh"; RefreshRuntime.injectIntoGlobalHook(window); window.$RefreshReg$ = () => {}; window.$RefreshSig$ = () => type => type; window.__vite_plugin_react_preamble_installed__ = true; await import("/test/fixtures/team-skill-grants-harness.tsx");</script></body></html>' });
        if (!url.pathname.startsWith("/api/")) return route.continue();
        const token = request.headers().authorization;
        requests.push({ method: request.method(), path: url.pathname, token });
        if (!url.pathname.startsWith("/api/team/skills/")) return route.fulfill({ status: 404, json: { code: 404, msg: "unexpected" } });
        if (token !== "Bearer synthetic-admin-one" && token !== "Bearer synthetic-admin-two") return route.fulfill({ status: 403, json: { code: 403, msg: "forbidden" } });
        let data;
        if (request.method() === "GET" && url.pathname.endsWith("/candidates")) data = { skills: candidates };
        else if (request.method() === "GET" && url.pathname.includes("/members/")) {
            const id = url.pathname.split("/").at(-1);
            if (delayMemberB && id === "member-b" && token === "Bearer synthetic-admin-one") {
                await new Promise((resolve) => { releaseMemberB = resolve; });
            }
            data = { skills: structuredClone(grants.get(id) || []) };
        } else if (request.method() === "POST" && url.pathname.endsWith("/grants")) {
            const input = request.postDataJSON(); writes.push({ kind: "grant", ...input });
            const list = grants.get(input.memberId);
            const existing = list.find((item) => item.skillId === input.skillId);
            if ((existing?.revision || 0) !== input.expectedRevision) return route.fulfill({ status: 409, json: { code: 409, msg: "已变化" } });
            const candidate = candidates.find((item) => item.skillId === input.skillId);
            const updated = { ...candidate, active: true, revision: input.expectedRevision + 1 };
            if (existing) Object.assign(existing, updated); else list.push(updated);
            if (lostGrant) { lostGrant = false; return route.abort("failed"); }
            data = { skill: updated };
        } else if (request.method() === "POST" && url.pathname.endsWith("/grants/revoke")) {
            const input = request.postDataJSON(); writes.push({ kind: "revoke", ...input });
            const existing = grants.get(input.memberId).find((item) => item.skillId === input.skillId);
            if (!existing || existing.revision !== input.expectedRevision || !existing.active) return route.fulfill({ status: 409, json: { code: 409, msg: "已变化" } });
            existing.active = false; existing.revision++;
            if (conflictRevoke) { conflictRevoke = false; return route.fulfill({ status: 409, json: { code: 409, msg: "已变化" } }); }
            data = { revoked: true };
        } else return route.fulfill({ status: 404, json: { code: 404, msg: "unexpected" } });
        try { await route.fulfill({ json: { code: 0, data, msg: "ok" } }); } catch { /* aborted after session changed */ }
    });
    try {
        await page.goto(`${origin}/fixture-team-skill-grants`);
        const panel = page.getByRole("region", { name: "成员技能授权" });
        await panel.getByText("该成员暂无技能授权。").waitFor();
        const candidate = panel.locator("li").filter({ hasText: "合成分镜技能" });
        await candidate.getByRole("button", { name: /^授\s*权$/ }).click();
        await panel.getByText("操作结果已刷新，请核对当前授权。").waitFor();
        assert.equal(writes.length, 1);
        assert.equal(writes[0].expectedRevision, 0);
        await panel.getByRole("button", { name: "撤销授权" }).click();
        await panel.getByText("操作结果已刷新，请核对当前授权。").waitFor();
        await panel.getByText("该成员暂无技能授权。").waitFor();
        assert.equal(writes.length, 2);
        assert.equal(writes[1].expectedRevision, 1);
        await candidate.getByRole("button", { name: /^授\s*权$/ }).click();
        await panel.getByText("技能授权已更新。").waitFor();
        assert.equal(writes[2].expectedRevision, 2);
        assert.equal(grants.get("member-a")[0].revision, 3);
        await page.getByLabel("选择技能授权成员").click();
        await page.getByText("停用成员（已停用）", { exact: true }).last().click();
        await panel.getByText("成员已停用，不能新增授权；已有授权仍可撤销。").waitFor();
        assert.equal(await panel.getByRole("button", { name: /^授\s*权$/ }).first().isDisabled(), true);
        await page.getByLabel("选择技能授权成员").click();
        delayMemberB = true;
        await page.getByText("合成成员乙", { exact: true }).last().click();
        await panel.getByText("正在读取技能授权…").waitFor();
        await page.getByRole("button", { name: "同成员重新登录" }).click();
        releaseMemberB?.();
        await panel.getByText("该成员暂无技能授权。").waitFor();
        assert.equal(await panel.getByRole("button", { name: "撤销授权" }).count(), 0);
        const beforeViewer = requests.length;
        await page.getByRole("button", { name: "切换查看成员" }).click();
        await panel.waitFor({ state: "detached" });
        assert.equal(requests.length, beforeViewer);
        assert.ok(requests.every((item) => item.path.startsWith("/api/team/skills/")));
        assert.ok(requests.some((item) => item.token === "Bearer synthetic-admin-two"));
        assert.deepEqual(errors, []);
    } catch (error) {
        console.error({ requests: requests.map(({ method, path }) => `${method} ${path}`), writes: writes.length, errors, body: (await page.locator("body").innerText()).slice(0, 2500) });
        throw error;
    } finally { releaseMemberB?.(); await context.close(); await browser.close(); }
});
