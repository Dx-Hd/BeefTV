import { test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.TEAM_UNIFIED_FIXTURE_URL;
const hash = "a".repeat(64);
const row = (id, text) => ({ id, shotNumber: 1, durationSeconds: 5, plotDescription: text, dialogue: "", characters: [], narrativeIntent: "", viewerPOV: "", performanceBlocking: "", shotSize: "", emotion: "", lightingAndAtmosphere: "", audioEffects: "", camera: "", motion: "", timeBeats: "", imageGenerationPrompt: "", videoMotionPrompt: "", mustHave: [], optionalDetails: [], continuityOut: "", negativePrompt: "", assetBindings: [], status: "idle" });

async function fixture(role = "editor") {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1440, height: 960 } });
    const page = await context.newPage();
    page.setDefaultTimeout(20_000);
    const calls = [], errors = [], submissions = [], operations = new Map();
    const member = { id: `member-${role}`, teamId: "team", login: "fixture", displayName: "测试成员", role, active: true };
    let canvas = { id: "canvas", title: "自动分镜画布", revision: 1, createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z", nodes: [
        { id: "script", type: "script", title: "分镜脚本", position: { x: 80, y: 60 }, width: 1000, height: 620, metadata: { model: "fixture::text", prompt: "合成剧情", composerContent: "合成剧情", storyboardShotCount: "1", storyboardShotDuration: "5", storyboard: { rows: [row("old", "原始镜头")], visibleColumns: ["shotNumber", "durationSeconds", "plotDescription"], referenceNodeIds: [] } } },
        { id: "style", type: "text", title: "项目画风", position: { x: 1200, y: 60 }, width: 300, height: 240, metadata: { workflowKind: "styleboard", stylePresetId: "animation", content: "合成动画风格" } },
    ], connections: [] };
    let quoteFails = false, loseSubmit = false, loseApply = false, ready = true, quoteGate, refreshGate;
    page.on("pageerror", (error) => errors.push(error.message));
    await context.route("**/*", async (route) => {
        const request = route.request(), url = new URL(request.url());
        if (url.origin !== origin) return route.abort();
        if (!url.pathname.startsWith("/api/")) return route.continue();
        calls.push(`${request.method()} ${url.pathname}`);
        const reply = (data) => route.fulfill({ json: { code: 0, data, msg: "ok" } });
        if (url.pathname === "/api/team/login") return reply({ member, session: "fixture-session" });
        if (url.pathname === "/api/team/me") return reply(member);
        if (url.pathname === "/api/team/points") return reply({ account: { balance: 100 }, events: [] });
        if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/resources", "/api/team/point-rates", "/api/team/image-point-rates", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
        if (url.pathname === "/api/team/models") return reply({ models: [] });
        if (url.pathname === "/api/team/text-models") return reply({ models: [{ modelKey: "fixture::text", displayName: "合成文本模型", capability: "text", protocol: "chat-completion", pointsPerCall: 7, maxOutputTokens: 100, configRevision: 4, rateRevision: 5 }] });
        if (url.pathname === "/api/team/canvases") return reply([canvas]);
        if (url.pathname === "/api/team/canvases/canvas/revision") return reply({ revision: canvas.revision });
        if (url.pathname === "/api/team/canvases/canvas" && request.method() === "GET") {
            if (refreshGate?.armed) { refreshGate.entered(); await refreshGate.wait; }
            return reply(canvas).catch(() => {});
        }
        if (url.pathname === "/api/team/canvases/canvas" && request.method() === "PUT") {
            assert.equal(request.headers().authorization, "Bearer fixture-session");
            const body = request.postDataJSON();
            if (body.revision !== canvas.revision) return route.fulfill({ status: 409, json: { code: 409, msg: "画布版本冲突" } });
            if ([...operations.values()].some((op) => op.appliedRevision)) {
                const rows = body.document.nodes?.find((node) => node.id === "script")?.metadata?.storyboard?.rows || [];
                assert.notEqual(rows[0]?.id, "old", "an applied result must not be overwritten with the old snapshot");
            }
            canvas = { ...canvas, ...body.document, revision: canvas.revision + 1 };
            return reply({ document: canvas });
        }
        if (url.pathname === "/api/team/storyboard-generation/quote") {
            if (quoteFails) { quoteFails = false; return route.fulfill({ status: 503, json: { code: 503, msg: "合成报价不可用" } }); }
            const body = request.postDataJSON();
            assert.deepEqual(body, { canvasId: "canvas", nodeId: "script", modelKey: "fixture::text", maxOutputTokens: 100 });
            const script = canvas.nodes.find((node) => node.id === "script");
            assert.equal(script.metadata.composerContent, "合成剧情");
            if (quoteGate) { const gate = quoteGate; quoteGate = undefined; gate.entered(); await gate.wait; }
            return reply({ canvasId: "canvas", nodeId: "script", canvasRevision: canvas.revision, contextHash: hash, rowsHash: hash, configRevision: 4, pricing: { modelKey: "fixture::text", kind: "text", rateRevision: 5, points: 7, maxOutputTokens: 100 }, confirmation: hash }).catch(() => {});
        }
        if (url.pathname === "/api/team/storyboard-generation/submit") {
            assert.equal(role, "editor");
            assert.equal(request.headers().authorization, "Bearer fixture-session");
            const body = request.postDataJSON();
            assert.equal(body.confirmed, true); assert.equal(body.confirmedPoints, 7); assert.equal(body.canvasRevision, canvas.revision);
            submissions.push(body);
            assert.equal(operations.has(body.operationId), false, "frontend must not resubmit after an uncertain response");
            operations.set(body.operationId, { request: body, rows: JSON.stringify(canvas.nodes.find((node) => node.id === "script").metadata.storyboard.rows), appliedRevision: 0 });
            if (loseSubmit) { loseSubmit = false; return route.abort("failed"); }
            const receipt = { operationId: body.operationId, canvasId: "canvas", nodeId: "script", taskId: `task-${operations.size}`, points: 7, status: "reserved", appliedRevision: 0 };
            return reply({ receipt, replayed: false });
        }
        const match = /^\/api\/team\/storyboard-generation\/by-operation\/([^/]+)(\/apply)?$/u.exec(url.pathname);
        if (match) {
            const operationId = decodeURIComponent(match[1]), op = operations.get(operationId);
            if (!op) return route.fulfill({ status: 404, json: { code: 404, msg: "操作不存在" } });
            const receipt = { operationId, canvasId: "canvas", nodeId: "script", taskId: `task-${[...operations.keys()].indexOf(operationId) + 1}`, points: 7, status: ready ? "settled" : "reserved", appliedRevision: op.appliedRevision };
            if (!match[2]) return reply({ receipt, taskStatus: ready ? "succeeded" : "running", progress: ready ? 100 : 20, recoveryState: ready ? "received" : "sending", resultAvailable: ready, ...(ready ? { resultText: '{"rows":[{"durationSeconds":5,"plotDescription":"模型生成镜头"}]}' } : {}) });
            const body = request.postDataJSON();
            assert.equal(body.canvasRevision, canvas.revision);
            if (op.appliedRevision) return reply({ receipt, replayed: true });
            const script = canvas.nodes.find((node) => node.id === "script");
            if (JSON.stringify(script.metadata.storyboard.rows) !== op.rows) return route.fulfill({ status: 409, json: { code: 409, msg: "画布内容已变化", reason: "team_generation_changed" } });
            canvas = { ...canvas, revision: canvas.revision + 1, nodes: canvas.nodes.map((node) => node.id !== "script" ? node : { ...node, metadata: { ...node.metadata, storyboard: { ...node.metadata.storyboard, rows: [row(`generated-${operations.size}`, "模型生成镜头")] } } }) };
            op.appliedRevision = canvas.revision;
            if (refreshGate) refreshGate.armed = true;
            if (loseApply) { loseApply = false; return route.abort("failed"); }
            return reply({ receipt: { ...receipt, appliedRevision: op.appliedRevision }, replayed: false });
        }
        return route.fulfill({ status: 404, json: { code: 404, msg: "未配置的测试接口" } });
    });
    return {
        browser, context, page, calls, errors, submissions, operations,
        get canvas() { return canvas; },
        failQuote() { quoteFails = true; },
        loseSubmit() { loseSubmit = true; },
        loseApply() { loseApply = true; },
        setReady(value) { ready = value; },
        deferQuote() {
            let release, entered;
            const wait = new Promise((resolve) => { release = resolve; });
            const reached = new Promise((resolve) => { entered = resolve; });
            quoteGate = { entered, wait };
            return { reached, release };
        },
        deferRefresh() {
            let release, entered;
            const wait = new Promise((resolve) => { release = resolve; });
            const reached = new Promise((resolve) => { entered = resolve; });
            refreshGate = { entered, wait, armed: false };
            return { reached, release: () => { refreshGate = undefined; release(); } };
        },
    };
}

