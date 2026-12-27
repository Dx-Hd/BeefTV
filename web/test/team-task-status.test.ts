import { expect, test } from "bun:test";
import { createCanvasNode } from "@/lib/canvas/canvas-project-domain";
import { apiClient } from "@/services/api/request";
import { listGenerationTasks } from "@/services/api/task-center";
import { createDraftTaskReader, notifyTeamTaskChanges, readTeamBatchOutputStatuses, readTeamTaskStatuses, watchTeamTaskStatuses } from "@/services/api/team-task-status";
import { endTeamCanvasSession, getTeamCanvasSession, startTeamCanvasSession } from "@/services/team-canvas-session";
import { useCanvasStore, withCanvasStorePersistenceSuppressed, type CanvasProject } from "@/stores/canvas/use-canvas-store";
import { CanvasNodeType } from "@/types/canvas";

const endpoint = "/team/generation/batch/status";
const auth = { session: "fixture", member: { id: "member", teamId: "team", role: "editor" as const, active: true, displayName: "剪辑", login: "studio" } };
const canvasId = "shots";
const active = () => listGenerationTasks(100, { projectId: canvasId, activeOnly: true });

function item(id: string, running = false) {
    return {
        charge: { id: `charge-${id}`, teamId: "team", memberId: "member", taskId: id, canvasId, nodeId: `node-${id}`, kind: "video", points: 3, status: running ? "reserved" : "settled" },
        taskStatus: running ? "running" : "succeeded",
        outcome: running ? { phase: "running", regenerate: "blocked", reason: "task_running" } : { phase: "ready", regenerate: "allowed", reason: "result_ready" },
        progress: running ? 25 : 100, active: running, pollAfterMs: running ? 2500 : 0,
    };
}

async function fixture(count: number, action: (calls: string[][]) => Promise<void>,
    options: { mutate?: (rows: unknown[]) => void; delay?: () => Promise<void>; revision?: () => number } = {}) {
    const previous = apiClient.defaults.adapter;
    const projects = useCanvasStore.getState().projects;
    const session = startTeamCanvasSession(auth, canvasId);
    const nodes = Array.from({ length: count }, (_, i) => {
        const node = createCanvasNode(CanvasNodeType.Video, { x: 0, y: i }, { taskId: `t${i}` });
        node.id = `node-t${i}`;
        return node;
    });
    const calls: string[][] = [];
    const row = (id: string) => item(id, id === `t${count-1}`);
    withCanvasStorePersistenceSuppressed(() => useCanvasStore.setState({ projects: [{ id: canvasId, revision: 1, nodes, connections: [] } as unknown as CanvasProject] }));
    apiClient.defaults.adapter = async request => {
        if (request.headers?.get("Authorization") !== "Bearer fixture") throw new Error("缺少团队凭据");
        let data: unknown;
        if (request.url === endpoint) {
            const body = JSON.parse(request.data);
            expect(body.canvasId).toBe(canvasId);
            calls.push(body.taskIds);
            const items = body.taskIds.map(row);
            options.mutate?.(items);
            if (options.delay) await options.delay();
            data = { canvasId, canvasRevision: options.revision?.() ?? 1, items };
        } else if (request.url?.startsWith("/team/generation/task/")) {
            const id = request.url.split("/").at(-1)!;
            calls.push([id]);
            data = row(id);
        } else throw new Error("不应查询其他路由");
        return { config: request, data: { code: 0, data }, status: 200, headers: {}, statusText: "OK" };
    };
    try { await action(calls); }
    finally {
        apiClient.defaults.adapter = previous;
        withCanvasStorePersistenceSuppressed(() => useCanvasStore.setState({ projects }));
        endTeamCanvasSession(session);
    }
}

test("团队画布 100 个任务仅 1 个活跃，每轮一次查询，首轮后只查未完成的任务", async () => {
    await fixture(100, async calls => {
        const initial = await active();
        const first = calls.splice(0);
        const clock = Date.now;
        let refreshed;
        try {
            Date.now = () => clock() + 5000;
            refreshed = await active();
        } finally { Date.now = clock; }
        console.log("team requests", first.length, calls.length, "IDs", first.flat().length, calls.flat().length, "active", initial.length, refreshed.length);
        expect(initial.map(t => t.id)).toEqual(["t99"]);
        expect(refreshed.map(t => t.id)).toEqual(["t99"]);
        expect(first).toHaveLength(1);
        expect(first[0]).toHaveLength(100);
        expect(calls).toEqual([["t99"]]);
    });
});

