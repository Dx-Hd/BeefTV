import "../helpers/localforage-bun-memory";
import assert from "node:assert/strict";
import { apiClient, configureApiRuntime } from "@/services/api/request";
import { listGenerationTasks, queryGenerationTask } from "@/services/api/task-center";
import { watchTeamTaskStatuses } from "@/services/api/team-task-status";
import { teamMemberMe } from "@/services/api/team-member";
import { endTeamCanvasSession, startTeamCanvasSession } from "@/services/team-canvas-session";
import { readTeamCanvasProject } from "@/services/team-canvas-repository";
import { useCanvasStore, withCanvasStorePersistenceSuppressed } from "@/stores/canvas/use-canvas-store";

async function verify(origin: string, token: string) {
    assert.match(origin, /^http:\/\/127\.0\.0\.1:\d+$/);
    assert(token);
    configureApiRuntime(`${origin}/api`);
    apiClient.defaults.proxy = false;
    apiClient.defaults.maxRedirects = 0;
    const calls: string[][] = [];
    const session = startTeamCanvasSession({ session: token, member: await teamMemberMe(token) }, "shots");
    const controller = new AbortController();
    try {
        const project = await readTeamCanvasProject(session, "shots");
        withCanvasStorePersistenceSuppressed(() => useCanvasStore.setState({ projects: [project] }));
        assert.equal(project.nodes.length, 100);
        apiClient.interceptors.request.use(request => {
            if (request.url === "/team/generation/batch/status") {
                assert(request.headers.get("Authorization") === `Bearer ${token}`);
                calls.push(request.data.taskIds);
            } else if (request.url !== "/team/generation/task/t99") {
                throw new Error("意外的单项或其他请求");
            }
            return request;
        });
        const finished = Promise.withResolvers<void>();
        const rounds: string[][] = [];
        watchTeamTaskStatuses(session, () => project.nodes, controller.signal, async status => {
            rounds.push(status.active.map(task => task.id));
            if (rounds.length === 2) finished.resolve();
        });
        const active = await listGenerationTasks(30, { projectId: "shots", activeOnly: true });
        assert.deepEqual(active.map(t => t.id), ["t99"]);
        const history = await listGenerationTasks(200, { projectId: "shots" });
        assert.equal(history.length, 100);
        assert.equal(history.filter(t => t.teamChargeStatus === "settled").length, 99);
        const timeout = setTimeout(() => finished.reject(new Error("未在两轮内收到活跃任务")), 10_000);
        try { await finished.promise; }
        finally { clearTimeout(timeout); controller.abort(); }
        assert.deepEqual(rounds, [["t99"], ["t99"]]);
        assert.equal(calls.length, 2);
        assert.equal(calls[0].length, 100);
        assert.deepEqual(calls[1], ["t99"]);
        const single = await queryGenerationTask("t99");
        assert.deepEqual(single.outcome, active[0].outcome);
        console.log("Team Web -> Rust: 100 historical, 99 delivered, 1 active. Timed polls:", JSON.stringify(calls.map(ids => ids.length)), "IDs, 1 request each");
    } finally {
        controller.abort();
        endTeamCanvasSession(session);
    }
}

try {
    await verify(process.env.BEEFTV_STATUS_ORIGIN || "", process.env.BEEFTV_STATUS_SESSION || "");
} catch (error) {
    console.error(error instanceof Error ? error.message : "状态联测失败");
    process.exitCode = 1;
}