async function openCanvas(f) {
    await f.page.goto(`${origin}/team.html`);
    await f.page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
    await f.page.getByLabel("团队编号").fill("team");
    await f.page.getByLabel("成员账号").fill("fixture");
    await f.page.getByLabel("密码").fill("fixture-password");
    await f.page.getByRole("button", { name: /^登\s*录$/ }).click();
    await f.page.getByRole("listitem").filter({ hasText: "自动分镜画布" }).getByRole("button", { name: "打开", exact: true }).click();
    const frame = f.page.frameLocator('iframe[title="团队画布"]');
    await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60_000 });
    await frame.getByRole("textbox", { name: "分镜剧情与项目设定" }).waitFor();
    return frame;
}

async function startGeneration(frame) {
    await frame.locator('[data-node-id="script"] .ant-btn-circle').last().click();
}

async function closeFixture(f) { await f.context.close(); await f.browser.close(); }

test("自动分镜确认积分、拒绝、丢失回执恢复与后续编辑保护", { skip: !origin, timeout: 180_000 }, async () => {
    const f = await fixture();
    try {
        const frame = await openCanvas(f);
        f.failQuote();
        await startGeneration(frame);
        const warning = frame.getByRole("dialog").filter({ hasText: "团队分镜生成提示" });
        await warning.getByText("合成报价不可用", { exact: true }).waitFor({ timeout: 5000 }); await warning.getByRole("button", { name: "知道了" }).click();
        assert.equal(f.submissions.length, 0);
        await startGeneration(frame);
        const confirmation = frame.getByRole("dialog").filter({ hasText: "确认团队分镜生成" });
        await confirmation.getByText(/7 积分/).waitFor();
        await confirmation.getByRole("button", { name: "取消" }).click();
        assert.equal(f.submissions.length, 0);
        f.loseSubmit();
        await startGeneration(frame);
        await confirmation.getByText(/7 积分/).waitFor();
        await confirmation.getByRole("button", { name: "确认生成" }).click();
        const pending = frame.getByRole("dialog").filter({ hasText: "原分镜操作待核对" });
        await pending.waitFor(); await pending.getByRole("button", { name: "知道了" }).click();
        assert.equal(f.submissions.length, 1);
        await f.page.locator('iframe[title="团队画布"]').evaluate((element) => element.contentWindow.location.reload());
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60_000 });
        const restored = frame.getByRole("dialog").filter({ hasText: "已恢复原分镜操作" });
        await restored.waitFor({ timeout: 60_000 });
        await restored.getByRole("button", { name: "知道了" }).click();
        assert.equal(f.submissions.length, 1);
        assert.equal(f.canvas.nodes.find((node) => node.id === "script").metadata.storyboard.rows[0].plotDescription, "模型生成镜头");
        if (await warning.isVisible()) throw new Error(`恢复后仍有提示: ${await warning.innerText()}`);
        f.setReady(false);
        await startGeneration(frame);
        await confirmation.getByText(/7 积分/).waitFor();
        const submitted = f.page.waitForResponse((response) => response.request().method() === "POST" && new URL(response.url()).pathname === "/api/team/storyboard-generation/submit" && response.ok());
        await confirmation.getByRole("button", { name: "确认生成" }).click();
        await submitted;
        const currentRow = frame.locator('[data-node-id="script"]').getByPlaceholder("描述这一镜发生的事");
        await currentRow.fill("用户后续修改");
        f.setReady(true);
        const conflict = frame.getByRole("dialog").filter({ hasText: "原分镜结果未写入" });
        await conflict.waitFor({ timeout: 60_000 });
        await conflict.getByText(/模型生成镜头/).waitFor();
        assert.equal(await currentRow.inputValue(), "用户后续修改");
        assert.equal(f.submissions.length, 2);
        assert.ok(f.calls.every((call) => call.includes(" /api/team/")), f.calls.join("\n"));
        assert.deepEqual(f.errors, []);
    } catch (error) {
        const diagnostics = await f.page.frameLocator('iframe[title="团队画布"]').locator("body").evaluate(async () => {
            const repository = await import("/src/services/local-workspace-repository.ts");
            const store = await import("/src/stores/canvas/use-canvas-store.ts");
            const scope = await import("/src/lib/user-scope.ts");
            const journal = await import("/src/services/canvas-operation-journal.ts");
            return { status: repository.getUnconfirmedCanvasDiagnostic("canvas"), scope: scope.getActiveUserScope(), revision: store.useCanvasStore.getState().openProject("canvas")?.revision, base: store.canvasDocumentBase("canvas", scope.getActiveUserScope())?.revision, journal: journal.peekCanvasOperationJournal("canvas", scope.getActiveUserScope())?.confirmedRevision };
        }).catch(() => ({}));
        console.error({ calls: f.calls, errors: f.errors, submissions: f.submissions.length, diagnostics, frame: await f.page.locator('iframe[title="团队画布"]').count() ? (await f.page.frameLocator('iframe[title="团队画布"]').locator("body").innerText()).slice(0, 3000) : "" });
        throw error;
    } finally { await closeFixture(f); }
});