test("并发的活动面板和画布观察器共享一次请求，单方取消不会打断另一方", async () => {
    const entered = Promise.withResolvers<void>();
    const release = Promise.withResolvers<void>();
    await fixture(245, async calls => {
        const session = getTeamCanvasSession()!;
        const nodes = useCanvasStore.getState().openProject(canvasId)!.nodes;
        const controller = new AbortController();
        const wait = readTeamTaskStatuses(session, nodes, controller.signal).catch(error => error);
        const visible = active();
        const history = listGenerationTasks(300, { projectId: canvasId });
        await entered.promise;
        controller.abort();
        expect((await wait).name).toBe("AbortError");
        release.resolve();
        expect((await visible).map(t => t.id)).toEqual(["t244"]);
        expect(await history).toHaveLength(245);
        expect(calls.map(ids => ids.length)).toEqual([245]);
    }, { delay: async () => { entered.resolve(); await release.promise; } });
});

test("超过单页的任务按批读取，完整交付的终态不再请求", async () => {
    await fixture(1003, async calls => {
        const history = await listGenerationTasks(2000, { projectId: canvasId });
        expect(history).toHaveLength(1003);
        expect(calls.map(ids => ids.length)).toEqual([500, 500, 3]);
        expect(new Set(calls.flat()).size).toBe(1003);
        expect(await active()).toHaveLength(0);
        expect(await listGenerationTasks(30, { projectId: canvasId })).toHaveLength(30);
        expect(calls.length).toBe(3);
    }, { mutate: rows => { if (rows.length === 3) rows[2] = item("t1002"); } });
});

test("提交前跨页核对必须处于同一画布版本，旧回执不能覆盖活动面板", async () => {
    let revision = 1;
    await fixture(501, async calls => {
        const session = getTeamCanvasSession()!;
        const nodes = useCanvasStore.getState().openProject(canvasId)!.nodes;
        const initial = await readTeamTaskStatuses(session, nodes);
        expect(initial.active.map(task => task.id)).toEqual(["t500"]);
        revision = 2;
        const check = readTeamBatchOutputStatuses(session, nodes, new AbortController().signal);
        await expect(check).rejects.toThrow("表格或参考图已变化");
        expect(calls.map(ids => ids.length)).toEqual([500, 1, 500, 1]);
        const remaining = await readTeamTaskStatuses(session, nodes);
        expect(remaining.canvasRevision).toBe(1);
        expect(remaining.active.map(task => task.id)).toEqual(["t500"]);
    }, { revision: () => revision === 1 ? 1 : revision++ });
});

test("保留取回、交付、结算、失败和取消结果；错项、外部成员与重复回执独立隔离", async () => {
    await fixture(11, async calls => {
        const history = await listGenerationTasks(100, { projectId: canvasId });
        expect(history.map(task => task.id)).toEqual(["t0","t1","t2","t3","t4","t5","t10"]);
        const tasks = await active();
        expect(tasks.map(task => task.id)).toEqual(["t1","t2","t3","t10"]);
        expect(tasks[0].outcome).toEqual({ phase: "retrievable", regenerate: "blocked", reason: "delivery_pending" });
        expect(tasks[1].outcome?.phase).toBe("fetching");
        expect(tasks[2].teamChargeStatus).toBe("reserved");
        expect(history[4].status).toBe("cancelled");
        expect(history[5]).toMatchObject({ status: "failed", errorCode: "REQUEST_NOT_SENT", teamChargeStatus: "refunded" });
        expect(calls).toHaveLength(1);
    }, { mutate: rows => {
        const pending = (phase: string, reason: string) => ({ phase, reason, regenerate: "blocked" });
        rows[1] = { ...item("t1", true), taskStatus: "failed", outcome: pending("retrievable", "delivery_pending") };
        rows[2] = { ...item("t2", true), taskStatus: "succeeded", outcome: pending("fetching", "result_fetching") };
        rows[3] = { ...item("t3", true), taskStatus: "failed", outcome: pending("failed", "settlement_pending") };
        for (const id of [4, 5]) {
            const row = item(`t${id}`);
            rows[id] = { ...row, charge: { ...row.charge, status: "refunded" }, errorCode: "REQUEST_NOT_SENT",
                taskStatus: id === 4 ? "cancelled" : "failed", outcome: { phase: "failed", reason: "request_not_sent", regenerate: "allowed" } };
        }
        rows[6] = null;
        rows[7] = { ...item("t7"), charge: { ...item("t7").charge, memberId: "other" } };
        rows[8] = { ...item("t8"), charge: { ...item("t8").charge, canvasId: "outside" } };
        rows.push(item("t9"));
    } });
});

