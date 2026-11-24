import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { join } from "node:path";

export async function checkLedgerGeneration({ api, origin, a, b, editor, p, q, e, joined, manager, group, root, detail, limit, target, sourceId, editorId }) {
    const testModel = "ledger-fixture::test-text";
    const ownerApi = (path, options) => api(a, path, { userId: root.id, ...options });
    const configure = async (path, prepare) => {
        const previous = await ownerApi(path);
        await ownerApi(path, { method: "PUT", body: prepare(previous) });
    };
    // An opt-in model on the local QA server's loopback completes one real application task.
    await configure("/api/system-config/workspace/model-config", old => ({ expectedRevision: old.revision, config: {
        textModel: testModel,
        channels: [{ id: "ledger-fixture", name: "本地验收模型", enabled: true, baseUrl: "http://127.0.0.1:58777/v1", apiKey: "fixture-only", apiFormat: "openai", models: ["test-text"], modelProfiles: [{ model: "test-text", capability: "text", protocol: "chat-completion" }] }],
    } }));
    await configure("/api/system-config/settings/text-point-rates", old => ({ revision: old.revision, items: [{ modelKey: testModel, pointsPerCall: 17, maxOutputTokens: 100 }] }));
    const cap = async value => {
        const view = await ownerApi(detail);
        const revision = view.usage.find(v => v.memberId === joined.member.id).limitRevision;
        await ownerApi(limit, { method: "PUT", body: { limit: value, revision } });
    };
    await cap(5);
    const canvasId = "points-" + randomUUID();
    const canvasTitle = "积分任务追溯";
    await api(editor, "/api/team/canvases", { method: "POST", teamSession: joined.session, body: { document: {
        id: canvasId, title: canvasTitle, revision: 0, nodes: [{ id: "text-node", type: "text", title: "测试文本", position: { x: 380, y: 80 }, width: 300, height: 240, metadata: { composerContent: "本地验收", prompt: "本地验收", model: testModel } }], connections: [],
    } } });
    await e.goto(origin + "/team?team=" + group.team.id + "&openCanvas=" + canvasId);
    const frame = e.frameLocator('iframe[title="团队画布"]');
    await frame.locator("[data-canvas-editor]").waitFor();
    await frame.locator('[data-node-id="text-node"]').click();
    const generate = frame.getByRole("button", { name: "生成", exact: true });
    const dialog = frame.getByRole("dialog").filter({ hasText: "确认团队积分生成" });
    await generate.click();
    await dialog.getByText(/预计使用 17 积分/).waitFor();
    await dialog.getByText(/我当前可用 5 积分/).waitFor();
    await dialog.getByText(/个人剩余额度不足/).waitFor();
    const evidence = process.env.LEDGER_TEST_SCREENSHOTS;
    if (evidence) await dialog.screenshot({ path: join(evidence, "local-member-quote.png") });
    await dialog.getByRole("button", { name: "取消", exact: true }).click();
    const available = required => api(editor, "/api/team/points/availability?required=" + required, { teamSession: joined.session });
    assert.equal((await available(81)).shortage, "both");
    await cap(null);
    assert.equal((await available(81)).shortage, "team");
    await generate.click();
    await dialog.getByText(/我当前可用 80 积分/).waitFor();
    const post = e.waitForResponse(r => r.request().method() === "POST" && r.url().endsWith("/api/team/text-generation/submit"));
    await dialog.getByRole("button", { name: "确认生成" }).click();
    const sent = await post;
    assert.equal(sent.status(), 200);
    const charge = (await sent.json()).data.charge;
    assert.equal(charge.points, 17);
    let settled;
    for (let i = 0; i < 100 && !settled; i++) {
        await available(0);
        const result = await ownerApi(detail + "/ledger?kind=settled&memberId=" + joined.member.id);
        settled = result.items.find(row => row.taskId === charge.taskId && row.taskStatus === "succeeded");
        if (!settled) await new Promise(resolve => setTimeout(resolve, 200));
    }
    assert.ok(settled, "the synthetic generation was settled");
    assert.equal(settled.canvasTitle, canvasTitle);
    assert.equal((await available(0)).available, 63);
    await api(b, detail + "/ledger/" + sourceId + "/corrections", { method: "POST", userId: root.id, body: { operationId: randomUUID(), expectedTotal: 80, correctedTotal: 0, reason: "不能扣回已花费积分" }, status: 409 });
    await q.setViewportSize({ width: 390, height: 844 });
    await q.reload();
    await q.getByText("当前计入 80 积分").waitFor();
    assert.ok(await q.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), "ledger fits a narrow screen");
    let row = q.getByRole("listitem").filter({ hasText: /^结算\s/ }).filter({ has: q.getByRole("button", { name: "查看画布任务" }) }).first();
    await row.getByText("结算 17 积分", { exact: true }).waitFor();
    await row.getByText("余额变动 0 积分，已在预留时扣除。").waitFor();
    await row.getByRole("button").click();
    const info = q.getByRole("dialog", { name: "画布任务" });
    await info.getByText("任务编号 " + charge.taskId).waitFor();
    await info.getByText("画布 " + canvasTitle, { exact: true }).waitFor();
    assert.equal(await info.getByRole("link", { name: "打开所属画布" }).count(), 0);
    if (evidence) await info.screenshot({ path: join(evidence, "local-ledger-task.png") });
    const invite = await api(manager, "/api/team/invitations", { method: "POST", teamSession: group.session, body: { role: "viewer", hours: 1 } });
    await ownerApi("/api/team/account/join", { method: "POST", body: { invitation: invite.code } });
    await p.goto(target);
    row = p.getByRole("listitem").filter({ hasText: /^结算\s/ }).filter({ has: p.getByRole("button", { name: "查看画布任务" }) }).first();
    await row.getByRole("button").click();
    const [linked] = await Promise.all([p.waitForEvent("popup"), p.getByRole("link", { name: "打开所属画布" }).click()]);
    await linked.frameLocator('iframe[title="团队画布"]').locator('[data-node-id="text-node"]').waitFor();
    assert.equal((await api(editor, "/api/team/account/me")).user.id, editorId);
}