test("查看成员无法提交自动分镜", { skip: !origin, timeout: 100_000 }, async () => {
    const f = await fixture("viewer");
    try {
        const frame = await openCanvas(f);
        const prompt = frame.getByRole("textbox", { name: "分镜剧情与项目设定" });
        assert.equal(await prompt.getAttribute("contenteditable"), "false");
        await prompt.press("Control+Enter");
        assert.equal(f.submissions.length, 0);
        assert.equal(f.calls.some((call) => call.includes("storyboard-generation/quote")), false);
        assert.deepEqual(f.errors, []);
    } finally { await closeFixture(f); }
});

test("应用回执丢失后保留本地草稿且不写回旧快照", { skip: !origin, timeout: 120_000 }, async () => {
    const f = await fixture();
    try {
        const frame = await openCanvas(f);
        f.loseApply();
        await startGeneration(frame);
        const confirmation = frame.getByRole("dialog").filter({ hasText: "确认团队分镜生成" });
        await confirmation.getByText(/7 积分/).waitFor();
        await confirmation.getByRole("button", { name: "确认生成" }).click();
        const retained = frame.getByRole("dialog").filter({ hasText: "原分镜结果未写入" });
        await retained.waitFor({ timeout: 60_000 });
        await retained.getByRole("button", { name: "知道了" }).click();
        const currentRow = frame.locator('[data-node-id="script"]').getByPlaceholder("描述这一镜发生的事");
        await currentRow.fill("用户本地草稿");
        await startGeneration(frame);
        const warning = frame.getByRole("dialog").filter({ hasText: /团队分镜生成提示|原分镜操作待核对/ });
        await warning.waitFor({ timeout: 60_000 });
        assert.equal(await currentRow.inputValue(), "用户本地草稿");
        assert.notEqual(f.canvas.nodes.find((node) => node.id === "script").metadata.storyboard.rows[0].id, "old");
        assert.equal(f.submissions.length, 1);
        assert.deepEqual(f.errors, []);
    } finally { await closeFixture(f); }
});

