import { after, before, test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.POINT_RATES_VITE_URL;
let browser;
before(async () => { if (origin) browser = await chromium.launch({ headless: true }); });
after(async () => { await browser?.close(); });

for (const role of ["editor", "viewer"]) {
    test(`团队画布编辑和历史 ${role}`, { skip: !origin, timeout: 60000 }, async () => {
        const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
        page.setDefaultTimeout(8000);
        const errors = [], commits = [], calls = [];
        let canvas = { id: "editing-canvas", title: "编辑验收", revision: 1, nodes: [
            { id: "source", type: "text", title: "起点", position: { x: 60, y: 80 }, width: 240, height: 160, metadata: { content: "角色设定" } },
            { id: "image", type: "image", title: "参考", position: { x: 440, y: 80 }, width: 240, height: 160, metadata: { status: "success", storageKey: "resource:owned-image" } },
        ], connections: [] };
        const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=", "base64");
        page.on("pageerror", error => errors.push(error.message));
        try {
            await page.route(origin + "/api/**", async route => {
                const request = route.request(), path = new URL(request.url()).pathname;
                calls.push(`${request.method()} ${path}`);
                const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
                if (path === "/api/team/login") return reply({ member: { id: "editing-member", teamId: "editing-team", login: "fixture", displayName: "测试成员", role, active: true }, session: "fixture-session" });
                if (path === "/api/team/points") return reply({ account: { balance: 500 }, events: [] });
                if (path === "/api/team/points/usage" || path === "/api/team/projects" || path === "/api/team/assets" || path === "/api/team/resources") return reply([]);
                if (path === "/api/team/point-rates") return reply([{ modelKey: "fixture::video", resolution: "720p", pointsPerSecond: 27 }]);
                if (path === "/api/team/image-point-rates") return reply([{ modelKey: "fixture::image", size: "1024x1024", quality: "standard", pointsPerImage: 8 }]);
                if (path === "/api/team/audio-point-rates") return reply([{ modelKey: "fixture::speech", voice: "alloy", format: "wav", pointsPerThousand: 1000 }]);
                if (path === "/api/team/canvases") return reply([canvas]);
                if (path === "/api/team/canvases/editing-canvas/revision") return reply({ revision: canvas.revision });
                if (path === "/api/team/canvases/editing-canvas" && request.method() === "GET") return reply(canvas);
                if (path === "/api/team/canvases/editing-canvas" && request.method() === "PUT") {
                    assert.equal(role, "editor");
                    const body = request.postDataJSON();
                    assert.equal(body.revision, canvas.revision);
                    commits.push(body);
                    canvas = { ...canvas, ...body.document, revision: canvas.revision + 1 };
                    return reply({ document: canvas });
                }
                if (path === "/api/team/resources/owned-image/file") return route.fulfill({ status: 200, contentType: "image/png", body: png });
                return route.fulfill({ status: 404, json: { code: 404, msg: "unknown fixture endpoint" } });
            });
            await page.goto(origin + "/team.html");
            await page.evaluate(async () => {
                const { configureApiRuntime } = await import("/src/services/api/request.ts");
                configureApiRuntime("/api");
            });
            await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
            await page.getByLabel("团队编号").fill("editing-team");
            await page.getByLabel("成员账号").fill("fixture");
            await page.getByLabel("密码").fill("fixture-password");
            await page.getByRole("button", { name: /^登\s*录$/ }).click();
            await page.getByRole("listitem").filter({ hasText: "编辑验收" }).getByRole("button", { name: "打开", exact: true }).click();
            await page.getByLabel("画布名称", { exact: true }).waitFor();
            const board = page.getByRole("region", { name: "团队画布概览" });
            if (role === "viewer") {
                assert.equal(await page.getByRole("toolbar", { name: "团队画布编辑操作" }).count(), 0);
                assert.equal(await board.locator(".team-canvas-port").count(), 0);
                assert.equal(await page.getByLabel("画布名称", { exact: true }).isDisabled(), true);
                assert.equal(commits.length, 0);
                return;
            }
            await board.getByRole("button", { name: "从 起点 连出", exact: true }).click();
            await board.getByRole("button", { name: "连接到 参考", exact: true }).click();
            const edge = board.getByRole("button", { name: "连线 起点 到 参考", exact: true });
            await edge.waitFor({ state: "attached" });
            await page.getByRole("button", { name: "撤销", exact: true }).click();
            assert.equal(await edge.count(), 0);
            await page.getByRole("button", { name: "重做", exact: true }).click();
            await edge.waitFor({ state: "attached" });
            await page.getByRole("button", { name: "全选节点", exact: true }).click();
            await page.getByText("已选择 2 个节点", { exact: true }).waitFor();
            const positions = () => board.locator(".team-canvas-board-node").evaluateAll(elements => elements.map(element => ({ left: parseFloat(element.style.left), top: parseFloat(element.style.top) })));
            const beforeMove = await positions();
            const handle = board.getByRole("button", { name: "画布节点 起点", exact: true });
            await handle.scrollIntoViewIfNeeded();
            const box = await handle.boundingBox();
            await page.mouse.move(box.x + 50, box.y + 30); await page.mouse.down();
            await page.mouse.move(box.x + 90, box.y + 50, { steps: 5 }); await page.mouse.up();
            const afterMove = await positions();
            for (let index = 0; index < 2; index++) { assert.equal(afterMove[index].left - beforeMove[index].left, 50); assert.equal(afterMove[index].top - beforeMove[index].top, 25); }
            await page.getByRole("button", { name: "复制所选节点", exact: true }).click();
            assert.equal(await board.locator(".team-canvas-board-node").count(), 4);
            await page.getByRole("button", { name: "删除所选节点", exact: true }).click();
            await page.getByRole("dialog").getByRole("button", { name: "删除节点", exact: true }).click();
            assert.equal(await board.locator(".team-canvas-board-node").count(), 2);
            await page.getByRole("button", { name: "撤销", exact: true }).click();
            assert.equal(await board.locator(".team-canvas-board-node").count(), 4);
            await page.getByRole("button", { name: "重做", exact: true }).click();
            await page.getByRole("button", { name: "保存画布", exact: true }).click();
            await page.getByText("画布已保存。", { exact: true }).waitFor();
            assert.equal(canvas.nodes.length, 2);
            await page.getByRole("button", { name: "撤销", exact: true }).click();
            await page.getByRole("button", { name: "保存画布", exact: true }).click();
            await page.getByText("画布已保存。", { exact: true }).waitFor();
            assert.equal(commits.at(-1).revision, 2);
            assert.equal(canvas.nodes.length, 4);
            await page.getByRole("button", { name: "添加分镜节点", exact: true }).click();
            const storyboard = page.getByRole("region", { name: /^分镜编辑 / });
            await storyboard.getByRole("button", { name: "添加镜头", exact: true }).click();
            assert.equal(await storyboard.locator('textarea[aria-label$="画面描述"]').count(), 4);
            await storyboard.locator('textarea[aria-label$="画面描述"]').first().fill("黄昏的街道");
            await storyboard.locator('textarea[aria-label$="图片提示词"]').first().fill("电影镜头");
            await storyboard.getByRole("button", { name: "创建镜头图片节点", exact: true }).first().click();
            await page.getByRole("button", { name: "添加工作流节点", exact: true }).click();
            const workflow = page.getByRole("region", { name: /^工作流编辑 / });
            await workflow.getByRole("button", { name: "添加工作流步骤", exact: true }).click();
            await workflow.getByRole("button", { name: "添加工作流步骤", exact: true }).click();
            await workflow.locator('textarea[aria-label$="文字"]').first().fill("角色说明");
            const generation = workflow.locator(".team-member-node").nth(1);
            await generation.getByLabel(/步骤 .* 角色/).click();
            await page.locator(".ant-select-dropdown:visible .ant-select-item-option-content").filter({ hasText: /^生成$/ }).click();
            await generation.getByLabel(/步骤 .* 模型/).click();
            await page.locator(".ant-select-dropdown:visible .ant-select-item-option-content").filter({ hasText: /^fixture::image$/ }).click();
            await generation.getByLabel(/步骤 .* 提示词/).fill("工作流图片");
            await generation.getByLabel(/步骤 .* 上游/).click();
            await page.locator(".ant-select-dropdown:visible .ant-select-item-option-content").filter({ hasText: /^步骤 1$/ }).click();
            await generation.getByLabel(/步骤 .* 名称/).click();
            await generation.getByRole("checkbox", { name: "作为输出", exact: true }).check();
            await workflow.getByRole("button", { name: "展开为画布节点", exact: true }).click();
            await page.getByRole("button", { name: "保存画布", exact: true }).click();
            await page.getByText("画布已保存。", { exact: true }).waitFor();
            const script = canvas.nodes.find(node => node.type === "script");
            assert.equal(script.metadata.storyboard.rows.length, 4);
            assert.ok(canvas.nodes.some(node => node.id === script.metadata.storyboard.rows[0].imageNodeId && node.metadata.prompt === "电影镜头"));
            const template = canvas.nodes.find(node => node.metadata?.reusableWorkflow);
            assert.equal(template.metadata.reusableWorkflow.definition.nodes.length, 2);
            assert.equal(template.metadata.reusableWorkflow.definition.outputNodeIds.length, 1);
            assert.ok(canvas.nodes.some(node => node.title === "步骤 2" && node.metadata?.prompt === "工作流图片"));
            assert.ok(canvas.connections.some(connection => canvas.nodes.find(node => node.id === connection.fromNodeId)?.title === "步骤 1" && canvas.nodes.find(node => node.id === connection.toNodeId)?.title === "步骤 2"));
            await edge.click();
            await board.getByRole("button", { name: "删除选中连线", exact: true }).click();
            assert.equal(await edge.count(), 0);
            await page.getByRole("button", { name: "撤销", exact: true }).click();
            await edge.waitFor({ state: "attached" });
            assert.deepEqual(errors, []);
        } catch (error) {
            console.error({ calls, errors, visible: await page.locator("body").innerText() });
            throw error;
        } finally { await page.close(); }
    });
}

test("分镜提示词与镜头删除可保存、撤销和重载", { skip: !origin, timeout: 60000 }, async () => {
    const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
    page.setDefaultTimeout(8000);
    const errors = [], commits = [];
    const row = (id, shotNumber) => ({ id, shotNumber, durationSeconds: 6, plotDescription: "画面", dialogue: "台词", imageGenerationPrompt: "图片旧稿", videoMotionPrompt: "视频旧稿", imagePromptTemplateVariables: { scene: "旧图" }, videoPromptTemplateVariables: { motion: "旧视频" }, assetBindings: [] });
    let canvas = { id: "storyboard-canvas", title: "分镜保存测试", revision: 1, nodes: [
        { id: "script", type: "script", title: "分镜", position: { x: 40, y: 40 }, width: 240, height: 160, metadata: { storyboard: { rows: [row("one", 1), row("two", 2)], visibleColumns: [], referenceNodeIds: [] } } },
        { id: "source", type: "text", title: "来源", position: { x: 350, y: 40 }, width: 240, height: 160, metadata: { content: "文字" } },
        { id: "target", type: "text", title: "目标", position: { x: 650, y: 40 }, width: 240, height: 160, metadata: { content: "文字" } },
    ], connections: [
        { id: "output", fromNodeId: "script", toNodeId: "target", fromHandleId: "row:one" },
        { id: "input", fromNodeId: "source", toNodeId: "script", toHandleId: "row:one" },
        { id: "tagged", fromNodeId: "script", toNodeId: "target", storyboardRowId: "one" },
        { id: "remaining", fromNodeId: "script", toNodeId: "target", fromHandleId: "row:two" },
        { id: "unrelated", fromNodeId: "source", toNodeId: "target", storyboardRowId: "one" },
    ] };
    page.on("pageerror", error => errors.push(error.message));
    try {
        await page.route(origin + "/api/**", async route => {
            const request = route.request(), path = new URL(request.url()).pathname;
            const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
            if (path === "/api/team/login") return reply({ member: { id: "story-member", teamId: "story-team", login: "fixture", displayName: "测试成员", role: "editor", active: true }, session: "fixture-session" });
            if (path === "/api/team/points") return reply({ account: { balance: 100 }, events: [] });
            if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/resources", "/api/team/point-rates", "/api/team/image-point-rates", "/api/team/audio-point-rates"].includes(path)) return reply([]);
            if (path === "/api/team/canvases") return reply([canvas]);
            if (path === "/api/team/canvases/storyboard-canvas/revision") return reply({ revision: canvas.revision });
            if (path === "/api/team/canvases/storyboard-canvas" && request.method() === "GET") return reply(canvas);
            if (path === "/api/team/canvases/storyboard-canvas" && request.method() === "PUT") {
                const body = request.postDataJSON(), previous = canvas.nodes[0].metadata.storyboard.rows;
                const rows = body.document.nodes.find(node => node.id === "script").metadata.storyboard.rows;
                const removed = new Set(previous.filter(old => !rows.some(next => next.id === old.id)).map(old => old.id));
                const stale = rows.some(next => {
                    const old = previous.find(item => item.id === next.id);
                    return old && (old.imageGenerationPrompt !== next.imageGenerationPrompt && next.imagePromptTemplateVariables || old.videoMotionPrompt !== next.videoMotionPrompt && next.videoPromptTemplateVariables);
                });
                const dangling = body.document.connections.some(edge => ((edge.fromNodeId === "script" || edge.toNodeId === "script") && removed.has(edge.storyboardRowId)) || edge.fromNodeId === "script" && removed.has(edge.fromHandleId?.replace(/^row:/, "")) || edge.toNodeId === "script" && removed.has(edge.toHandleId?.replace(/^row:/, "")));
                if (body.revision !== canvas.revision || stale || dangling || removed.size && rows.some((item, index) => item.shotNumber !== index + 1)) return route.fulfill({ status: 400, json: { code: 400, msg: "分镜修改无效" } });
                commits.push(body);
                canvas = { ...canvas, ...body.document, revision: canvas.revision + 1 };
                return reply({ document: canvas });
            }
            return route.fulfill({ status: 404, json: { code: 404, msg: "unknown fixture endpoint" } });
        });
        const open = async (rowId = "one") => {
            await page.evaluate(async () => {
                const { configureApiRuntime } = await import("/src/services/api/request.ts");
                configureApiRuntime("/api");
            });
            await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
            await page.getByLabel("团队编号").fill("story-team");
            await page.getByLabel("成员账号").fill("fixture");
            await page.getByLabel("密码").fill("fixture-password");
            await page.getByRole("button", { name: /^登\s*录$/ }).click();
            await page.getByRole("listitem").filter({ hasText: "分镜保存测试" }).getByRole("button", { name: "打开", exact: true }).click();
            await page.getByLabel(`镜头 ${rowId} 图片提示词`).waitFor();
        };
        const save = async () => {
            await page.getByRole("button", { name: "保存画布", exact: true }).click();
            await page.getByText("画布已保存。", { exact: true }).waitFor();
        };
        await page.goto(origin + "/team.html");
        await open();
        // Undoing an unsaved prompt must restore its still-valid saved templates.
        await page.getByLabel("镜头 one 图片提示词").fill("未保存的图片稿");
        await page.getByRole("button", { name: "撤销", exact: true }).click();
        assert.equal(await page.getByLabel("镜头 one 图片提示词").inputValue(), "图片旧稿");
        assert.equal(await page.getByRole("button", { name: "保存画布", exact: true }).isDisabled(), true);
        await page.getByRole("button", { name: "重做", exact: true }).click();
        assert.equal(await page.getByLabel("镜头 one 图片提示词").inputValue(), "未保存的图片稿");
        await page.getByRole("button", { name: "撤销", exact: true }).click();
        await page.getByLabel("画布名称", { exact: true }).fill("分镜保存测试·标题");
        await save();
        assert.deepEqual(canvas.nodes[0].metadata.storyboard.rows[0].imagePromptTemplateVariables, { scene: "旧图" });
        assert.deepEqual(canvas.nodes[0].metadata.storyboard.rows[0].videoPromptTemplateVariables, { motion: "旧视频" });
        await page.getByLabel("镜头 one 图片提示词").fill("图片新稿");
        await save();
        let first = canvas.nodes[0].metadata.storyboard.rows[0];
        assert.equal(first.imageGenerationPrompt, "图片新稿");
        assert.equal(first.imagePromptTemplateVariables, undefined);
        assert.deepEqual(first.videoPromptTemplateVariables, { motion: "旧视频" });
        // A history entry from before the save cannot bring stale templates back.
        await page.getByRole("button", { name: "撤销", exact: true }).click();
        assert.equal(await page.getByLabel("镜头 one 图片提示词").inputValue(), "图片旧稿");
        await save();
        first = canvas.nodes[0].metadata.storyboard.rows[0];
        assert.equal(first.imagePromptTemplateVariables, undefined);
        assert.deepEqual(first.videoPromptTemplateVariables, { motion: "旧视频" });
        await page.getByRole("button", { name: "重做", exact: true }).click();
        assert.equal(await page.getByLabel("镜头 one 图片提示词").inputValue(), "图片新稿");
        await save();
        assert.equal(canvas.nodes[0].metadata.storyboard.rows[0].imagePromptTemplateVariables, undefined);
        await page.getByLabel("镜头 one 视频提示词").fill("视频新稿");
        await save();
        first = canvas.nodes[0].metadata.storyboard.rows[0];
        assert.equal(first.videoPromptTemplateVariables, undefined);
        const board = page.getByRole("region", { name: "分镜编辑 script" });
        await board.getByRole("button", { name: "删除镜头", exact: true }).first().click();
        assert.equal(await page.getByLabel("镜头 one 图片提示词").count(), 0);
        await page.getByRole("button", { name: "撤销", exact: true }).click();
        await page.getByLabel("镜头 one 图片提示词").waitFor();
        await page.getByRole("button", { name: "重做", exact: true }).click();
        await save();
        assert.deepEqual(canvas.nodes[0].metadata.storyboard.rows.map(item => [item.id, item.shotNumber]), [["two", 1]]);
        assert.deepEqual(canvas.connections.map(edge => edge.id), ["remaining", "unrelated"]);
        assert.equal(commits.length, 6);
        await page.reload();
        await open("two");
        await page.getByLabel("镜头 two 图片提示词").waitFor();
        assert.deepEqual(errors, []);
    } finally { await page.close(); }
});