test("通知合并并只刷新变化项，关闭观察后不再发请求", async () => {
    await fixture(8, async calls => {
        const session = getTeamCanvasSession()!;
        const controller = new AbortController();
        const first = Promise.withResolvers<void>();
        const second = Promise.withResolvers<void>();
        const nodes = useCanvasStore.getState().openProject(canvasId)!.nodes;
        watchTeamTaskStatuses(session, () => nodes, controller.signal, async () => {
            if (calls.length === 1) first.resolve();
            if (calls.length === 2) second.resolve();
        });
        await first.promise;
        notifyTeamTaskChanges(session, ["t0"]);
        notifyTeamTaskChanges(session, ["t0","t2"]);
        await second.promise;
        controller.abort();
        expect(calls[1]).toEqual(["t0","t2"]);
        notifyTeamTaskChanges(session, ["t4"]);
        await Bun.sleep(80);
        expect(calls).toHaveLength(2);
    });
});

test("旧版草稿只重查手动处理的任务，保留修改并阻止不同节点误用旧结果", async () => {
    await fixture(100, async calls => {
        const nodes = useCanvasStore.getState().openProject(canvasId)!.nodes;
        const reader = createDraftTaskReader(auth, canvasId);
        const controller = new AbortController();
        const initial = await reader.update(nodes, controller.signal);
        expect(Object.keys(initial.items)).toHaveLength(100);
        const edited = nodes.map(node => ({ ...node, title: "未保存的修改" }));
        await reader.update(edited, controller.signal);
        expect(calls.map(ids => ids.length)).toEqual([100]);
        reader.changed("t43");
        const result = await reader.update(edited, controller.signal);
        expect(calls[1]).toEqual(["t43"]);
        expect(result.items.t43.outcome?.phase).toBe("ready");
        expect(edited[43].title).toBe("未保存的修改");
        const moved = await reader.update(edited.map((n, i) => i === 43 ? { ...n, id: "replacement" } : n), controller.signal);
        expect(moved.items.t43).toBeUndefined();
        expect(moved.unavailable).toEqual(["t43"]);
        expect(calls[2]).toEqual(["t43"]);
    });
});

test("相同任务有旧副本时以回执节点为准，调换节点顺序不重查，删除原节点不转移授权", async () => {
    await fixture(2, async calls => {
        const session = getTeamCanvasSession()!;
        const nodes = useCanvasStore.getState().openProject(canvasId)!.nodes;
        const copy = { ...nodes[1], id: "copy" };
        const initial = await readTeamTaskStatuses(session, [copy, ...nodes]);
        expect(calls).toEqual([["t1", "t0"]]);
        expect(initial.active.map(task => task.clientContext?.nodeId)).toEqual(["node-t1"]);
        const reordered = await readTeamTaskStatuses(session, [...nodes, copy]);
        expect(calls).toHaveLength(1);
        expect(reordered.active.map(task => task.clientContext?.nodeId)).toEqual(["node-t1"]);
        const missing = await readTeamTaskStatuses(session, [copy, nodes[0]]);
        expect(missing.active).toEqual([]);
        const reader = createDraftTaskReader(auth, canvasId);
        const signal = new AbortController().signal;
        const draft = await reader.update([copy, ...nodes], signal);
        expect(draft.items.t1.charge.nodeId).toBe("node-t1");
        const ambiguous = await reader.update([...nodes, { ...nodes[1] }], signal);
        expect(ambiguous.items.t1).toBeUndefined();
    });
});

test("不可见的历史终态不重复查也不视为完成，未决项仍重查，任务变动能重新获得授权状态", async () => {
    let available = false;
    await fixture(3, async calls => {
        const session = getTeamCanvasSession()!;
        const nodes = useCanvasStore.getState().openProject(canvasId)!.nodes.map((node, i) => ({
            ...node, metadata: { ...node.metadata, taskStatus: i === 2 ? "running" : "succeeded" },
        }));
        const initial = await readTeamTaskStatuses(session, nodes);
        expect(initial.history()).toEqual([]);
        const clock = Date.now;
        try {
            Date.now = () => clock() + 31_000;
            available = true;
            const refreshed = await readTeamTaskStatuses(session, nodes);
            expect(refreshed.history().map(task => task.id)).toEqual(["t2"]);
            expect(calls).toEqual([["t0", "t1", "t2"], ["t2"]]);
            notifyTeamTaskChanges(session, ["t1"]);
            const notified = await readTeamTaskStatuses(session, nodes);
            expect(calls[2]).toEqual(["t1"]);
            expect(notified.history().map(task => task.id)).toEqual(["t1", "t2"]);
        } finally { Date.now = clock; }
    }, { mutate: rows => { if (!available) rows.splice(0); } });
});