test("应用后刷新期间切换作用域保留原操作供恢复", { skip: !origin, timeout: 120_000 }, async () => {
    const f = await fixture();
    let gate;
    try {
        const frame = await openCanvas(f);
        gate = f.deferRefresh();
        await startGeneration(frame);
        const confirmation = frame.getByRole("dialog").filter({ hasText: "确认团队分镜生成" });
        await confirmation.getByText(/7 积分/).waitFor();
        await confirmation.getByRole("button", { name: "确认生成" }).click();
        await gate.reached;
        await frame.locator("body").evaluate(async () => {
            const path = performance.getEntriesByType("resource").map((entry) => entry.name).filter((name) => name.includes("/src/lib/user-scope.ts")).at(-1);
            const scope = await import(path);
            const previous = scope.getActiveUserScope();
            scope.setActiveUserScope("synthetic-other-scope", { persist: false });
            scope.setActiveUserScope(previous, { persist: false });
        });
        gate.release();
        gate = undefined;
        const pending = await frame.locator("body").evaluate(async () => {
            const path = performance.getEntriesByType("resource").map((entry) => entry.name).filter((name) => name.includes("/src/lib/localforage-storage.ts")).at(-1);
            const storage = await import(path);
            return Boolean(await storage.localForageInstance(storage.APP_STATE_STORE_NAME).getItem(`team-storyboard-intent:${JSON.stringify(["team", "member-editor", "canvas"])}`));
        });
        assert.equal(pending, true);
        assert.equal(f.submissions.length, 1);
        assert.equal(f.canvas.nodes.find((node) => node.id === "script").metadata.storyboard.rows[0].plotDescription, "模型生成镜头");
    } finally { gate?.release(); await closeFixture(f); }
});

