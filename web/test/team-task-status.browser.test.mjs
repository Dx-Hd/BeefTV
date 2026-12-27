import { test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.env.TEAM_UNIFIED_FIXTURE_URL;
test("团队画布旧草稿按真实回执区分取消、抢先完成、待核对和错项", { skip: !origin, timeout: 90_000 }, async () => {
    assert.match(origin, /^http:\/\/127\.0\.0\.1:\d+$/);
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({ viewport: { width: 1360, height: 900 } });
    const page = await context.newPage();
    page.setDefaultTimeout(12_000);
    const errors = [], reads = [], actions = [], unexpected = [];
    page.on("pageerror", e => errors.push(e.message));
    const member = { id: "member", teamId: "team", role: "editor", login: "fixture", displayName: "测试", active: true };
    const ids = ["complete", "cancelled", "pending", "uncertain", "invalid"];
    const nodes = ["copy", ...ids].map((id, index) => ({
        id, type: "audio", title: id, position: { x: index * 340, y: 0 }, width: 300, height: 200,
        metadata: { taskId: id === "copy" ? "complete" : id, taskStatus: "running", status: "loading" },
    }));
    const canvas = { id: "canvas", title: "待处理草稿", revision: 4, nodes, connections: [] };
    const status = (id, taskStatus = "running", points = "reserved") => {
        const active = taskStatus === "running" || points === "reserved";
        const phase = taskStatus === "succeeded" ? "ready" : taskStatus === "running" ? "running" : "failed";
        return {
            charge: { id: "charge-" + id, memberId: "member", teamId: "team", canvasId: "canvas", taskId: id, nodeId: id, points: 4, status: points, kind: "audio" },
            outcome: { phase, reason: taskStatus === "cancelled" && active ? "cancellation_pending" : "task_" + phase, regenerate: active ? "blocked" : "allowed" },
            taskStatus, progress: 40, active, pollAfterMs: active ? 30000 : 0,
        };
    };
    const results = new Map(ids.map(id => [id, status(id)]));
    try {
        await context.route("**/*", async route => {
            const request = route.request(), url = new URL(request.url());
            if (url.origin !== origin) return route.abort();
            if (!url.pathname.startsWith("/api/")) return route.continue();
            const path = url.pathname;
            const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
            if (path === "/api/public/appearance") return reply({});
            if (path === "/api/team/account/me") return route.fulfill({ status: 401, json: { code: 401, msg: "请先登录" } });
            if (path === "/api/team/login") return reply({ member, session: "fixture-token" });
            if (path === "/api/team/me") return reply(member);
            if (path === "/api/team/points") return reply({ account: { balance: 100 }, events: [] });
            if (path === "/api/team/points/availability") return reply({ available: 100 });
            if (path === "/api/team/canvases") return reply([canvas]);
            if (path === "/api/team/canvases/canvas") return reply(canvas);
            if (path === "/api/team/canvases/canvas/revision") return reply({ revision: 4 });
            if (path === "/api/team/models") return reply({ models: [] });
            if (path === "/api/team/generation/capabilities") return reply({ batch: true });
            if (path.endsWith("point-rates") || ["/api/team/points/usage", "/api/team/assets", "/api/team/projects", "/api/team/resources"].includes(path)) return reply([]);
            if (path.startsWith("/api/team/generation/") && request.headers().authorization !== "Bearer fixture-token") unexpected.push("鉴权");
            if (path === "/api/team/generation/batch/status") {
                const { taskIds } = request.postDataJSON();
                reads.push(taskIds);
                return reply({ canvasId: "canvas", canvasRevision: 4, items: taskIds.map(id => results.get(id)) });
            }
            if (path.endsWith("/cancel")) {
                const id = path.split("/").at(-2);
                actions.push(id);
                if (id === "invalid") return reply(status("other", "cancelled", "refunded"));
                const current = id === "complete" ? status(id, "succeeded", "settled")
                    : status(id, "cancelled", id === "cancelled" ? "refunded" : "reserved");
                if (id === "uncertain") current.outcome = { phase: "retrievable", regenerate: "blocked", reason: "evidence_unavailable" };
                results.set(id, current);
                return reply(current);
            }
            unexpected.push(path);
            return route.fulfill({ status: 404, json: { code: 404, msg: "unknown" } });
        });
        await page.goto(origin + "/team.html");
        await page.evaluate(async (snapshot) => {
            const { localForageInstance, APP_STATE_STORE_NAME } = await import("/src/lib/localforage-storage.ts");
            await localForageInstance(APP_STATE_STORE_NAME).setItem("team-canvas-draft:team:member:canvas", snapshot);
        }, canvas);
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill("team");
        await page.getByLabel("成员账号").fill("fixture");
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        await page.getByRole("listitem").filter({ hasText: canvas.title }).getByRole("button", { name: "打开", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        const card = id => frame.locator(".team-member-node").filter({ has: frame.getByLabel("节点名称 " + id, { exact: true }) });
        const cancel = id => card(id).getByRole("button", { name: "取消生成", exact: true });
        await cancel("complete").waitFor({ timeout: 35_000 });
        assert.equal(await cancel("copy").count(), 0);
        assert.deepEqual(reads, [ids]);
        const messages = [
            "生成已完成，本次未取消，积分已结算。", "任务已取消，积分已退还。",
            "取消结果仍在核对，积分结算结果仍在核对。", "取消结果仍在核对，积分结算结果仍在核对。",
            "取消结果暂未确认，请刷新任务状态后再操作。",
        ];
        for (const [i, id] of ids.entries()) {
            await cancel(id).click();
            await frame.getByRole("dialog").getByRole("button", { name: "取消生成" }).click();
            await frame.getByText(messages[i], { exact: true }).waitFor();
            if (id === "pending" || id === "uncertain") await card(id).getByText("取消结果仍在核对 · 积分正在核对", { exact: true }).waitFor();
            if (id === "cancelled") await card(id).getByText("任务已取消 · 积分已退还", { exact: true }).waitFor();
            if (id !== "cancelled") assert.equal(await frame.getByText("任务已取消，积分已退还。", { exact: true }).count(), 0);
        }
        assert.deepEqual(actions, ids);
        assert.deepEqual(unexpected, []);
        assert.deepEqual(errors, []);
    } finally {
        await context.close();
        await browser.close();
    }
});
