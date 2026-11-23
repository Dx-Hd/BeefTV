import { test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.TEAM_UNIFIED_FIXTURE_URL;
const profile = JSON.stringify({ schemaVersion: 1, presetId: "fixture-style", title: "团队测试画风", description: "合成画风", tags: [], prompt: "合成风格规范", coverUrl: "/api/team/resources/fixture-cover/file", assets: [], executionPolicy: "compatible-fallback", source: "user", revision: 1 });

for (const role of ["editor", "viewer", "outsider"]) {
    test(`团队项目侧栏与画风：${role}`, { skip: !origin, timeout: 120000 }, async () => {
        const browser = await chromium.launch({ headless: true });
        const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
        const page = await context.newPage();
        page.setDefaultTimeout(20000);
        const calls = [], canvasWrites = [], styleWrites = [], errors = [];
        const member = { id: `member-${role}`, teamId: role === "outsider" ? "team-other" : "team-fixture", login: "fixture", displayName: "测试成员", role: role === "outsider" ? "editor" : role, active: true };
        let canvas = { id: "fixture-canvas", projectId: "fixture-project", title: "关联项目画布", revision: 1, createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z", nodes: [], connections: [] };
        let project = { id: "fixture-project", name: "团队关联项目", status: "active", revision: 4, stylePresetId: "fixture-style", styleProfileJson: profile };
        const chapter = { id: "fixture-chapter", projectId: project.id, kind: "chapter", title: "测试章节", position: 0, sourceText: "" };
        const makeCharacter = (version, definition, voice) => {
            const character = { versionId: `role-v${version}`, version, definition, representations: [], visualStatus: "missing", voiceStatus: voice ? "ready" : "missing", voice };
            return { asset: { id: "fixture-character", title: "团队角色", category: "character", mediaType: "entity", primaryVersionId: character.versionId, character }, character };
        };
        const voiceProfile = { id: "builtin:fixture-voice", name: "测试音色", voiceKey: "fixture-voice", status: "active" };
        const roleWrites = [];
        let character = role === "viewer" ? makeCharacter(1, { role: "团队旁白" }, { profile: voiceProfile }) : undefined;
        let voiceConflict = true;
        let conflict = true;
        page.on("pageerror", error => errors.push(error.message));
        await context.route("**/*", async route => {
            const request = route.request();
            const url = new URL(request.url());
            if (url.origin !== origin) return route.abort();
            if (!url.pathname.startsWith("/api/")) return route.continue();
            calls.push(`${request.method()} ${url.pathname}`);
            const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
            const denied = () => route.fulfill({ status: 404, json: { code: 404, msg: "项目不存在" } });
            if (url.pathname === "/api/team/login") return reply({ member, session: "fixture-session" });
            if (url.pathname === "/api/team/me") return reply(member);
            if (url.pathname === "/api/team/points") return reply({ account: { balance: 100 }, events: [] });
            if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/resources", "/api/team/point-rates", "/api/team/image-point-rates", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
            if (["/api/team/models", "/api/team/text-models"].includes(url.pathname)) return reply({ models: [] });
            if (url.pathname === "/api/team/resources/fixture-cover/file") {
                assert.equal(request.headers().authorization, "Bearer fixture-session");
                return route.fulfill({ contentType: "image/png", body: Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aM4sAAAAASUVORK5CYII=", "base64") });
            }
            if (url.pathname === "/api/team/canvases") return reply([canvas]);
            if (url.pathname === "/api/team/canvases/fixture-canvas/revision") return reply({ revision: canvas.revision });
            if (url.pathname === "/api/team/canvases/fixture-canvas" && request.method() === "GET") return reply(canvas);
            if (url.pathname === "/api/team/canvases/fixture-canvas" && request.method() === "PUT") {
                assert.notEqual(role, "viewer");
                const body = request.postDataJSON();
                assert.equal(body.revision, canvas.revision);
                canvasWrites.push(body);
                canvas = { ...canvas, ...body.document, revision: canvas.revision + 1 };
                return reply({ document: canvas });
            }
            if (url.pathname === "/api/team/projects/fixture-project/canvas-detail") {
                assert.equal(request.headers().authorization, "Bearer fixture-session");
                assert.equal(url.searchParams.get("canvasId"), canvas.id);
                return role === "outsider" ? denied() : reply({ project, units: [chapter], assets: character ? [character.asset] : [], assetFolders: [] });
            }
            if (url.pathname.startsWith("/api/team/projects/fixture-project/characters") || url.pathname === "/api/team/projects/fixture-project/voice-profiles") {
                assert.equal(request.headers().authorization, "Bearer fixture-session");
                if (role === "outsider") return denied();
                if (request.method() === "GET") {
                    assert.equal(url.searchParams.get("canvasId"), canvas.id);
                    if (url.pathname.endsWith("/voice-profiles")) return reply({ items: [voiceProfile] });
                    if (url.pathname.endsWith("/characters")) return reply({ items: character ? [character] : [] });
                    return reply(character);
                }
                assert.equal(role, "editor");
                const body = request.postDataJSON();
                assert.equal(body.canvasId, canvas.id);
                roleWrites.push(body);
                if (request.method() === "POST") {
                    assert.equal(body.name, "团队角色");
                    character = makeCharacter(1, body.definition);
                    return reply(character);
                }
                assert.equal(body.versionId, character.character.versionId);
                assert.equal(body.voiceProfileId, voiceProfile.id);
                if (voiceConflict) {
                    voiceConflict = false;
                    character = makeCharacter(2, { role: "协作者更新" });
                    return route.fulfill({ status: 409, json: { code: 409, msg: "角色版本已变化" } });
                }
                character = makeCharacter(3, character.character.definition, { profile: voiceProfile });
                return reply(character);
            }
            if (url.pathname === "/api/team/projects/fixture-project/units/fixture-chapter") {
                assert.equal(request.headers().authorization, "Bearer fixture-session");
                assert.equal(url.searchParams.get("canvasId"), canvas.id);
                return role === "outsider" ? denied() : reply({ unit: { ...chapter, sourceText: "章节合成正文" } });
            }
            if (url.pathname === "/api/team/projects/fixture-project/canvas-style" && request.method() === "PATCH") {
                assert.equal(role, "editor");
                assert.equal(request.headers().authorization, "Bearer fixture-session");
                const body = request.postDataJSON();
                styleWrites.push(body);
                assert.equal(body.canvasId, canvas.id);
                assert.equal(body.revision, project.revision);
                if (conflict) { conflict = false; project = { ...project, revision: project.revision + 1 }; return route.fulfill({ status: 409, json: { code: 409, msg: "项目已被其他操作更新，请刷新后重试" } }); }
                project = { ...project, revision: project.revision + 1, stylePresetId: body.stylePresetId, styleProfileJson: body.styleProfileJson };
                return reply({ project });
            }
            return route.fulfill({ status: 404, json: { code: 404, msg: "未配置的测试接口" } });
        });
        try {
            await page.goto(`${origin}/team.html`);
            await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
            await page.getByLabel("团队编号").fill(member.teamId);
            await page.getByLabel("成员账号").fill("fixture");
            await page.getByLabel("密码").fill("fixture-password");
            await page.getByRole("button", { name: /^登\s*录$/ }).click();
            await page.getByRole("listitem").filter({ hasText: "关联项目画布" }).getByRole("button", { name: "打开", exact: true }).click();
            const frame = page.frameLocator('iframe[title="团队画布"]');
            await frame.locator("[data-canvas-editor]").waitFor({ timeout: 90000 });
            const sidebar = frame.locator(".canvas-project-sidebar");
            if (role === "outsider") {
                await sidebar.getByRole("alert").filter({ hasText: "项目读取失败" }).waitFor();
                assert.equal(await sidebar.getByText("团队关联项目").count(), 0);
                assert.equal(await sidebar.getByText("测试章节").count(), 0);
                assert.equal(await sidebar.getByRole("button", { name: "角色与声音" }).count(), 0);
            } else {
                await sidebar.getByText("团队关联项目", { exact: true }).waitFor();
                await sidebar.getByText("团队测试画风", { exact: true }).waitFor();
                await sidebar.locator('.canvas-project-sidebar-style-button img[src^="blob:"]').waitFor();
                assert.equal(calls.includes("GET /api/team/resources/fixture-cover/file"), true);
                await sidebar.getByRole("button", { name: "预览第 1 章 测试章节" }).click();
                const preview = frame.getByRole("region", { name: "第 1 章预览" });
                await preview.getByText("章节合成正文").waitFor();
                assert.equal(await preview.getByRole("link", { name: "打开编辑器" }).count(), 0);
                if (role === "viewer") {
                    assert.equal(await sidebar.getByRole("button", { name: "编辑项目画风" }).count(), 0);
                    assert.equal(await preview.getByRole("button", { name: "添加到画布" }).isDisabled(), true);
                    assert.equal(await sidebar.locator(".canvas-project-sidebar-chapter-row").getAttribute("draggable"), "false");
                    assert.equal(canvasWrites.length, 0);
                    assert.equal(styleWrites.length, 0);
                } else {
                    await preview.getByRole("button", { name: "添加到画布" }).click();
                    await frame.getByText("章节 · 测试章节", { exact: true }).first().waitFor();
                    await sidebar.getByRole("button", { name: "编辑项目画风" }).click();
                    const picker = frame.locator(".canvas-style-picker-modal");
                    await picker.getByText("风格中心", { exact: true }).waitFor();
                    const apply = picker.locator(".style-center-card").first().getByRole("button", { name: "应用", exact: true });
                    const rejected = page.waitForResponse(response => response.request().method() === "PATCH" && new URL(response.url()).pathname.endsWith("/canvas-style") && response.status() === 409);
                    await apply.click();
                    await rejected;
                    const conflictDialog = frame.getByRole("dialog", { name: "项目画风未保存" });
                    await conflictDialog.getByText("项目已被其他操作更新，请刷新后重试", { exact: true }).waitFor();
                    assert.equal(styleWrites.length, 1);
                    await conflictDialog.getByRole("button", { name: "知道了" }).click();
                    await apply.click();
                    await picker.waitFor({ state: "hidden" });
                    assert.equal(styleWrites.length, 2);
                    assert.deepEqual(styleWrites.map(write => write.revision), [4, 5]);
                    assert.equal(project.revision, 6);
                    assert.equal(JSON.parse(project.styleProfileJson).presetId, project.stylePresetId);
                }
                await sidebar.getByRole("button", { name: "角色与声音" }).click();
                const drawer = frame.getByRole("dialog");
                if (role === "viewer") {
                    await drawer.getByRole("button", { name: "团队角色", exact: true }).click();
                    assert.equal(await drawer.getByLabel("角色名称").isDisabled(), true);
                    assert.equal(await drawer.getByRole("button", { name: "新建角色" }).count(), 0);
                    await drawer.getByRole("tab", { name: "声音" }).click();
                    await drawer.getByText("当前声音：测试音色").waitFor();
                    assert.equal(await drawer.getByRole("button", { name: "绑定声音", exact: true }).count(), 0);
                    assert.equal(roleWrites.length, 0);
                } else {
                    await drawer.getByRole("button", { name: "新建角色" }).click();
                    await drawer.getByLabel("角色名称").fill("团队角色");
                    await drawer.getByLabel("剧情定位与人物关系").fill("团队旁白");
                    await drawer.getByRole("button", { name: "创建角色", exact: true }).click();
                    await drawer.getByRole("tab", { name: "声音" }).click();
                    const bind = async () => {
                        const voice = drawer.getByRole("combobox").first();
                        await voice.click();
                        await frame.getByRole("option", { name: "测试音色", exact: true }).waitFor({ state: "attached" });
                        await voice.press("ArrowDown");
                        await voice.press("Enter");
                        await drawer.getByRole("button", { name: "绑定声音", exact: true }).click();
                    };
                    await bind();
                    await drawer.getByText("角色版本已变化", { exact: true }).waitFor();
                    await drawer.getByRole("button", { name: "重新读取" }).click();
                    await drawer.getByRole("tab", { name: "设定" }).click();
                    await drawer.locator('input[value="协作者更新"]').waitFor();
                    await drawer.getByRole("tab", { name: "声音" }).click();
                    await bind();
                    await drawer.getByText("当前声音：测试音色").waitFor();
                    assert.deepEqual(roleWrites.map((write) => write.versionId), [undefined, "role-v1", "role-v2"]);
                }
            }
            assert.equal(calls.some(call => / \/api\/projects(?:\/|$)/.test(call)), false, calls.join("\n"));
            assert.deepEqual(errors, []);
        } finally {
            await context.close();
            await browser.close();
        }
    });
}

test("个人侧栏、章节和画风继续使用个人接口", { skip: !origin, timeout: 120000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const page = await context.newPage();
    page.setDefaultTimeout(20000);
    const calls = [], errors = [];
    const project = { id: "personal-project", name: "个人测试项目", status: "active", revision: 1, stylePresetId: "", styleProfileJson: "" };
    const chapter = { id: "personal-chapter", projectId: project.id, title: "个人章节", position: 0, sourceText: "" };
    page.on("pageerror", error => errors.push(error.message));
    await context.route("**/*", async route => {
        const request = route.request();
        const url = new URL(request.url());
        if (url.origin !== origin) return route.abort();
        if (url.pathname === "/fixture-personal-project") return route.fulfill({ contentType: "text/html", body: '<!doctype html><html><body><div id="root"></div><script type="module">import RefreshRuntime from "/@react-refresh"; RefreshRuntime.injectIntoGlobalHook(window); window.$RefreshReg$ = () => {}; window.$RefreshSig$ = () => type => type; window.__vite_plugin_react_preamble_installed__ = true; await import("/test/fixtures/canvas-project-personal-harness.tsx");</script></body></html>' });
        if (!url.pathname.startsWith("/api/")) return route.continue();
        calls.push(`${request.method()} ${url.pathname}`);
        const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
        if (url.pathname === "/api/projects/personal-project" && request.method() === "GET") return reply({ project, units: [chapter], assets: [], assetFolders: [] });
        if (url.pathname === "/api/projects/personal-project/units/personal-chapter") return reply({ unit: { ...chapter, sourceText: "个人章节正文" } });
        if (url.pathname === "/api/projects/personal-project" && request.method() === "PATCH") {
            const body = request.postDataJSON();
            assert.ok(body.stylePresetId);
            assert.equal(JSON.parse(body.styleProfileJson).presetId, body.stylePresetId);
            return reply({ project: { ...project, ...body, revision: 2 } });
        }
        return route.fulfill({ status: 404, json: { code: 404, msg: "未配置的测试接口" } });
    });
    try {
        await page.goto(`${origin}/fixture-personal-project`);
        const sidebar = page.locator(".canvas-project-sidebar");
        try {
            await sidebar.getByText("个人测试项目", { exact: true }).waitFor({ timeout: 5000 });
        } catch (error) {
            throw new Error(`${error.message}\nPage errors: ${JSON.stringify(errors)}\nAPI calls: ${JSON.stringify(calls)}\nBody: ${await page.locator("body").innerText()}`);
        }
        assert.equal(await sidebar.getByRole("link", { name: "编辑项目画风" }).getAttribute("href"), "/projects/personal-project/settings");
        await sidebar.getByRole("button", { name: "预览第 1 章 个人章节" }).click();
        const preview = page.getByRole("region", { name: "第 1 章预览" });
        await preview.getByText("个人章节正文", { exact: true }).waitFor();
        assert.equal(await preview.getByRole("link", { name: "打开编辑器" }).getAttribute("href"), "/projects/personal-project/chapters/personal-chapter");
        await preview.getByRole("button", { name: "添加到画布" }).click();
        await page.getByTestId("chapter").getByText("个人章节正文", { exact: true }).waitFor();
        const saved = page.waitForResponse(response => response.request().method() === "PATCH" && new URL(response.url()).pathname === "/api/projects/personal-project" && response.ok());
        await page.getByRole("button", { name: "应用个人画风" }).click();
        await saved;
        await page.getByTestId("nodes").getByText(/画风 ·/).waitFor();
        assert.equal(calls.some(call => call.includes("/api/team/")), false, calls.join("\n"));
        assert.deepEqual(errors, []);
    } finally {
        await context.close();
        await browser.close();
    }
});

test("切换团队时旧章节回执不会进入新会话", { skip: !origin, timeout: 120000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const page = await context.newPage();
    page.setDefaultTimeout(20000);
    const calls = [], errors = [];
    const members = Object.fromEntries(["a", "b"].map(id => [id, { id: "member", teamId: `team-${id}`, login: "fixture", displayName: `成员 ${id}`, role: "viewer", active: true }]));
    const canvas = { id: "shared-canvas", projectId: "shared-project", title: "测试画布", revision: 1, createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z", nodes: [], connections: [] };
    let oldRequested, releaseOld, oldAttempted;
    const requested = new Promise(resolve => { oldRequested = resolve; });
    const gate = new Promise(resolve => { releaseOld = resolve; });
    const attempted = new Promise(resolve => { oldAttempted = resolve; });
    page.on("pageerror", error => errors.push(error.message));
    await context.route("**/*", async route => {
        const request = route.request();
        const url = new URL(request.url());
        if (url.origin !== origin) return route.abort();
        if (!url.pathname.startsWith("/api/")) return route.continue();
        calls.push(`${request.method()} ${url.pathname}`);
        const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
        const memberId = request.headers().authorization?.replace("Bearer fixture-", "") || "";
        if (url.pathname === "/api/team/login") {
            const id = request.postDataJSON().teamId.slice(-1);
            return reply({ member: members[id], session: `fixture-${id}` });
        }
        if (url.pathname === "/api/team/logout") return reply({});
        if (url.pathname === "/api/team/me") return reply(members[memberId]);
        if (url.pathname === "/api/team/points") return reply({ account: { balance: 100 }, events: [] });
        if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/resources", "/api/team/point-rates", "/api/team/image-point-rates", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
        if (["/api/team/models", "/api/team/text-models"].includes(url.pathname)) return reply({ models: [] });
        if (url.pathname === "/api/team/canvases") return reply([canvas]);
        if (url.pathname === "/api/team/canvases/shared-canvas/revision") return reply({ revision: 1 });
        if (url.pathname === "/api/team/canvases/shared-canvas" && request.method() === "GET") return reply(canvas);
        if (url.pathname === "/api/team/projects/shared-project/canvas-detail") return reply({ project: { id: "shared-project", name: `团队 ${memberId} 项目`, status: "active", revision: 1, stylePresetId: "", styleProfileJson: "" }, units: [{ id: "shared-chapter", projectId: "shared-project", title: `团队 ${memberId} 章节`, position: 0, sourceText: "" }], assets: [], assetFolders: [] });
        if (url.pathname === "/api/team/projects/shared-project/units/shared-chapter") {
            if (memberId === "a") {
                oldRequested();
                await gate;
                try { await reply({ unit: { id: "shared-chapter", projectId: "shared-project", title: "团队 a 章节", position: 0, sourceText: "旧团队正文" } }); } catch {}
                oldAttempted();
                return;
            }
            return reply({ unit: { id: "shared-chapter", projectId: "shared-project", title: "团队 b 章节", position: 0, sourceText: "新团队正文" } });
        }
        return route.fulfill({ status: 404, json: { code: 404, msg: "未配置的测试接口" } });
    });
    try {
        await page.goto(`${origin}/team.html`);
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        const login = async id => {
            await page.getByLabel("团队编号").fill(`team-${id}`);
            await page.getByLabel("成员账号").fill("fixture");
            await page.getByLabel("密码").fill("fixture-password");
            await page.getByRole("button", { name: /^登\s*录$/ }).click();
            await page.getByRole("listitem").filter({ hasText: "测试画布" }).getByRole("button", { name: "打开", exact: true }).click();
            await page.frameLocator('iframe[title="团队画布"]').locator("[data-canvas-editor]").waitFor({ timeout: 90000 });
        };
        await login("a");
        let frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator(".canvas-project-sidebar").getByText("团队 a 项目", { exact: true }).waitFor();
        await frame.getByRole("button", { name: "预览第 1 章 团队 a 章节" }).click();
        await requested;
        await frame.getByRole("button", { name: "打开画布菜单" }).click();
        await frame.getByRole("link", { name: "返回团队" }).click();
        await page.getByRole("button", { name: "退出", exact: true }).click();
        await login("b");
        frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator(".canvas-project-sidebar").getByText("团队 b 项目", { exact: true }).waitFor();
        releaseOld();
        await attempted;
        await frame.getByRole("button", { name: "预览第 1 章 团队 b 章节" }).click();
        await frame.getByText("新团队正文", { exact: true }).waitFor();
        assert.equal(await frame.getByText("团队 a 项目", { exact: true }).count(), 0);
        assert.equal(await frame.getByText("旧团队正文", { exact: true }).count(), 0);
        assert.equal(calls.some(call => / \/api\/projects(?:\/|$)/.test(call)), false, calls.join("\n"));
        assert.equal(calls.some(call => /^(PUT|PATCH|POST|DELETE) \/api\/team\/canvases\//.test(call)), false, calls.join("\n"));
        assert.deepEqual(errors, []);
    } finally {
        releaseOld();
        await context.close();
        await browser.close();
    }
});
