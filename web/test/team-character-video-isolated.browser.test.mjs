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

for (const { customOrder, frames } of [{ customOrder: false, frames: false }, { customOrder: true, frames: false }, { customOrder: true, frames: true }]) test(`团队画布角色视频按${frames ? "重复关键帧与自定义顺序" : customOrder ? "自定义顺序" : "连线"}报价并核对原操作`, { timeout: 180_000 }, async () => {
    const prefix = "beeftv-character-video-browser-";
    const temporaryRoot = await realpath(tmpdir());
    const sandbox = await mkdtemp(join(temporaryRoot, prefix));
    const initialSandbox = await realpath(sandbox);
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
        const prompt = "@[node:role-b] 遇到 @角色1 和 @图片1";
        const [firstRole, secondRole] = customOrder ? ["role-b", "role-a"] : ["role-a", "role-b"];
        const referenceNodeIds = ["plain", firstRole, secondRole];
        const effectivePrompt = frames
            ? "@图片4 遇到 @图片5 和 @图片1\n\n@图片5 林岚的角色设定\n\n@图片4 程舟的角色设定"
            : customOrder ? "@图片2 遇到 @图片3 和 @图片1\n\n@图片3 林岚的角色设定\n\n@图片2 程舟的角色设定"
            : "@图片3 遇到 @图片2 和 @图片1\n\n@图片2 林岚的角色设定\n\n@图片3 程舟的角色设定";
        const pointsPerSecond = frames ? 53 : customOrder ? 41 : 27;
        const points = pointsPerSecond * 5;
        const fingerprint = "a".repeat(64);
        let canvas = {
            id: "canvas", title: "角色视频画布", revision: 1, createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z",
            nodes: [
                { id: "role-a", type: "text", title: "林岚", position: { x: 20, y: 30 }, width: 180, height: 140, metadata: { workflowKind: "character", characterAssetId: "character-a", characterVersionPolicy: "current", characterName: "林岚" } },
                { id: "role-b", type: "text", title: "程舟", position: { x: 20, y: 220 }, width: 180, height: 140, metadata: { workflowKind: "character", characterAssetId: "character-b", characterVersionPolicy: "pinned", characterVersionId: "version-b", characterName: "程舟" } },
                { id: "plain", type: "image", title: "普通参考图", position: { x: 20, y: 410 }, width: 180, height: 140, metadata: { content: "/api/team/resources/plain/file", storageKey: "resource:plain", status: "success" } },
                { id: "target", type: "video", title: "视频生成", position: { x: 350, y: 120 }, width: 300, height: 240, metadata: { composerContent: prompt, prompt, model: "beeftv::fixture-video", seconds: "5", vquality: "720p", generateAudio: "false" } },
            ],
            connections: ["role-a", "role-b", "plain"].map((id) => ({ id: `edge-${id}`, fromNodeId: id, toNodeId: "target" })),
        };
        let charge;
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
            if (url.pathname === "/api/team/points") return reply({ account: { balance: 500 }, events: [] });
            if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/resources", "/api/team/image-point-rates", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
            if (url.pathname === "/api/team/models") return reply({ models: [{ modelKey: "beeftv::fixture-video", displayName: "测试视频模型", capability: "video", protocol: "video-generations-json", videoCapabilitiesVersion: "fixture-v1", capabilityConfig: { version: 1, video: { references: { maxImages: 5, maxVideos: 1, maxAudios: 1 }, duration: { selection: "range", min: 1, max: 15, step: 1, default: 5 }, ratios: ["16:9"], defaultRatio: "16:9", resolutions: ["720p"], defaultResolution: "720p", generateAudio: { supported: true, default: false }, watermark: { supported: false, default: false }, operations: ["text_to_video", "image_to_video", "reference_to_video"], defaultOperation: "text_to_video", ...(frames ? { operationFrameRoles: { reference_to_video: ["first,last,middle"] } } : {}) } } }] });
            if (url.pathname === "/api/team/text-models") return reply({ models: [] });
            if (url.pathname === "/api/team/generation/capabilities") return reply({ batch: true });
            if (url.pathname === "/api/team/point-rates") return reply([{ modelKey: "beeftv::fixture-video", resolution: "720p", pointsPerSecond: 27, allowPortrait: false, allowGenerateAudio: true, allowImageReferences: true, allowVideoReferences: true, allowAudioReferences: true }]);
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
            if (url.pathname === "/api/team/generation/quote") {
                const body = request.postDataJSON();
                const target = canvas.nodes.find((node) => node.id === body.nodeId);
                assert(target);
                assert.equal(target.metadata.composerContent, prompt);
                assert.equal(target.metadata.videoEditOperation, customOrder ? "reference_to_video" : undefined);
                assert.deepEqual(target.metadata.videoReferenceOrder, customOrder ? referenceNodeIds : undefined);
                assert.deepEqual(canvas.connections.filter((edge) => edge.toNodeId === target.id).map((edge) => edge.fromNodeId), ["role-a", "role-b", "plain"]);
                quotes.push(body);
                for (const field of ["videoStartFrameNodeId", "videoEndFrameNodeId", "videoMiddleFrameNodeId"]) assert.equal(target.metadata[field], frames ? "plain" : undefined);
                assert.equal(target.metadata.videoMiddleFrameTime, frames ? 1.5 : undefined);
                const videoFramePlan = customOrder ? { operation: "reference_to_video", frameRoles: frames ? "first,last,middle" : "", ...(frames ? { middleFrameTime: 1.5 } : {}), references: [
                    ...referenceNodeIds.flatMap((id) => (frames && id === "plain" ? ["first_frame", "last_frame", "middle_frame"] : ["reference"]).map((role) => ({ nodeId: id, kind: "image", storageKey: `resource:${id}`, role }))),
                    { nodeId: "b".repeat(64), kind: "audio", storageKey: "resource:role-voice", role: "reference" },
                ] } : undefined;
                return reply({ canvasId: "canvas", nodeId: body.nodeId, canvasRevision: canvas.revision, configRevision: 4, referenceNodeIds, videoFramePlan, promptFingerprint: fingerprint, effectivePrompt, pricing: { rateRevision: 5, modelKey: "beeftv::fixture-video", kind: "video", resolution: "720p", durationMs: 5000, generateAudio: false, points, pointsPerSecond, referenceImages: frames ? 5 : 3, referenceVideos: 0, referenceAudios: 1 } });
            }
            if (url.pathname === "/api/team/generation/submit") {
                const body = request.postDataJSON();
                submissions.push(body);
                if (charge) return reply({ charge, replayed: true });
                charge = { id: "charge", memberId: "member", canvasId: "canvas", nodeId: body.nodeId, taskId: "task", status: "reserved", kind: "video", modelKey: "beeftv::fixture-video", points };
                canvas = { ...canvas, revision: canvas.revision + 1, nodes: canvas.nodes.map((node) => node.id === body.nodeId ? { ...node, metadata: { ...node.metadata, taskId: "task", status: "loading", taskStatus: "running" } } : node) };
                return route.abort("connectionreset");
            }
            if (url.pathname === "/api/team/generation/task/task") return reply({ charge, taskStatus: "running", progress: 10, outcome: { phase: "running", regenerate: "blocked", reason: "task_running" } });
            return route.fulfill({ status: 404, json: { code: 404, msg: "未配置的测试接口" } });
        });
        try {
            await page.goto(`${origin}/team.html`);
            await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
            await page.getByLabel("团队编号").fill("team");
            await page.getByLabel("成员账号").fill("fixture");
            await page.getByLabel("密码").fill("fixture-password");
            await page.getByRole("button", { name: /^登\s*录$/ }).click();
            await page.getByRole("listitem").filter({ hasText: "角色视频画布" }).getByRole("button", { name: "打开", exact: true }).click();
            const frame = page.frameLocator('iframe[title="团队画布"]');
            await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
            await frame.locator('[data-node-id="target"]').click();
            await frame.getByRole("textbox", { name: "视频提示词" }).waitFor();
            if (customOrder) {
                await frame.getByRole("button", { name: "展开参数" }).click();
                if (frames) {
                    for (const label of ["首帧", "尾帧", "中间帧"]) {
                        await frame.getByTitle(label, { exact: true }).click();
                        await frame.getByRole("button", { name: /图片1 · 普通参考图/ }).click();
                    }
                    await frame.getByRole("spinbutton", { name: "中间帧时间（秒）" }).fill("1.5");
                }
                await frame.getByText("参考素材顺序", { exact: true }).click();
                await frame.getByRole("button", { name: "上移 程舟" }).click();
            }
            await frame.getByRole("button", { name: "生成", exact: true }).click();
            const confirmation = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
            await confirmation.getByText(new RegExp(`预计使用 ${points} 积分`)).waitFor();
            await confirmation.getByText(effectivePrompt, { exact: true }).waitFor();
            if (frames) await confirmation.getByText(/参考顺序：1\. 普通参考图（首帧），2\. 普通参考图（尾帧），3\. 普通参考图（中间帧），4\. 程舟，5\. 林岚，6\. 角色声音.*中间帧：普通参考图（1\.5 秒）/).waitFor();
            else if (customOrder) await confirmation.getByText(/参考顺序：1\. 普通参考图，2\. 程舟，3\. 林岚，4\. 角色声音/).waitFor();
            await confirmation.getByRole("button", { name: "取消", exact: true }).click();
            assert.equal(submissions.length, 0);
            await frame.getByRole("button", { name: "生成", exact: true }).click();
            await confirmation.getByRole("button", { name: "确认生成", exact: true }).click();
            const uncertain = frame.getByRole("dialog").filter({ hasText: "团队生成提示" });
            await uncertain.getByText(/生成结果尚未确认.*暂勿重新生成/).waitFor();
            await uncertain.getByRole("button", { name: "核对原操作" }).click();
            const recovery = frame.getByRole("dialog").filter({ hasText: "已核对原生成操作" });
            await recovery.getByText(/本次没有重新生成/).waitFor();
            await recovery.getByRole("button", { name: "知道了" }).click();
            assert.equal(quotes.length, 2);
            assert.equal(submissions.length, 2);
            assert.deepEqual(submissions[0], submissions[1]);
            assert.equal(submissions[0].promptFingerprint, fingerprint);
            assert.ok(calls.every((call) => call.includes(" /api/team/")));
            assert.deepEqual(errors, []);
        } catch (error) {
            const frame = page.locator('iframe[title="团队画布"]');
            console.error({ calls, errors, frame: await frame.count() ? (await page.frameLocator('iframe[title="团队画布"]').locator("body").innerText()).slice(0, 2500) : "" });
            throw error;
        } finally {
            await context.close();
        }
    } finally {
        if (browser) await browser.close();
        if (vite) await vite.close();
        const actual = await realpath(sandbox);
        const child = relative(temporaryRoot, actual);
        if (actual !== initialSandbox || !child || isAbsolute(child) || dirname(child) !== "." || !basename(child).startsWith(prefix)) throw new Error("隔离测试目录已变化，未清理");
        await rm(actual, { recursive: true, force: true });
    }
});