for (const transition of ["scope", "session", "member"]) {
    test(`报价期间切换${transition}不会提交旧会话`, { skip: !origin, timeout: 100_000 }, async () => {
        const f = await fixture();
        try {
            const frame = await openCanvas(f);
            const gate = f.deferQuote();
            const quoteFinished = f.page.waitForEvent(transition === "scope" ? "requestfailed" : "requestfinished", { predicate: (request) => new URL(request.url()).pathname === "/api/team/storyboard-generation/quote", timeout: 20_000 }).catch(() => undefined);
            await startGeneration(frame);
            await gate.reached;
            await frame.locator("body").evaluate(async (_body, kind) => {
                const moduleUrl = (path) => performance.getEntriesByType("resource").map((entry) => entry.name).filter((name) => name.includes(path)).at(-1) || path;
                if (kind === "scope") {
                    const scope = await import(moduleUrl("/src/lib/user-scope.ts"));
                    const previous = scope.getActiveUserScope();
                    if (!previous.startsWith("team-workspace-v1:")) throw new Error("test did not capture the active team scope");
                    scope.setActiveUserScope("synthetic-other-scope", { persist: false });
                    scope.setActiveUserScope(previous, { persist: false });
                } else {
                    const service = await import(moduleUrl("/src/services/team-canvas-session.ts"));
                    const previous = service.getTeamCanvasSession();
                    if (!previous) throw new Error("test did not capture the active team session");
                    service.endTeamCanvasSession(previous);
                    const auth = kind === "member" ? { ...previous.auth, member: { ...previous.auth.member, id: "member-other" } } : previous.auth;
                    service.startTeamCanvasSession(auth, previous.canvasId);
                }
            }, transition);
            gate.release();
            assert.ok(await quoteFinished, "quote did not settle after the session transition");
            assert.equal(f.submissions.length, 0);
            assert.equal(await frame.getByRole("dialog").filter({ hasText: "确认团队分镜生成" }).isVisible(), false);
            assert.deepEqual(f.errors, []);
        } catch (error) {
            console.error({ transition, calls: f.calls, errors: f.errors });
            throw error;
        } finally { await closeFixture(f); }
    });
}
