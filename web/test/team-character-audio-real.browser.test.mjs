import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { chromium } from "playwright";

const origin = process.env.TEAM_AUDIO_ORIGIN;
const team = process.env.TEAM_AUDIO_TEAM;
const fixtureKey = process.env.TEAM_AUDIO_FIXTURE_KEY;
const prompt = "风从远处来。";

test("真实团队侧栏创建角色、音色及样本配音、丢提交回执恢复与音频写回", { skip: !origin || !team || !fixtureKey, timeout: 330000 }, async () => {
    const target = new URL(origin);
    assert.equal(target.protocol, "http:");
    assert.equal(target.hostname, "127.0.0.1");
    assert.equal(target.username + target.password, "");
    const browser = await chromium.launch({ headless: true, args: ["--disable-background-networking", "--disable-component-update", "--no-first-run"] });
    const context = await browser.newContext({ viewport: { width: 1440, height: 1000 }, serviceWorkers: "block" });
    const page = await context.newPage();
    page.setDefaultTimeout(20000);
    const errors = [], calls = [], submissions = [], evidence = [], blocked = [];
    let loseReceipt = false;
    let session;
    page.on("pageerror", error => errors.push(error.message));
    await context.route("**/*", async route => {
        const request = route.request();
        const url = new URL(request.url());
        if (url.origin !== origin) { blocked.push(url.origin); return route.abort(); }
        if (url.pathname.startsWith("/api/")) calls.push(`${request.method()} ${url.pathname}`);
        if (request.method() === "POST" && url.pathname === "/api/team/generation/submit") {
            submissions.push(request.postDataJSON());
            if (loseReceipt) {
                loseReceipt = false;
                // The real API commits first. Only its reply is dropped, never synthesized.
                const response = await route.fetch();
                assert.equal(response.status(), 200);
                return route.abort("connectionreset");
            }
        }
        return route.continue();
    });
    await context.routeWebSocket("**/*", socket => { throw new Error(`Unexpected WebSocket: ${new URL(socket.url()).origin}`); });
    const observe = (path, method = "POST") => {
        const pending = page.waitForResponse(response => response.request().method() === method && new URL(response.url()).pathname === path);
        void pending.catch(() => {});
        return pending;
    };
    const unwrap = async pending => {
        const response = await pending;
        const body = await response.json();
        assert.equal(response.status(), 200, JSON.stringify(body));
        assert.equal(body.code, 0, JSON.stringify(body));
        return body.data;
    };
    const api = async path => unwrap(page.request.get(`${origin}${path}`, { headers: { Authorization: `Bearer ${session}` } }));
    const fixture = async (action = "snapshot", method = "GET") => {
        const response = await page.request.fetch(`${origin}/__character_audio_fixture__/${action}`, { method, headers: { "X-Character-Audio-Fixture": fixtureKey } });
        assert.equal(response.status(), method === "GET" ? 200 : 204);
        return method === "GET" ? response.json() : undefined;
    };
    const until = async (read, matches, label) => {
        const deadline = Date.now() + 60000;
        let last;
        while (Date.now() < deadline) {
            last = await read();
            if (matches(last)) return last;
            await new Promise(resolve => setTimeout(resolve, 200));
        }
        throw new Error(`${label}: ${JSON.stringify(last)}`);
    };
    try {
        const forbidden = await page.request.get(`${origin}/__character_audio_fixture__/snapshot`);
        assert.equal(forbidden.status(), 403);
        await page.goto(`${origin}/team`);
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill(team);
        await page.getByLabel("成员账号").fill("audio-editor");
        await page.getByLabel("密码").fill("fixture-password");
        const login = observe("/api/team/login");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        session = (await unwrap(login)).session;
        assert(session);
        for (const [index, sample] of [false, true].entries()) {
            const id = sample ? "audio-sample" : "audio-voice";
            const name = sample ? "样本旁白" : "音色旁白";
            const expectedPoints = sample ? 12 : 6;
            const expectedBalance = sample ? 82 : 94;
            await page.getByRole("listitem").filter({ hasText: id }).getByRole("button", { name: "打开", exact: true }).click();
            const frame = page.frameLocator('iframe[title="团队画布"]');
            await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
            const original = await api(`/api/team/canvases/${id}`);
            assert.equal(original.nodes.length, 0);
            const projectPath = `/api/team/projects/${original.projectId}`;
            const sidebar = frame.locator(".canvas-project-sidebar");
            await sidebar.getByRole("button", { name: "角色与声音", exact: true }).click();
            const drawer = frame.getByRole("dialog");
            await drawer.getByRole("button", { name: "新建角色" }).click();
            await drawer.getByLabel("角色名称").fill(name);
            await drawer.getByLabel("剧情定位与人物关系").fill("只用于合成验收的旁白");
            const created = observe(`${projectPath}/characters`);
            await drawer.getByRole("button", { name: "创建角色", exact: true }).click();
            const character = await unwrap(created);
            assert.equal(character.asset.title, name);
            await drawer.getByRole("tab", { name: "声音", exact: true }).click();
            if (sample) {
                const audio = await readFile(new URL("../../backend/internal/app/testdata/managed-audio-fixture.mp3", import.meta.url));
                await drawer.getByLabel("上传声音样本", { exact: true }).setInputFiles({ name: "synthetic-sample.mp3", mimeType: "audio/mpeg", buffer: audio });
            } else {
                const select = drawer.getByRole("combobox").first();
                await select.click();
                await frame.locator('.ant-select-item-option[title="Alloy"]').click();
            }
            const binding = observe(`${projectPath}/characters/${character.asset.id}/voice`, "PUT");
            await drawer.getByRole("button", { name: "绑定声音", exact: true }).click();
            const bound = await unwrap(binding);
            assert.notEqual(bound.character.versionId, character.character.versionId);
            assert.equal(bound.character.voiceStatus, "ready");
            await drawer.getByText(/^当前声音：(?!未绑定)/).waitFor();
            await drawer.getByRole("button", { name: /close|关闭/i }).click();
            await drawer.waitFor({ state: "hidden" });
            await sidebar.getByRole("button", { name: /引用项目资产/ }).click();
            const picker = frame.getByRole("dialog").filter({ hasText: "项目资产" });
            await picker.getByText(name, { exact: true }).click();
            await picker.getByRole("button", { name: "引入已选资产（1）", exact: true }).click();
            await picker.waitFor({ state: "hidden" });
            const inserted = await until(() => api(`/api/team/canvases/${id}`), doc => doc.nodes.some(node => node.metadata?.characterAssetId === character.asset.id), "角色引用未保存");
            const role = inserted.nodes.find(node => node.metadata?.characterAssetId === character.asset.id);
            assert.equal(role.metadata.characterVersionPolicy, "current");
            const node = frame.locator(`[data-node-id="${role.id}"]`);
            await node.click();
            await node.locator('[data-canvas-connection-rail="right"]').click();
            await frame.getByLabel("引用该节点生成").getByRole("button", { name: "音频", exact: true }).click();
            const graph = await until(() => api(`/api/team/canvases/${id}`), doc => doc.nodes.some(node => node.type === "audio") && doc.connections.length === 1, "音频节点或角色连线未保存");
            const audioNode = graph.nodes.find(node => node.type === "audio");
            assert.equal(graph.connections[0].fromNodeId, role.id);
            assert.equal(graph.connections[0].toNodeId, audioNode.id);
            await frame.getByRole("button", { name: "适合屏幕", exact: true }).click();
            await frame.locator(`[data-node-id="${audioNode.id}"]`).click();
            await frame.getByRole("textbox", { name: "音频提示词" }).fill(prompt);
            const settings = frame.getByRole("button", { name: "高级设置：角色音色" });
            await settings.click();
            await frame.getByText(`使用角色「${name}」绑定的声音`, { exact: true }).waitFor();
            await settings.click();
            const quote = async () => {
                const pending = observe("/api/team/generation/quote");
                await frame.getByRole("button", { name: "生成", exact: true }).click();
                const data = await unwrap(pending);
                assert.deepEqual(data.referenceNodeIds, [role.id]);
                assert.deepEqual(data.audioCharacter, { nodeId: role.id, usesSample: sample });
                assert.equal(data.effectivePrompt, prompt);
                assert.equal(data.pricing.points, expectedPoints);
                assert.equal(data.pricing.audioVoice, sample ? "auto" : "alloy");
                assert.equal(data.pricing.referenceAudios || 0, sample ? 1 : 0);
                assert.match(data.promptFingerprint, /^[a-f0-9]{64}$/);
                const dialog = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
                await dialog.getByText(new RegExp(`预计使用 ${expectedPoints} 积分`)).waitFor();
                await dialog.getByText(prompt, { exact: true }).waitFor();
                return { data, dialog };
            };
            const cancelled = await quote();
            await cancelled.dialog.getByRole("button", { name: "取消", exact: true }).click();
            const afterCancel = await fixture();
            assert.equal(afterCancel.charges.length, index);
            assert.equal(afterCancel.requests?.length || 0, index);
            const confirmed = await quote();
            const before = submissions.length;
            loseReceipt = true;
            await confirmed.dialog.getByRole("button", { name: "确认生成", exact: true }).click();
            const uncertain = frame.getByRole("dialog").filter({ hasText: "团队生成提示" });
            await uncertain.getByText(/生成结果尚未确认.*暂勿重新生成/).waitFor();
            const pending = await until(fixture, state => state.charges.length === index + 1 && state.requests?.length === index + 1, "真实 worker 未发送");
            assert.equal(pending.balance, expectedBalance);
            assert.equal(pending.reserves, index + 1);
            assert.equal(pending.charges[index].status, "reserved");
            assert.equal(pending.requests[index].input.prompt, prompt);
            const replay = observe("/api/team/generation/submit");
            await uncertain.getByRole("button", { name: "核对原操作" }).click();
            const recovered = await unwrap(replay);
            assert.equal(recovered.replayed, true);
            assert.equal(submissions.length, before + 2);
            assert.deepEqual(submissions[before], submissions[before + 1]);
            const recoveryDialog = frame.getByRole("dialog").filter({ hasText: "已核对原生成操作" });
            await recoveryDialog.getByText(/本次没有重新生成/).waitFor();
            await recoveryDialog.getByRole("button", { name: "知道了" }).click();
            const charge = recovered.charge;
            assert.equal(charge.nodeId, confirmed.data.nodeId);
            await fixture(sample ? "release-sample" : "release-voice", "POST");
            const completed = await until(async () => {
                await api(`/api/team/generation/task/${charge.taskId}`);
                return fixture();
            }, state => state.charges[index].status === "settled", "配音未结算");
            assert.equal(completed.balance, expectedBalance);
            assert.equal(completed.reserves, index + 1);
            assert.equal(completed.requests.length, index + 1);
            const saved = await until(() => api(`/api/team/canvases/${id}`), doc => doc.nodes.some(item => item.id === charge.nodeId && item.metadata?.taskStatus === "succeeded" && item.metadata?.storageKey?.startsWith("resource:")), "成品未写回原目标");
            const result = saved.nodes.find(item => item.id === charge.nodeId);
            assert.equal(result.type, "audio");
            assert.equal(result.metadata.taskId, charge.taskId);
            const media = await page.request.get(`${origin}/api/team/resources/${result.metadata.storageKey.slice(9)}/file`, { headers: { Authorization: `Bearer ${session}` } });
            assert.equal(media.status(), 200);
            assert.deepEqual(await media.body(), await readFile(new URL("../../backend/internal/app/testdata/managed-audio-fixture.mp3", import.meta.url)));
            await page.locator('iframe[title="团队画布"]').evaluate(element => element.contentWindow.location.reload());
            await frame.locator("[data-canvas-editor]").waitFor({ timeout: 60000 });
            await frame.getByRole("button", { name: "适合屏幕", exact: true }).click();
            await frame.locator(`[data-node-id="${charge.nodeId}"]`).getByRole("group", { name: /播放控件$/ }).getByRole("button", { name: /^播放/ }).waitFor({ timeout: 60000 });
            evidence.push({ sample, points: charge.points, balance: completed.balance, reserves: completed.reserves, sends: completed.requests.length, uploads: completed.uploads, replayed: recovered.replayed, bytesVerified: true });
            if (!sample) {
                await frame.getByRole("button", { name: "打开画布菜单" }).click();
                await frame.getByRole("menuitem", { name: "返回团队" }).click();
                await page.locator('iframe[title="团队画布"]').waitFor({ state: "detached" });
            }
        }
        assert(calls.every(call => call.includes(" /api/team/")), calls.join("\n"));
        assert.deepEqual(errors, []);
        console.log("REAL_AUDIO_EVIDENCE", JSON.stringify({ evidence, blockedExternalRequests: blocked.length }));
    } catch (error) {
        console.error({ calls: calls.slice(-50), errors, evidence, body: (await page.locator('iframe[title="团队画布"]').count() ? await page.frameLocator('iframe[title="团队画布"]').locator("body").innerText() : await page.locator("body").innerText()).slice(0, 6000) });
        throw error;
    } finally {
        await context.close();
        await browser.close();
    }
});
