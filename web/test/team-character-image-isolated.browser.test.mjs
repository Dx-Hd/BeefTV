import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, realpath, rm } from "node:fs/promises";
import { createServer as createNetServer } from "node:net";
import { tmpdir } from "node:os";
import { basename, dirname, isAbsolute, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import react from "@vitejs/plugin-react";
import { chromium } from "playwright";
import { createServer } from "vite";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");

for (const count of [1, 2]) test(`团队画布角色图片 ${count === 1 ? "单任务" : "批量"}按保存的连线报价，并恢复丢失的原操作回执`, { timeout: 180_000 }, async () => {
    const prefix = "beeftv-character-image-browser-";
    const temporaryRoot = await realpath(tmpdir());
    const sandbox = await mkdtemp(join(temporaryRoot, prefix));
    let vite;
    let browser;
    try {
        const port = await new Promise((done, fail) => {
            const probe = createNetServer().once("error", fail).listen(0, "127.0.0.1", () => {
                const { port } = probe.address();
                probe.close(() => done(port));
            });
        });
        vite = await createServer({
            root, configFile: false, envFile: false, envPrefix: "SYNTHETIC_FIXTURE_", publicDir: false,
            cacheDir: join(sandbox, "vite-cache"), plugins: [react()],
            resolve: { alias: { "@": join(root, "src") } },
            define: { __APP_VERSION__: '"fixture"', __APP_CHANGELOG__: '""', __BEEFTV_HEAVY_MEDIA_ENABLED__: "false", "import.meta.env.VITE_CANVAS_LOCAL_MODE": '"true"', "import.meta.env.VITE_CANVAS_BACKEND_URL": '"/api"' },
            server: { host: "127.0.0.1", port, strictPort: true, hmr: false, watch: { ignored: ["**/*"] } }, logLevel: "silent",
        });
        await vite.listen();
        const address = vite.httpServer?.address();
        if (!address || typeof address === "string") throw new Error("隔离前端服务没有监听回环地址");
        const origin = `http://127.0.0.1:${address.port}`;
        browser = await chromium.launch({ headless: true, args: ["--disable-background-networking", "--disable-component-update", "--no-first-run"] });
        const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, serviceWorkers: "block" });
        const page = await context.newPage();
        page.setDefaultTimeout(20000);
        const errors = [];
        const calls = [];
        const quotes = [];
        const submissions = [];
        const member = { id: "member", teamId: "team", login: "fixture", displayName: "测试成员", role: "editor", active: true };
        const now = "2026-01-01T00:00:00.000Z";
        const prompt = "@[node:role-b] 遇到 @角色1 和 @图片1";
        const effectivePrompt = "@图片3 遇到 @图片2 和 @图片1\n\n@图片2 林岚的角色设定\n\n@图片3 程舟的角色设定";
        const fingerprint = "a".repeat(64);
        let canvas = {
            id: "canvas", title: "角色图片画布", revision: 1, createdAt: now, updatedAt: now,
            nodes: [
                { id: "role-a", type: "text", title: "林岚", position: { x: 20, y: 30 }, width: 180, height: 140, metadata: { workflowKind: "character", characterAssetId: "character-a", characterVersionPolicy: "current", characterName: "林岚" } },
                { id: "role-b", type: "text", title: "程舟", position: { x: 20, y: 220 }, width: 180, height: 140, metadata: { workflowKind: "character", characterAssetId: "character-b", characterVersionPolicy: "pinned", characterVersionId: "version-b", characterName: "程舟" } },
                { id: "plain", type: "image", title: "普通参考图", position: { x: 20, y: 410 }, width: 180, height: 140, metadata: { content: "/api/team/resources/plain/file", storageKey: "resource:plain", status: "success" } },
                { id: "target", type: "image", title: "图片生成", position: { x: 350, y: 120 }, width: 300, height: 240, metadata: { composerContent: prompt, prompt, model: "fixture::image", count } },
            ],
            connections: ["role-a", "role-b", "plain"].map((id) => ({ id: `edge-${id}`, fromNodeId: id, toNodeId: "target" })),
        };
        let rejectQuote = true;
        let charges;
        let accepted = 0;
        page.on("pageerror", (error) => errors.push(error.message));
        await context.route("**/*", async (route) => {
            const request = route.request();
            const url = new URL(request.url());
            if (url.origin !== origin) return route.abort();
            if (!url.pathname.startsWith("/api/")) return route.continue();
            calls.push(`${request.method()} ${url.pathname}`);
            const reply = (data) => route.fulfill({ json: { code: 0, data, msg: "ok" } });
            if (url.pathname === "/api/team/login") return reply({ member, session: "fixture-session" });
            if (url.pathname === "/api/team/me") return reply(member);
            if (url.pathname === "/api/team/points") return reply({ account: { balance: 100 }, events: [] });
            if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/resources", "/api/team/point-rates", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
            if (url.pathname === "/api/team/models") return reply({ models: [{ modelKey: "fixture::image", displayName: "测试图片模型", capability: "image", protocol: "openai" }] });
            if (url.pathname === "/api/team/text-models") return reply({ models: [] });
            if (url.pathname === "/api/team/generation/capabilities") return reply({ batch: true, advancedImage: true });
            if (url.pathname === "/api/team/image-point-rates") return reply([{ modelKey: "fixture::image", size: "1024x1024", quality: "standard", pointsPerImage: 8, allowReferenceImage: true }]);
            if (url.pathname === "/api/team/resources/plain/file") return route.fulfill({ contentType: "image/png", body: Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO7cpssAAAAASUVORK5CYII=", "base64") });
            if (url.pathname === "/api/team/canvases") return reply([canvas]);
            if (url.pathname === "/api/team/canvases/canvas/revision") return reply({ revision: canvas.revision });
            if (url.pathname === "/api/team/canvases/canvas" && request.method() === "GET") return reply(canvas);
            if (url.pathname === "/api/team/canvases/canvas" && request.method() === "PUT") {
                const body = request.postDataJSON();
                if (body.revision !== canvas.revision) return route.fulfill({ status: 409, json: { code: 409, msg: "画布版本已变化" } });
                canvas = { ...canvas, ...body.document, revision: canvas.revision + 1 };
                return reply({ document: canvas });
            }
            if (url.pathname === "/api/team/generation/quote" || url.pathname === "/api/team/generation/batch/quote") {
                const body = request.postDataJSON();
                const nodeId = body.nodeId || body.items?.[0]?.nodeId;
                quotes.push({ body, nodeId, canvas: structuredClone(canvas), auth: request.headers().authorization });
                const quote = { canvasId: "canvas", nodeId, canvasRevision: canvas.revision, configRevision: 4, referenceNodeIds: ["plain", "role-a", "role-b"], promptFingerprint: fingerprint, effectivePrompt, pricing: { rateRevision: 5, modelKey: "fixture::image", kind: "image", resolution: "1024x1024", durationMs: 0, points: 8, pointsPerSecond: 0, referenceImages: rejectQuote ? 2 : 3 } };
                if (url.pathname.includes("/batch/")) return reply({ canvasId: "canvas", canvasRevision: canvas.revision, items: [{ count, quote }], totalPoints: count * 8, totalTasks: count });
                return reply(quote);
            }
            if (url.pathname === "/api/team/generation/submit" || url.pathname === "/api/team/generation/batch/submit") {
                const body = request.postDataJSON();
                submissions.push({ body, auth: request.headers().authorization });
                if (charges) return reply(count === 1 ? { charge: charges[0], replayed: true } : { charges, points: count * 8, replayed: true });
                accepted++;
                const nodeId = body.nodeId || body.items?.[0]?.nodeId;
                const source = canvas.nodes.find((node) => node.id === nodeId);
                const copies = Array.from({ length: count }, (_, index) => ({ ...structuredClone(source), id: index ? `${nodeId}-copy-${index}` : nodeId, metadata: { ...source.metadata, taskId: `task-${index}`, status: "loading", taskStatus: "running" } }));
                charges = copies.map((node, index) => ({ id: `charge-${index}`, memberId: "member", canvasId: "canvas", nodeId: node.id, taskId: `task-${index}`, status: "reserved", kind: "image", modelKey: "fixture::image", points: 8 }));
                canvas = { ...canvas, revision: canvas.revision + 1, nodes: [...canvas.nodes.filter((node) => node.id !== nodeId), ...copies] };
                return route.abort("connectionreset");
            }
            if (url.pathname.startsWith("/api/team/generation/task/")) return reply({ charge: charges?.find((item) => url.pathname.endsWith(`/${item.taskId}`)), taskStatus: "running", progress: 10, outcome: { phase: "running", regenerate: "blocked", reason: "task_running" } });
            return route.fulfill({ status: 404, json: { code: 404, msg: "未配置的测试接口" } });
        });
        try {
            await page.goto(`${origin}/team.html`, { waitUntil: "domcontentloaded", timeout: 60000 });
            await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
            await page.getByLabel("团队编号").fill("team");
            await page.getByLabel("成员账号").fill("fixture");
            await page.getByLabel("密码").fill("fixture-password");
            await page.getByRole("button", { name: /^登\s*录$/ }).click();
            await page.getByRole("listitem").filter({ hasText: "角色图片画布" }).getByRole("button", { name: "打开", exact: true }).click();
            const frame = page.frameLocator('iframe[title="团队画布"]');
            await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
            await frame.locator('[data-node-id="target"]').click();
            await frame.getByRole("textbox", { name: "图片提示词" }).waitFor();
            await frame.getByRole("button", { name: "生成", exact: true }).click();
            const badQuote = frame.getByRole("dialog").filter({ hasText: "团队生成提示" });
            await badQuote.getByText(/团队角色报价.*参考图片数量不一致/).waitFor({ state: "visible" });
            assert.equal(submissions.length, 0);
            await badQuote.getByRole("button", { name: "知道了" }).click();
            rejectQuote = false;
            await frame.getByRole("button", { name: "生成", exact: true }).click();
            const confirmation = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
            await confirmation.getByText(new RegExp(`本次生成 ${count} 项，预计使用 ${count * 8} 积分`)).waitFor();
            await confirmation.getByText(effectivePrompt, { exact: true }).waitFor();
            await confirmation.getByRole("button", { name: "取消", exact: true }).click();
            assert.equal(submissions.length, 0);
            await frame.getByRole("button", { name: "生成", exact: true }).click();
            await confirmation.getByText(effectivePrompt, { exact: true }).waitFor();
            await confirmation.getByRole("button", { name: "确认生成", exact: true }).click();
            const uncertain = frame.getByRole("dialog").filter({ hasText: "团队生成提示" });
            await uncertain.getByText(/生成结果尚未确认.*暂勿重新生成/).waitFor();
            assert.equal(submissions.length, 1);
            await uncertain.getByRole("button", { name: "核对原操作" }).click();
            const recovery = frame.getByRole("dialog").filter({ hasText: "已核对原生成操作" });
            await recovery.getByText(/本次没有重新生成/).waitFor();
            await recovery.getByRole("button", { name: "知道了" }).click();
            await frame.locator('[data-node-status="loading"]').first().waitFor();
            assert.equal(accepted, 1);
            assert.equal(submissions.length, 2);
            assert.deepEqual(submissions[0], submissions[1]);
            assert.equal(submissions[0].auth, "Bearer fixture-session");
            assert.equal(count === 1 ? submissions[0].body.promptFingerprint : submissions[0].body.items[0].promptFingerprint, fingerprint);
            assert.equal(quotes.length, 3);
            assert(quotes.every((quote) => quote.auth === "Bearer fixture-session"));
            const first = quotes[0];
            const prepared = first.canvas.nodes.find((node) => node.id === first.nodeId);
            assert(prepared && prepared.id !== "target");
            assert.equal(prepared.metadata.composerContent, prompt);
            assert.deepEqual(first.canvas.connections.filter((edge) => edge.toNodeId === prepared.id).map((edge) => edge.fromNodeId), ["role-a", "role-b", "plain"]);
            assert.equal(first.canvas.nodes.find((node) => node.id === "role-a").metadata.characterVersionPolicy, "current");
            assert.equal(first.canvas.nodes.find((node) => node.id === "role-b").metadata.characterVersionId, "version-b");
            assert.equal(canvas.nodes.find((node) => node.id === prepared.id).metadata.taskId, "task-0");
            assert.equal(charges.length, count);
            assert.ok(quotes.every((quote) => quote.nodeId === prepared.id));
            assert.ok(calls.every((call) => call.includes(" /api/team/")));
            assert.doesNotMatch(await frame.locator("body").innerText(), /[¥￥]|API 成本|人民币/);
            assert.deepEqual(errors, []);
        } catch (error) {
            const frame = page.locator('iframe[title="团队画布"]');
            console.error({ calls, errors, quoteCount: quotes.length, submitCount: submissions.length, frame: await frame.count() ? (await page.frameLocator('iframe[title="团队画布"]').locator("body").innerText()).slice(0, 3000) : "" });
            throw error;
        } finally {
            await context.close();
        }
    } finally {
        await browser?.close();
        await vite?.close();
        const resolvedSandbox = await realpath(sandbox);
        const child = relative(temporaryRoot, resolvedSandbox);
        if (!child || isAbsolute(child) || dirname(child) !== "." || !basename(child).startsWith(prefix)) throw new Error("隔离测试目录不在预期的临时根内，未清理");
        await rm(resolvedSandbox, { recursive: true, force: true });
    }
});
