import { test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.TEAM_UNIFIED_FIXTURE_URL;

test("旧团队草稿先恢复再进入完整画布", { skip: !origin, timeout: 120000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
    const page = await context.newPage();
    page.setDefaultTimeout(20000);
    const member = { id: "legacy-member", teamId: "legacy-team", login: "fixture", displayName: "测试成员", role: "editor", active: true };
    let canvas = { id: "legacy-canvas", title: "服务端画布", revision: 1, nodes: [], connections: [] };
    let saves = 0;
    const generationCalls = [];
    await context.route("**/*", async route => {
        const request = route.request();
        const url = new URL(request.url());
        if (url.origin !== origin) return route.abort();
        if (!url.pathname.startsWith("/api/")) return route.continue();
        const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
        if (url.pathname === "/api/team/login") return reply({ member, session: "fixture-session" });
        if (url.pathname === "/api/team/me") return reply(member);
        if (url.pathname === "/api/team/points") return reply({ account: { balance: 100 }, events: [] });
        if (["/api/team/points/usage", "/api/team/projects", "/api/team/assets", "/api/team/resources", "/api/team/audio-point-rates"].includes(url.pathname)) return reply([]);
        if (url.pathname === "/api/team/image-point-rates") return reply([{ modelKey: "fixture::image", size: "1024x1024", quality: "standard", pointsPerImage: 8, allowReferenceImage: true }]);
        if (url.pathname === "/api/team/point-rates") return reply(["sound", "silent"].map(name => ({ modelKey: `beeftv::${name}`, resolution: "720p", pointsPerSecond: 3, allowGenerateAudio: true })));
        if (url.pathname === "/api/team/text-models") return reply({ models: [] });
        if (url.pathname === "/api/team/models") return reply({ models: [true, false].map(sound => ({
            modelKey: `beeftv::${sound ? "sound" : "silent"}`, displayName: sound ? "固定有声" : "固定静音", capability: "video", protocol: "managed-media", videoCapabilitiesVersion: "fixture-v1",
            capabilityConfig: { video: { references: { promptMaxChars: 8000, minImages: 0, maxImages: 4, maxVideos: 0, maxAudios: 0, maxImageBytes: 0, maxVideoBytes: 0, maxAudioBytes: 0, maxVideoDurationSeconds: 0, maxAudioDurationSeconds: 0 }, duration: { selection: "range", min: 1, max: 15, step: 1, default: 6 }, ratios: ["16:9"], defaultRatio: "16:9", resolutions: ["720p"], defaultResolution: "720p", generateAudio: { supported: false, default: sound }, watermark: { supported: false, default: false }, operations: ["text_to_video"], defaultOperation: "text_to_video" } },
        })) });
        if (url.pathname === "/api/team/generation/capabilities") return reply({ batch: true });
        if (url.pathname.startsWith("/api/team/generation/") && request.method() === "POST") { generationCalls.push(url.pathname); return route.fulfill({ status: 500, json: { code: 500, msg: "不应提交" } }); }
        if (url.pathname === "/api/team/canvases") return reply([canvas]);
        if (url.pathname === "/api/team/canvases/legacy-canvas/revision") return reply({ revision: canvas.revision });
        if (url.pathname === "/api/team/canvases/legacy-canvas" && request.method() === "GET") return reply(canvas);
        if (url.pathname === "/api/team/canvases/legacy-canvas" && request.method() === "PUT") {
            const body = request.postDataJSON();
            assert.equal(body.revision, canvas.revision);
            saves++;
            canvas = { ...canvas, ...body.document, revision: canvas.revision + 1 };
            return reply({ document: canvas });
        }
        return route.fulfill({ status: 404, json: { code: 404, msg: "未配置的测试接口" } });
    });
    try {
        await page.goto(`${origin}/team.html`);
        await page.evaluate(async () => {
            const { APP_STATE_STORE_NAME, localForageInstance } = await import("/src/lib/localforage-storage.ts");
            const store = localForageInstance(APP_STATE_STORE_NAME);
            await store.setItem("team-canvas-draft:legacy-team:legacy-member:legacy-canvas", { revision: 1, title: "之前的草稿", nodes: [
                { id: "image", type: "image", title: "图片节点", position: { x: 0, y: 0 }, width: 300, height: 240, metadata: { model: "fixture::image", size: "1024x1024", quality: "standard", prompt: "合成画面", composerContent: "合成画面" } },
                ...[true, false].map(sound => ({ id: sound ? "sound" : "silent", type: "video", title: sound ? "有声镜头" : "静音镜头", position: { x: 400, y: sound ? 0 : 300 }, width: 300, height: 240, metadata: { model: `beeftv::${sound ? "sound" : "silent"}`, vquality: "720p", size: "16:9", seconds: "6", prompt: "测试视频", generateAudio: String(!sound) } })),
            ], connections: [] });
            await store.setItem("team-text-generation-intent:legacy-team:legacy-member:legacy-canvas", { kind: "text", request: { operationId: "old-text", canvasId: "legacy-canvas", nodeId: "text", canvasRevision: 1, configRevision: 4, rateRevision: 5, maxOutputTokens: 100 }, points: 7, modelKey: "fixture::text" });
        });
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill("legacy-team");
        await page.getByLabel("成员账号").fill("fixture");
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        await page.getByRole("listitem").filter({ hasText: "服务端画布" }).getByRole("button", { name: "打开", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        await frame.getByText(/发现之前未处理的团队草稿/).waitFor();
        assert.equal(await frame.getByLabel("画布名称", { exact: true }).inputValue(), "之前的草稿");
        assert.equal(saves, 0);
        for (const [id, label] of [["sound", "生成声音"], ["silent", "无声音"]]) {
            const card = frame.locator(".team-member-node").filter({ has: frame.getByLabel(`视频声音 ${id}`) });
            await card.getByText(`该模型固定为${label}。`, { exact: false }).waitFor();
            assert.equal(await card.getByLabel(`视频声音 ${id}`).isDisabled(), true);
            assert.equal(await card.getByRole("button", { name: "查看积分并生成" }).isDisabled(), true);
            await card.getByRole("button", { name: "应用模型声音" }).click();
        }
        await frame.getByRole("button", { name: "添加视频节点", exact: true }).click();
        await frame.getByRole("button", { name: "保存画布", exact: true }).click();
        await frame.getByText("画布已保存。", { exact: true }).waitFor();
        assert.equal(canvas.title, "之前的草稿");
        assert.equal(canvas.nodes.find(node => node.id === "sound").metadata.generateAudio, "true");
        assert.equal(canvas.nodes.find(node => node.id === "silent").metadata.generateAudio, "false");
        const newVideo = canvas.nodes.find(node => node.type === "video" && node.id !== "sound" && node.id !== "silent");
        assert.equal(newVideo?.metadata.model, "beeftv::sound");
        assert.equal(newVideo?.metadata.generateAudio, "true");
        await frame.locator(".team-member-node").filter({ has: frame.getByLabel("选择节点 image") }).getByRole("button", { name: "查看积分并生成", exact: true }).click();
        await frame.getByText(/存在未决文本生成/).first().waitFor();
        await frame.locator(".team-member-node").filter({ has: frame.getByLabel("选择节点 image") }).getByRole("button", { name: "生成多个结果", exact: true }).click();
        const batch = frame.getByRole("dialog").filter({ hasText: "批量生成" });
        await batch.getByRole("button", { name: "查看总积分", exact: true }).click();
        await batch.getByText(/存在未决文本生成/).waitFor();
        await batch.getByRole("button", { name: "取消", exact: true }).click();
        assert.deepEqual(generationCalls, []);
        const savedIntent = await page.evaluate(async () => {
            const { APP_STATE_STORE_NAME, localForageInstance } = await import("/src/lib/localforage-storage.ts");
            const store = localForageInstance(APP_STATE_STORE_NAME);
            const key = "team-text-generation-intent:legacy-team:legacy-member:legacy-canvas";
            const value = await store.getItem(key);
            await store.removeItem(key);
            return value;
        });
        assert.equal(savedIntent?.request?.operationId, "old-text");
        await frame.getByRole("button", { name: "返回团队", exact: true }).click();
        await page.getByRole("listitem").filter({ hasText: "之前的草稿" }).getByRole("button", { name: "打开", exact: true }).click();
        await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
        await frame.getByText("之前的草稿", { exact: true }).first().waitFor();
    } finally {
        await context.close();
        await browser.close();
    }
});
