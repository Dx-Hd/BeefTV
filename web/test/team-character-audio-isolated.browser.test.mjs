import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, realpath, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import react from "@vitejs/plugin-react";
import { chromium } from "playwright";
import { createServer } from "vite";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");

test("团队角色配音按角色样本报价，丢失提交回执后只核对原操作", { timeout: 180_000 }, async () => {
    const temporary = await realpath(tmpdir());
    const sandbox = await mkdtemp(join(temporary, "beeftv-character-audio-browser-"));
    const sandboxPath = await realpath(sandbox);
    let vite, browser;
    const errors = [], requests = [];
    try {
        vite = await createServer({
            root, configFile: false, envFile: false, envPrefix: "SYNTHETIC_FIXTURE_", publicDir: false,
            cacheDir: join(sandbox, "vite-cache"), plugins: [react()], resolve: { alias: { "@": join(root, "src") } },
            define: { __APP_VERSION__: '"fixture"', __APP_CHANGELOG__: '""', __BEEFTV_HEAVY_MEDIA_ENABLED__: "false", "import.meta.env.VITE_CANVAS_LOCAL_MODE": '"true"', "import.meta.env.VITE_CANVAS_BACKEND_URL": '"/api"' },
            server: { host: "127.0.0.1", port: 0, hmr: false, watch: { ignored: ["**/*"] } }, logLevel: "silent",
        });
        await vite.listen();
        const address = vite.httpServer?.address();
        assert(address && typeof address !== "string");
        const origin = `http://127.0.0.1:${address.port}`;
        browser = await chromium.launch({ headless: true, args: ["--disable-background-networking", "--disable-component-update", "--no-first-run"] });
        const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, serviceWorkers: "block" });
        const page = await context.newPage();
        page.setDefaultTimeout(20000);
        page.on("pageerror", (error) => errors.push(error.message));
        const member = { id: "member", teamId: "team", login: "fixture", displayName: "测试成员", role: "editor", active: true };
        const prompt = "风从远处来。";
        const modelKey = "beeftv::fixture-speech";
        const fingerprint = "a".repeat(64);
        let canvas = {
            id: "canvas", title: "角色配音画布", revision: 1, createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z",
            nodes: [
                { id: "role", type: "text", title: "林岚", position: { x: 20, y: 30 }, width: 180, height: 140, metadata: { workflowKind: "character", characterAssetId: "test-role", characterVersionPolicy: "current", characterName: "林岚" } },
                { id: "target", type: "audio", title: "角色朗读", position: { x: 350, y: 100 }, width: 260, height: 160, metadata: { composerContent: prompt, prompt, model: modelKey, audioVoice: "local-choice", audioFormat: "mp3" } },
            ],
            connections: [{ id: "edge-role", fromNodeId: "role", toNodeId: "target" }],
        };
        const submissions = [];
        let charge;
        await context.route("**/*", async (route) => {
            const request = route.request();
            const url = new URL(request.url());
            if (url.origin !== origin) return route.abort();
            if (!url.pathname.startsWith("/api/")) return route.continue();
            requests.push(`${request.method()} ${url.pathname}`);
            const reply = (data) => route.fulfill({ json: { code: 0, data, msg: "ok" } });
            switch (url.pathname) {
                case "/api/team/login": return reply({ member, session: "fixture-session" });
                case "/api/team/me": return reply(member);
                case "/api/team/points": return reply({ account: { balance: 100 }, events: [] });
                case "/api/team/points/usage": case "/api/team/projects": case "/api/team/assets": case "/api/team/resources": case "/api/team/image-point-rates": case "/api/team/point-rates": return reply([]);
                case "/api/team/models": return reply({ models: [{ modelKey, displayName: "测试角色配音", capability: "audio", protocol: "openai-audio", audioOptions: { defaultVoice: "auto", defaultFormat: "mp3" } }] });
                case "/api/team/text-models": return reply({ models: [] });
                case "/api/team/generation/capabilities": return reply({ batch: true, advancedAudio: true });
                case "/api/team/audio-point-rates": return reply([{ modelKey, voice: "auto", format: "mp3", pointsPerThousand: 1000 }]);
                case "/api/team/canvases": return reply([canvas]);
                case "/api/team/canvases/canvas/revision": return reply({ revision: canvas.revision });
                case "/api/team/canvases/canvas": {
                    if (request.method() === "GET") return reply(canvas);
                    const body = request.postDataJSON();
                    assert.equal(body.revision, canvas.revision);
                    canvas = { ...canvas, ...body.document, revision: canvas.revision + 1 };
                    return reply({ document: canvas });
                }
                case "/api/team/generation/quote": {
                    const { nodeId } = request.postDataJSON();
                    const draft = canvas.nodes.find((node) => node.id === nodeId);
                    assert.equal(draft?.metadata.composerContent, prompt);
                    assert.equal(draft.metadata.audioVoice, undefined);
                    assert.deepEqual(canvas.connections.filter((edge) => edge.toNodeId === nodeId).map((edge) => edge.fromNodeId), ["role"]);
                    return reply({ canvasId: "canvas", nodeId, canvasRevision: canvas.revision, configRevision: 4, referenceNodeIds: ["role"], audioCharacter: { nodeId: "role", usesSample: true }, promptFingerprint: fingerprint, effectivePrompt: prompt, pricing: { rateRevision: 5, modelKey, kind: "audio", audioVoice: "auto", audioFormat: "mp3", referenceAudios: 1, textCharacters: 6, points: 6 } });
                }
                case "/api/team/generation/submit": {
                    const body = request.postDataJSON();
                    submissions.push(body);
                    if (charge) return reply({ charge, replayed: true });
                    charge = { id: "charge", memberId: "member", canvasId: "canvas", nodeId: body.nodeId, taskId: "task", status: "reserved", kind: "audio", modelKey, points: 6 };
                    canvas = { ...canvas, revision: canvas.revision + 1, nodes: canvas.nodes.map((node) => node.id === body.nodeId ? { ...node, metadata: { ...node.metadata, taskId: "task", status: "loading", taskStatus: "running" } } : node) };
                    return route.abort("connectionreset");
                }
                case "/api/team/generation/task/task": return reply({ charge, taskStatus: "running", progress: 10, outcome: { phase: "running", regenerate: "blocked", reason: "task_running" } });
                default: return route.fulfill({ status: 404, json: { code: 404, msg: "未配置的测试接口" } });
            }
        });
        await page.goto(`${origin}/team.html`, { waitUntil: "domcontentloaded", timeout: 60_000 });
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill("team");
        await page.getByLabel("成员账号").fill("fixture");
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        await page.getByRole("listitem").filter({ hasText: "角色配音画布" }).getByRole("button", { name: "打开", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        await frame.locator('[data-node-id="target"]').click();
        await frame.getByRole("textbox", { name: "音频提示词" }).waitFor();
        const settings = frame.getByRole("button", { name: "高级设置：角色音色" });
        await settings.click();
        await frame.getByText("使用角色「林岚」绑定的声音", { exact: true }).waitFor();
        await settings.click();
        const generate = frame.getByRole("button", { name: "生成", exact: true });
        const confirmation = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
        await generate.click();
        await confirmation.getByText(/预计使用 6 积分.*配音角色：林岚，使用角色声音样本/).waitFor();
        await confirmation.getByText(prompt, { exact: true }).waitFor();
        await confirmation.getByRole("button", { name: "取消", exact: true }).click();
        assert.equal(submissions.length, 0);
        await generate.click();
        await confirmation.getByRole("button", { name: "确认生成", exact: true }).click();
        const uncertain = frame.getByRole("dialog").filter({ hasText: "团队生成提示" });
        await uncertain.getByRole("button", { name: "核对原操作" }).click();
        const recovered = frame.getByRole("dialog").filter({ hasText: "已核对原生成操作" });
        await recovered.getByText(/本次没有重新生成/).waitFor();
        assert.equal(submissions.length, 2);
        assert.deepEqual(submissions[0], submissions[1]);
        assert.equal(submissions[0].promptFingerprint, fingerprint);
        assert(requests.every((item) => item.includes(" /api/team/")));
        assert.deepEqual(errors, []);
    } catch (error) {
        console.error({ requests, errors });
        throw error;
    } finally {
        await browser?.close();
        await vite?.close();
        const finalPath = await realpath(sandbox);
        if (finalPath !== sandboxPath || dirname(finalPath) !== temporary) throw new Error("隔离测试目录已变化");
        await rm(finalPath, { recursive: true, force: true });
    }
});
