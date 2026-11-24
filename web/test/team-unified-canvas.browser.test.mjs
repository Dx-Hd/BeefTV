import { test } from "node:test";
import assert from "node:assert/strict";
import { unzipSync, strFromU8 } from "fflate";
import { chromium } from "playwright";

const origin = process.env.TEAM_UNIFIED_FIXTURE_URL;

for (const role of ["editor", "viewer", "admin"]) {
    test(`团队成员使用完整画布并遵守 ${role} 权限`, { skip: !origin, timeout: 150000 }, async () => {
        const browser = await chromium.launch({ headless: true });
        const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
        const page = await context.newPage();
        page.setDefaultTimeout(20000);
        const errors = [];
        const calls = [];
        const commits = [];
        const creationIds = [];
        const importReceipts = new Map(), importedCanvases = [], importPosts = [];
        let exportedArchive;
        let createdCanvas, creationStarted, releaseCreation;
        const creationRequest = new Promise(resolve => { creationStarted = resolve; });
        const creationGate = new Promise(resolve => { releaseCreation = resolve; });
        let deletedCanvas = false, failExport = false, downloadCount = 0;
        let otherCanvas = role === "admin" ? { id: "fixture-other", title: "另一张画布", revision: 1, nodes: [], connections: [] } : undefined;
        let otherDeleted = false, otherDeleteAttempts = 0;
        page.on("download", () => { downloadCount++; });
        let canvas = {
            id: "fixture-canvas", title: "团队画布", revision: 1,
            createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z",
            nodes: [
                { id: "text-one", type: "text", title: "测试节点", position: { x: 80, y: 80 }, width: 240, height: 160, metadata: { content: "协作内容" } },
                ...(role === "viewer" ? [
                    { id: "viewer-frame", type: "frame", title: "折叠背板", position: { x: 400, y: 80 }, width: 240, height: 144, metadata: { frame: { collapsed: true, expandedWidth: 500, expandedHeight: 300 } } },
                    { id: "viewer-child", parentId: "viewer-frame", type: "text", title: "背板里的文字", position: { x: 430, y: 140 }, width: 200, height: 120, metadata: { content: "只读成员可浏览" } },
                ] : []),
            ],
            connections: [],
        };
        const member = { id: `member-${role}`, teamId: "team-fixture", login: "fixture", displayName: "测试成员", role, active: true };
        const workflow = { id: "workflow-fixture", name: "团队示例流程", description: "可供查看", revision: 1, createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z", definition: { version: 1, nodes: [{ id: "generate", title: "生成图片", role: "operation", mediaType: "image", operationId: "generate.image", operationVersion: 1, config: { modelOption: "fixture::image", prompt: "示例" } }], edges: [], outputNodeIds: ["generate"], presentationVersion: 1 } };
        page.on("pageerror", error => errors.push(error.message));
        await context.route("**/*", async route => {
            const request = route.request();
            const url = new URL(request.url());
            if (url.origin !== origin) return route.abort();
            if (!url.pathname.startsWith("/api/")) return route.continue();
            calls.push(`${request.method()} ${url.pathname}`);
            const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
            if (url.pathname === "/api/team/login") return reply({ member, session: "fixture-session" });
            if (url.pathname === "/api/team/me") return reply(member);
            if (url.pathname === "/api/team/points") return reply({ account: { balance: 100 }, events: [] });
            if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/resources", "/api/team/point-rates", "/api/team/image-point-rates", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
            if (["/api/team/models", "/api/team/text-models"].includes(url.pathname)) return reply({ models: [] });
            if (url.pathname === "/api/team/canvas-workflows" && request.method() === "GET") return reply({ workflows: [workflow] });
            if (url.pathname === "/api/team/canvas-workflows/workflow-fixture/editor" && request.method() === "GET") return reply({ workflow, operations: [{ id: "generate.image", version: 1, name: "生成图片", outputType: "image", inputs: [], fields: [{ key: "modelOption", label: "模型", type: "select", options: [{ label: "示例模型", value: "fixture::image" }] }, { key: "prompt", label: "提示词", type: "textarea" }] }] });
            if (url.pathname.startsWith("/api/team/canvas-imports/")) {
                const id = decodeURIComponent(url.pathname.slice("/api/team/canvas-imports/".length));
                if (request.method() === "GET") return importReceipts.has(id) ? reply(importReceipts.get(id)) : route.fulfill({ status: 404, json: { code: 404, msg: "导入记录不存在" } });
                assert.equal(role, "editor");
                assert.deepEqual(request.postDataBuffer(), exportedArchive);
                importPosts.push(id);
                const existing = importReceipts.get(id);
                if (existing) {
                    if (importPosts.length <= 3) return route.abort("failed");
                    const receipt = { ...existing, hasStaging: false };
                    importReceipts.set(id, receipt);
                    return reply(receipt);
                }
                const number = importedCanvases.length + 1;
                const imported = { id: `imported-${number}`, title: `导入画布 ${number}`, revision: 1 };
                const receipt = { status: "committed", projectIds: [imported.id], assetIds: [], resourceIds: [], ...(number === 1 ? { hasStaging: true } : {}) };
                importedCanvases.push(imported);
                importReceipts.set(id, receipt);
                if (number === 1) return route.abort("failed");
                return reply(receipt);
            }
            if (url.pathname === "/api/team/canvases" && request.method() === "POST") {
                assert.equal(role, "editor");
                const document = request.postDataJSON().document;
                creationIds.push(document.id);
                if (createdCanvas) return route.fulfill({ status: 409, json: { code: 409, msg: "画布已存在" } });
                createdCanvas = { ...document, revision: 1 };
                creationStarted();
                await creationGate;
                return route.abort("failed").catch(() => {});
            }
            if (createdCanvas && url.pathname === `/api/team/canvases/${createdCanvas.id}` && request.method() === "GET") return reply(createdCanvas);
            if (createdCanvas && url.pathname === `/api/team/canvases/${createdCanvas.id}/revision`) return reply({ revision: createdCanvas.revision });
            if (url.pathname === "/api/team/canvases") return reply(deletedCanvas || failExport ? [] : [canvas, ...importedCanvases, ...(otherCanvas && !otherDeleted ? [otherCanvas] : [])]);
            if (url.pathname === "/api/team/canvases/fixture-other" && request.method() === "GET") return otherDeleted ? route.fulfill({ status: 404, json: { code: 404, msg: "画布不存在" } }) : reply(otherCanvas);
            if (url.pathname === "/api/team/canvases/fixture-other" && request.method() === "DELETE") {
                assert.equal(role, "admin");
                assert.equal(request.headers().authorization, "Bearer fixture-session");
                otherDeleteAttempts++;
                if (Number(url.searchParams.get("revision")) !== otherCanvas.revision) return route.fulfill({ status: 409, json: { code: 409, msg: "画布已被其他成员修改，请刷新后重试" } });
                otherDeleted = true;
                return route.abort("failed");
            }
            if (url.pathname === "/api/team/canvases/fixture-canvas/revision") return deletedCanvas ? route.fulfill({ status: 404, json: { code: 404, msg: "画布不存在" } }) : reply({ revision: canvas.revision });
            if (url.pathname === "/api/team/canvases/fixture-canvas" && request.method() === "GET") return deletedCanvas ? route.fulfill({ status: 404, json: { code: 404, msg: "画布不存在" } }) : reply(canvas);
            if (url.pathname === "/api/team/canvases/fixture-canvas" && request.method() === "DELETE") {
                assert.equal(role, "admin");
                assert.equal(Number(url.searchParams.get("revision")), canvas.revision);
                deletedCanvas = true;
                return reply({ deleted: true });
            }
            if (url.pathname === "/api/team/canvases/fixture-canvas" && request.method() === "PUT") {
                assert.notEqual(role, "viewer");
                assert.equal(request.headers().authorization, "Bearer fixture-session");
                const body = request.postDataJSON();
                assert.equal(body.revision, canvas.revision);
                commits.push(body);
                canvas = { ...canvas, ...body.document, revision: canvas.revision + 1 };
                return reply({ document: canvas });
            }
            return route.fulfill({ status: 404, json: { code: 404, msg: "未配置的测试接口" } });
        });
        try {
            await page.goto(`${origin}/team.html`);
            await page.evaluate(() => localStorage.setItem("infinite-canvas:active-user-scope", "personal-fixture"));
            await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
            await page.getByLabel("团队编号").fill("team-fixture");
            await page.getByLabel("成员账号").fill("fixture");
            await page.getByLabel("密码").fill("fixture-password");
            await page.getByRole("button", { name: /^登\s*录$/ }).click();
            await page.getByRole("listitem").filter({ hasText: "团队画布" }).getByRole("button", { name: "打开", exact: true }).click();
            const frame = page.frameLocator('iframe[title="团队画布"]');
            await frame.locator("[data-canvas-editor]").waitFor({ timeout: 90000 });
            await frame.getByText("测试节点", { exact: true }).first().waitFor();
            assert.equal(await page.evaluate(() => localStorage.getItem("infinite-canvas:active-user-scope")), "personal-fixture");
            assert.equal(await frame.locator("[data-canvas-readonly]").getAttribute("data-canvas-readonly"), role === "viewer" ? "true" : "false");
            if (role !== "admin") {
                for (const label of ["导出全部画布", "导出当前画布"]) {
                    await frame.getByRole("button", { name: "打开画布菜单" }).click();
                    const pendingDownload = page.waitForEvent("download", { timeout: 20000 });
                    await frame.getByRole("menuitem", { name: label }).click();
                    const download = await pendingDownload;
                    const stream = await download.createReadStream();
                    const chunks = [];
                    for await (const chunk of stream) chunks.push(chunk);
                    exportedArchive = Buffer.concat(chunks);
                    const archive = unzipSync(exportedArchive);
                    const manifest = JSON.parse(strFromU8(archive["projects.json"]));
                    assert.equal(manifest.projects.length, 1);
                    assert.equal(manifest.projects[0].project.id, "fixture-canvas");
                    assert.equal(manifest.projects[0].project.nodes[0].metadata.content, "协作内容");
                    assert.equal(strFromU8(archive["projects.json"]).includes("fixture-session"), false);
                    await frame.getByRole("alert").filter({ hasText: "团队导入目前支持文字、常见图片、WAV 和 MP3 音频、MP4 和 WebM 视频、单页绘图及分组背板" }).waitFor({ state: "visible" });
                    await frame.locator('main[aria-busy="true"]').waitFor({ state: "hidden" });
                }
                if (role === "editor") {
                    const chooseImport = async () => {
                        await frame.getByRole("button", { name: "打开画布菜单" }).click();
                        await frame.getByRole("menuitem", { name: "导入画布", exact: true }).click();
                        const dialog = frame.getByRole("dialog", { name: "导入团队画布" });
                        await dialog.getByText(/目前支持最多 8 个画布.*MP4\/WebM 视频/).waitFor();
                        const chooser = page.waitForEvent("filechooser");
                        await dialog.getByRole("button", { name: "选择 ZIP 文件" }).click();
                        await (await chooser).setFiles({ name: "team-canvas.zip", mimeType: "application/zip", buffer: exportedArchive });
                    };
                    await chooseImport();
                    await frame.getByRole("alert").filter({ hasText: "已导入 1 个团队画布，但临时文件尚未确认清理" }).waitFor();
                    assert.equal(importPosts.length, 2);
                    assert.equal(importPosts[0], importPosts[1]);
                    assert.equal(importedCanvases.length, 1);
                    await frame.getByRole("button", { name: "切换画布" }).click();
                    await frame.getByText("导入画布 1", { exact: true }).waitFor();
                    await frame.getByRole("button", { name: "切换画布" }).click();
                    await chooseImport();
                    await frame.getByRole("alert").filter({ hasText: "已导入 1 个团队画布，但临时文件尚未确认清理" }).waitFor();
                    assert.equal(importPosts.length, 3);
                    assert.equal(importPosts[0], importPosts[2]);
                    assert.equal(importedCanvases.length, 1);
                    assert.equal(await frame.getByRole("dialog", { name: "这份备份已导入" }).count(), 0);
                    await chooseImport();
                    const repeated = frame.getByRole("dialog", { name: "这份备份已导入" });
                    await repeated.getByRole("button", { name: "查看已有画布" }).click();
                    assert.equal(importPosts.length, 4);
                    assert.equal(importPosts[0], importPosts[3]);
                    assert.equal(importedCanvases.length, 1);
                    await chooseImport();
                    const repeatedSubmit = page.waitForResponse((response) => response.request().method() === "POST" && new URL(response.url()).pathname.startsWith("/api/team/canvas-imports/") && response.ok());
                    await repeated.getByRole("button", { name: "再导入一份" }).click();
                    await repeatedSubmit;
                    await frame.locator('main[aria-busy="true"]').waitFor({ state: "hidden" });
                    assert.equal(importPosts.length, 5);
                    assert.notEqual(importPosts[0], importPosts[4]);
                    assert.equal(importedCanvases.length, 2);
                    failExport = true;
                    await frame.getByRole("button", { name: "打开画布菜单" }).click();
                    await frame.getByRole("menuitem", { name: "导出全部画布" }).click();
                    const notice = frame.getByRole("alert").filter({ hasText: "团队画布列表为空或无法读取" });
                    await notice.waitFor();
                    await frame.locator('main[aria-busy="true"]').waitFor({ state: "hidden" });
                    assert.equal(downloadCount, 2);
                    failExport = false;
                    await frame.getByRole("button", { name: /^画布保存状态/ }).click();
                    assert.equal(await frame.getByRole("button", { name: "下载当前内容" }).count(), 0);
                    assert.equal(await frame.getByRole("button", { name: "导出整个项目" }).count(), 0);
                    await frame.getByRole("button", { name: /^画布保存状态/ }).click();
                }
            }
            if (role === "admin") {
                const requestOtherDeletion = async () => {
                    const row = frame.getByRole("button", { name: "另一张画布", exact: true });
                    if (!await row.isVisible()) await frame.getByRole("button", { name: "切换画布" }).click();
                    const more = frame.getByRole("button", { name: "画布操作：另一张画布" });
                    await more.focus();
                    await more.press("Enter");
                    await frame.getByRole("menuitem", { name: "删除画布", exact: true }).click();
                    const dialog = frame.getByRole("dialog", { name: "删除画布？" });
                    await dialog.getByText(/其他成员尚未保存的草稿无法自动恢复/).waitFor();
                    return dialog;
                };
                let deleteOtherDialog = await requestOtherDeletion();
                otherCanvas = { ...otherCanvas, revision: 2 };
                await deleteOtherDialog.getByRole("button", { name: "删除", exact: true }).click();
                await deleteOtherDialog.getByRole("alert").filter({ hasText: "画布已被其他成员修改" }).waitFor();
                assert.equal(otherDeleted, false);
                await deleteOtherDialog.getByRole("button", { name: "取消", exact: true }).click();
                deleteOtherDialog = await requestOtherDeletion();
                await frame.locator("[data-canvas-editor]").evaluate(async () => {
                    await new Promise((resolve) => {
                        void navigator.locks.request("team-canvas-draft:team-fixture:member-admin:fixture-other", { ifAvailable: true }, (lock) => {
                            if (!lock) throw new Error("fixture lock unavailable");
                            return new Promise((release) => { window.releaseOtherCanvasLock = release; resolve(); });
                        });
                    });
                });
                await deleteOtherDialog.getByRole("button", { name: "删除", exact: true }).click();
                await deleteOtherDialog.getByRole("alert").filter({ hasText: "已在另一个标签页编辑" }).waitFor();
                assert.equal(otherDeleteAttempts, 1);
                await frame.locator("[data-canvas-editor]").evaluate(async () => {
                    window.releaseOtherCanvasLock();
                    const { APP_STATE_STORE_NAME, localForageInstance } = await import("/src/lib/localforage-storage.ts");
                    await localForageInstance(APP_STATE_STORE_NAME).setItem("team-generation-intent:team-fixture:member-admin:fixture-other", { operationId: "fixture-operation" });
                });
                await deleteOtherDialog.getByRole("button", { name: "删除", exact: true }).click();
                await deleteOtherDialog.getByRole("alert").filter({ hasText: "未处理的本地草稿或操作" }).waitFor();
                assert.equal(otherDeleteAttempts, 1);
                await frame.locator("[data-canvas-editor]").evaluate(async () => {
                    const { APP_STATE_STORE_NAME, localForageInstance } = await import("/src/lib/localforage-storage.ts");
                    await localForageInstance(APP_STATE_STORE_NAME).removeItem("team-generation-intent:team-fixture:member-admin:fixture-other");
                });
                await deleteOtherDialog.getByRole("button", { name: "删除", exact: true }).click();
                await deleteOtherDialog.waitFor({ state: "hidden" });
                await frame.getByRole("alert").filter({ hasText: "画布已删除" }).waitFor();
                assert.equal(otherDeleted, true);
                assert.equal(otherDeleteAttempts, 2);
                await frame.getByRole("button", { name: "打开画布菜单" }).click();
                await frame.getByRole("menuitem", { name: "删除当前画布" }).click();
                const deleted = page.waitForResponse(response => response.request().method() === "DELETE" && new URL(response.url()).pathname === "/api/team/canvases/fixture-canvas" && response.ok());
                await frame.getByRole("dialog").getByRole("button", { name: "删除", exact: true }).click();
                await deleted;
                await page.locator('iframe[title="团队画布"]').waitFor({ state: "detached", timeout: 10000 });
                assert.equal(deletedCanvas, true);
                assert.equal(commits.length, 0);
            } else if (role === "editor") {
                await frame.getByRole("button", { name: /^打开素材空间/ }).click();
                await frame.getByRole("button", { name: /^团队素材库/ }).waitFor();
                assert.equal(await frame.getByRole("button", { name: /^个人资产库/ }).count(), 0);
                await frame.getByRole("button", { name: "收起素材空间" }).first().click();
                await frame.getByTitle("点击修改画布名称").click();
                await frame.getByLabel("画布名称", { exact: true }).fill("团队新名称");
                await frame.getByLabel("画布名称", { exact: true }).press("Enter");
                await page.waitForResponse(response => response.request().method() === "PUT" && new URL(response.url()).pathname === "/api/team/canvases/fixture-canvas" && response.status() === 200);
                assert.equal(canvas.title, "团队新名称");
                await frame.getByRole("button", { name: "切换画布" }).click();
                await frame.getByRole("button", { name: "新建画布" }).click();
                await creationRequest;
                assert.equal(await frame.locator("main[aria-busy]").getAttribute("aria-busy"), "true");
                assert.equal(await frame.locator("main[aria-busy]").getAttribute("inert"), "");
                const editorFrame = await (await page.locator('iframe[title="团队画布"]').elementHandle()).contentFrame();
                await Promise.all([editorFrame.waitForNavigation({ waitUntil: "domcontentloaded" }), editorFrame.evaluate(() => window.location.reload())]);
                releaseCreation();
                await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
                await frame.getByRole("button", { name: "切换画布" }).click();
                await frame.getByRole("button", { name: "新建画布" }).click();
                await frame.getByText("未命名画布", { exact: true }).first().waitFor({ timeout: 60000 });
                assert.deepEqual(creationIds, [createdCanvas.id, createdCanvas.id]);
                assert.equal(await frame.locator("[data-canvas-editor]").evaluate(() => Object.keys(sessionStorage).some((key) => key.startsWith("team-canvas-create:"))), false);
            } else {
                await frame.getByRole("button", { name: "打开画布菜单" }).click();
                assert.equal(await frame.getByRole("menuitem", { name: "导入画布", exact: true }).count(), 0);
                await frame.getByRole("button", { name: "打开画布菜单" }).click();
                assert.equal(await frame.getByTitle("点击修改画布名称").count(), 0);
                assert.equal(await frame.getByRole("button", { name: "自动整理节点" }).count(), 0);
                await frame.locator('[data-node-id="text-one"]').hover();
                assert.equal(await frame.getByRole("button", { name: "删除节点" }).count(), 0);
                await frame.locator("[data-canvas-readonly]").press("Delete");
                assert.equal(commits.length, 0);
                assert.equal(await frame.locator('[data-node-id="viewer-child"]').count(), 0);
                await frame.getByRole("button", { name: "展开背板" }).click();
                await frame.getByText("背板里的文字", { exact: true }).waitFor();
                assert.equal(commits.length, 0);
                await frame.locator('button[aria-label="折叠背板"]').click();
                assert.equal(await frame.locator('[data-node-id="viewer-child"]').count(), 0);
                await frame.getByRole("alert").locator(".ant-alert-close-icon").click();
                await frame.getByRole("alert").waitFor({ state: "hidden" });
                await frame.getByRole("button", { name: "工作流", exact: true }).click();
                await frame.getByRole("button", { name: "查看工作流：团队示例流程" }).click();
                assert.equal(await frame.getByLabel("编辑工作流名称").isDisabled(), true);
                assert.equal(await frame.getByRole("button", { name: "保存", exact: true }).count(), 0);
                await frame.getByRole("button", { name: "关闭工作流设定" }).click();
                assert.equal(commits.length, 0);
                assert.equal(calls.some(call => /^(POST|PUT|PATCH|DELETE) \/api\/team\/canvas-workflows/.test(call)), false);
                canvas = { ...canvas, title: "其他成员更新", revision: 2 };
                await frame.getByText("其他成员更新", { exact: true }).first().waitFor({ timeout: 15000 });
                assert.equal(commits.length, 0);
            }
            assert.ok(calls.some(call => call === "GET /api/team/canvases/fixture-canvas"));
            assert.ok(calls.every(call => call.includes(" /api/team/")));
            assert.deepEqual(errors, []);
        } catch (error) {
            console.error({ calls, errors, page: (await page.locator("body").innerText()).slice(0, 1500), frame: await page.locator('iframe[title="团队画布"]').count() ? (await page.frameLocator('iframe[title="团队画布"]').locator("body").innerText()).slice(0, 1500) : "" });
            throw error;
        } finally {
            releaseCreation();
            await context.close();
            await browser.close();
        }
    });
}

for (const [role, entry] of [["editor", "dashboard"], ["viewer", "dashboard"], ["editor", "direct"]]) {
    test(`团队完整画布菜单允许 ${role} 从 ${entry} 切换并限制非当前项操作`, { skip: origin !== "http://127.0.0.1:4318", timeout: 150000 }, async () => {
        const browser = await chromium.launch({ headless: true });
        const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
        const page = await context.newPage();
        page.setDefaultTimeout(20000);
        const calls = [];
        const unexpected = [];
        const errors = [];
        const submitted = [];
        let releaseCopy;
        let copyStarted;
        const copyGate = new Promise(resolve => { releaseCopy = resolve; });
        const copyRequest = new Promise(resolve => { copyStarted = resolve; });
        let releaseSwitch;
        let switchStarted;
        const switchGate = new Promise(resolve => { releaseSwitch = resolve; });
        const switchRequest = new Promise(resolve => { switchStarted = resolve; });
        const member = { id: `menu-${role}`, teamId: "menu-team", login: "fixture", displayName: "测试成员", role, active: true };
        const source = {
            id: "menu-source", title: "团队画布", revision: 1, createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z",
            nodes: [
                { id: "source-text", type: "text", title: "源画布内容", position: { x: 50, y: 50 }, width: 240, height: 160, metadata: { content: "源内容" } },
                { id: "viewer-frame", type: "frame", title: "折叠背板", position: { x: 400, y: 80 }, width: 240, height: 144, metadata: { frame: { collapsed: true, expandedWidth: 500, expandedHeight: 300 } } },
                { id: "viewer-child", parentId: "viewer-frame", type: "text", title: "背板里的文字", position: { x: 430, y: 140 }, width: 200, height: 120, metadata: { content: "只读内容" } },
            ],
            connections: [],
        };
        const other = {
            id: "menu-other", title: "其他画布", revision: 2, createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z",
            nodes: [{ id: "other-text", type: "text", title: "其他画布内容", position: { x: 80, y: 80 }, width: 240, height: 160, metadata: { content: "复制的文字", status: "success", taskId: "fixture-task", taskStatus: "succeeded", taskClientOperationId: "fixture-operation", generationSubmissionState: "accepted" } }],
            connections: [],
        };
        const documents = new Map([[source.id, source], [other.id, other]]);
        page.on("pageerror", error => errors.push(error.message));
        await context.route("**/*", async route => {
            const request = route.request();
            const url = new URL(request.url());
            if (url.origin !== origin) return route.abort();
            if (!url.pathname.startsWith("/api/")) return route.continue();
            calls.push(`${request.method()} ${url.pathname}`);
            const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
            if (entry === "direct" && url.pathname === "/api/team/account/me") {
                return reply({ user: { id: "fixture-owner", active: true }, teams: [{ teamId: member.teamId, active: true }] });
            }
            if (entry === "direct" && url.pathname === "/api/team/account/enter") {
                assert.equal(request.headers()["x-dxtv-account"], "fixture-owner");
                assert.equal(request.postDataJSON().teamId, member.teamId);
                return reply({ member, session: "fixture-session" });
            }
            if (url.pathname === "/api/team/login") return reply({ member, session: "fixture-session" });
            if (url.pathname === "/api/team/me") return reply(member);
            if (url.pathname === "/api/team/points/availability") return reply({ required: Number(url.searchParams.get("required")), teamBalance: 100, memberRemaining: null, available: 100 });
            if (url.pathname === "/api/team/points") return reply({ account: { balance: 100 }, events: [] });
            if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/resources", "/api/team/point-rates", "/api/team/image-point-rates", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
            if (["/api/team/models", "/api/team/text-models"].includes(url.pathname)) return reply({ models: [] });
            if (url.pathname === "/api/team/canvas-workflows") return reply({ workflows: [] });
            if (request.method() === "GET") {
                if (url.pathname === "/api/team/account/me") return route.fulfill({ status: 401, json: { code: 401, msg: "请登录账号" } });
                const background = {
                    "/api/team/assistant/status": { available: false },
                    "/api/team/assistant/sessions": { currentSessionId: null, sessions: [] },
                    "/api/team/assistant/history": { sessionId: "", turns: [] },
                    "/api/team/skills/catalog": { skills: [] },
                };
                if (Object.hasOwn(background, url.pathname)) {
                    assert.equal(request.headers().authorization, "Bearer fixture-session");
                    return reply(background[url.pathname]);
                }
            }
            if (url.pathname === "/api/team/text-generation/task/fixture-task") return route.fulfill({ status: 404, json: { code: 404, msg: "模拟任务不存在" } });
            if (url.pathname === "/api/team/canvases" && request.method() === "GET") return reply([...documents.values()]);
            if (url.pathname === "/api/team/canvases" && request.method() === "POST") {
                assert.equal(role, "editor");
                assert.equal(request.headers().authorization, "Bearer fixture-session");
                const document = request.postDataJSON().document;
                submitted.push(document);
                documents.set(document.id, { ...document, revision: 1, createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z", viewport: { x: 0, y: 0, k: 1 } });
                copyStarted();
                await copyGate;
                return reply({ id: document.id, revision: 1 });
            }
            const match = url.pathname.match(/^\/api\/team\/canvases\/([^/]+)(\/revision)?$/);
            if (match) {
                assert.equal(request.headers().authorization, "Bearer fixture-session");
                const id = decodeURIComponent(match[1]);
                const document = documents.get(id);
                if (!document) return route.fulfill({ status: 404, json: { code: 404, msg: "画布不存在" } });
                if (request.method() === "GET") {
                    if (role === "viewer" && id === "menu-other" && !match[2]) {
                        switchStarted();
                        await switchGate;
                    }
                    return reply(match[2] ? { revision: document.revision } : document);
                }
                if (request.method() === "PUT" && !match[2]) {
                    assert.equal(role, "editor");
                    const body = request.postDataJSON();
                    assert.equal(body.revision, document.revision);
                    const saved = { ...document, ...body.document, id, revision: document.revision + 1 };
                    documents.set(id, saved);
                    return reply({ document: saved });
                }
            }
            unexpected.push(`${request.method()} ${url.pathname}`);
            return route.fulfill({ status: 404, json: { code: 404, msg: "未配置的测试接口" } });
        });
        try {
            if (entry === "direct") {
                await page.goto(`${origin}/team.html?team=${member.teamId}&openCanvas=${source.id}`);
            } else {
                await page.goto(`${origin}/team.html`);
                await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
                await page.getByLabel("团队编号").fill("menu-team");
                await page.getByLabel("成员账号").fill("fixture");
                await page.getByLabel("密码").fill("fixture-password");
                await page.getByRole("button", { name: /^登\s*录$/ }).click();
                await page.getByRole("listitem").filter({ hasText: "团队画布" }).getByRole("button", { name: "打开", exact: true }).click();
            }
            const frame = page.frameLocator('iframe[title="团队画布"]');
            await frame.locator("[data-canvas-editor]").waitFor({ timeout: 90000 });
            await frame.getByText("源画布内容", { exact: true }).first().waitFor();
            await frame.locator("body").evaluate(body => {
                window.__fixtureNotices = [];
                window.__fixtureClicks = [];
                window.__fixtureRejections = [];
                window.__fixtureBusy = [];
                window.__fixtureKeys = [];
                window.addEventListener("keydown", event => {
                    const target = event.target instanceof Element ? event.target : null;
                    window.__fixtureKeys.push({ key: event.key, target: target?.tagName, canvasControl: Boolean(target?.closest("[data-canvas-no-zoom]")) });
                }, true);
                body.addEventListener("click", event => {
                    const item = event.target instanceof Element ? event.target.closest('[role="menuitem"]') : null;
                    if (item) window.__fixtureClicks.push(item.textContent?.trim());
                }, true);
                window.addEventListener("unhandledrejection", event => window.__fixtureRejections.push(String(event.reason?.message || event.reason)));
                new MutationObserver(() => {
                    const busy = body.querySelector('main[data-team-canvas]')?.getAttribute("aria-busy");
                    if (busy && window.__fixtureBusy.at(-1) !== busy) window.__fixtureBusy.push(busy);
                    for (const node of body.querySelectorAll(".ant-message-notice, .ant-message-notice-content, .ant-message-custom-content")) {
                        const text = node.textContent?.trim();
                        if (text && !window.__fixtureNotices.includes(text)) window.__fixtureNotices.push(text);
                    }
                }).observe(body, { childList: true, subtree: true, characterData: true, attributes: true, attributeFilter: ["aria-busy"] });
            });
            if (role === "viewer") {
                await frame.getByRole("button", { name: "展开背板" }).click();
                await frame.getByText("背板里的文字", { exact: true }).waitFor();
            } else {
                await frame.locator('[data-node-id="source-text"]').click();
                assert.equal(await frame.locator('[data-node-id="source-text"]').getAttribute("data-node-selected"), "true");
            }
            await frame.getByRole("button", { name: "切换画布" }).click();
            await frame.getByRole("button", { name: "其他画布", exact: true }).waitFor();
            if (role === "editor" && entry === "dashboard") {
                await frame.getByRole("button", { name: "其他画布", exact: true }).hover();
                const more = frame.getByRole("button", { name: "画布操作：其他画布" });
                const box = await more.boundingBox();
                assert.ok(box);
                await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
                await page.mouse.move(box.x + box.width / 2 + 1, box.y + box.height / 2);
                await frame.getByRole("menuitem", { name: "复制画布" }).waitFor();
                await frame.getByRole("menuitem", { name: "重命名画布" }).waitFor();
                for (const forbidden of ["删除画布", "导出画布"]) assert.equal(await frame.getByRole("menuitem", { name: forbidden }).count(), 0);
                const copyPosted = page.waitForRequest(request => request.method() === "POST" && new URL(request.url()).pathname === "/api/team/canvases", { timeout: 8000 });
                await frame.getByRole("menuitem", { name: "复制画布" }).click();
                await copyPosted;
                await copyRequest;
                await frame.locator('main[aria-busy="true"][inert]').waitFor();
                await frame.getByRole("status").filter({ hasText: "正在处理团队画布" }).click();
                assert.equal(await frame.locator('[data-node-id="source-text"]').getAttribute("data-node-selected"), "true");
                await page.keyboard.press("Delete");
                assert.deepEqual(await frame.locator("body").evaluate(() => window.__fixtureKeys.at(-1)), { key: "Delete", target: "BODY", canvasControl: false });
                assert.equal(await frame.locator('[data-node-id="source-text"]').count(), 1);
                assert.equal(documents.get(source.id).nodes.some(node => node.id === "source-text"), true);
                const titleBox = await frame.getByTitle("点击修改画布名称").boundingBox();
                assert.ok(titleBox);
                await page.mouse.click(titleBox.x + titleBox.width / 2, titleBox.y + titleBox.height / 2);
                assert.equal(await frame.getByLabel("画布名称", { exact: true }).count(), 0);
                releaseCopy();
                await frame.locator('main[aria-busy="false"]:not([inert])').waitFor();
                assert.equal(await frame.locator('[data-node-id="source-text"]').count(), 1);
                assert.equal(submitted.length, 1);
                assert.notEqual(submitted[0].id, other.id);
                assert.equal(submitted[0].title, "其他画布 副本");
                assert.equal(submitted[0].nodes[0].metadata.content, "复制的文字");
                for (const key of ["taskId", "taskStatus", "taskClientOperationId", "generationSubmissionState"]) assert.equal(submitted[0].nodes[0].metadata[key], undefined);
                const titleSaved = page.waitForResponse(response => response.request().method() === "PUT" && new URL(response.url()).pathname === "/api/team/canvases/menu-source" && response.ok());
                await frame.getByTitle("点击修改画布名称").click();
                await frame.getByLabel("画布名称", { exact: true }).fill("恢复编辑的画布");
                await frame.getByLabel("画布名称", { exact: true }).press("Enter");
                await titleSaved;
                assert.equal(documents.get(source.id).title, "恢复编辑的画布");
                if (!await frame.getByRole("button", { name: "其他画布", exact: true }).isVisible()) await frame.getByRole("button", { name: "切换画布" }).click();
                await frame.getByRole("button", { name: "其他画布 副本", exact: true }).waitFor();
                await frame.getByRole("button", { name: "其他画布", exact: true }).hover();
                const renameMenu = await frame.getByRole("button", { name: "画布操作：其他画布", exact: true }).boundingBox();
                assert.ok(renameMenu);
                await page.mouse.move(renameMenu.x + renameMenu.width / 2, renameMenu.y + renameMenu.height / 2);
                await frame.getByRole("menuitem", { name: "重命名画布" }).click();
                const renamed = page.waitForResponse(response => response.request().method() === "PUT" && new URL(response.url()).pathname === "/api/team/canvases/menu-other" && response.ok());
                await frame.getByLabel("重命名画布：其他画布").fill("其他画布新名称");
                await frame.getByLabel("重命名画布：其他画布").press("Enter");
                await renamed;
                await frame.getByRole("button", { name: "其他画布新名称", exact: true }).waitFor();
                assert.equal(documents.get(other.id).title, "其他画布新名称");
                assert.equal(documents.get(source.id).title, "恢复编辑的画布");
            } else if (role === "viewer") {
                assert.equal(await frame.getByRole("button", { name: "画布操作：其他画布" }).count(), 0);
                assert.equal(await frame.getByRole("menuitem", { name: "复制画布" }).count(), 0);
            }
            const targetRequested = role === "viewer" ? page.waitForRequest(request => request.method() === "GET" && new URL(request.url()).pathname === "/api/team/canvases/menu-other", { timeout: 15000 }) : undefined;
            const originalFrame = await page.locator('iframe[title="团队画布"]').elementHandle();
            await frame.getByRole("button", { name: documents.get(other.id).title, exact: true }).click();
            if (targetRequested) {
                await targetRequested;
                await switchRequest;
                await frame.locator('main[aria-busy="true"][inert]').waitFor();
                await frame.getByRole("status").filter({ hasText: "正在处理团队画布" }).waitFor();
                await page.keyboard.press("Delete");
                assert.equal(await frame.locator('[data-node-id="source-text"]').count(), 1);
                releaseSwitch();
            }
            await frame.getByText("其他画布内容", { exact: true }).first().waitFor({ timeout: 60000 });
            await frame.locator('main[aria-busy="false"]:not([inert])').waitFor();
            assert.ok(await originalFrame.evaluate(el => el === document.querySelector('iframe[title="团队画布"]')));
            if (entry === "direct") {
                assert.equal(new URL(page.url()).searchParams.get("openCanvas"), other.id);
                await page.reload();
                await frame.getByText("其他画布内容", { exact: true }).first().waitFor();
            }
            assert.ok(calls.includes("GET /api/team/canvases/menu-other"));
            if (role === "viewer") assert.ok(calls.every(call => call.startsWith("GET ") || call === "POST /api/team/login"));
            assert.ok(calls.every(call => call.includes(" /api/team/")));
            assert.deepEqual(unexpected, []);
            assert.deepEqual(errors, []);
        } catch (error) {
            const framePresent = await page.locator('iframe[title="团队画布"]').count();
            console.error({ calls, unexpected, errors, submitted: submitted.map(item => ({ id: item.id, title: item.title })), diagnostics: framePresent ? await page.frameLocator('iframe[title="团队画布"]').locator("body").evaluate(async () => ({ notices: window.__fixtureNotices || [], clicks: window.__fixtureClicks || [], rejections: window.__fixtureRejections || [], busy: window.__fixtureBusy || [], locks: JSON.stringify(await navigator.locks.query()) })) : null, frame: framePresent ? (await page.frameLocator('iframe[title="团队画布"]').locator("body").innerText()).slice(0, 1500) : "" });
            throw error;
        } finally {
            releaseCopy();
            releaseSwitch();
            await context.close();
            await browser.close();
        }
    });
}
