import { expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { ReusableWorkflowNode } from "@/components/canvas/nodes/reusable-workflow-node";
import { createWorkflowInstance, workflowInstanceLocked, workflowRunActive, workflowRunCanApply } from "@/lib/canvas/reusable-workflow-instance";
import { apiClient } from "@/services/api/request";
import { pauseWorkflowRun, resumeWorkflowRun, retryWorkflowRun, waitWorkflowChanges, type WorkflowRun } from "@/services/api/canvas-workflows";
import { endTeamCanvasSession, startTeamCanvasSession } from "@/services/team-canvas-session";
import type { TeamSession } from "@/services/api/team-member";
import { observeWorkflowRuns } from "@/services/workflow-run-observer";

function state(id: string, version: number, status: WorkflowRun["status"]): WorkflowRun {
    return { id, version, status, steps: [], outputs: [], templateName: "提示词", templateId: "tmpl", updatedAt: "2026-01-01T00:00:00.000Z", createdAt: "" };
}

test("暂停保留运行身份与输入锁，继续不发起下一轮，团队流程不能调用个人运行接口", async () => {
    const before = apiClient.defaults.adapter;
    const calls: string[] = [];
    apiClient.defaults.adapter = async request => {
        calls.push(request.method + " " + request.url);
        const run = request.url?.endsWith("/pause") ? state("r", 4, "paused") : state("r", 5, "running");
        return { config: request, status: 200, statusText: "OK", headers: {}, data: { code: 0, data: run, msg: "ok" } };
    };
    try {
        const { control, nodes } = createWorkflowInstance({ id: "tmpl", name: "测试", description: "", createdAt: "", updatedAt: "", definition: {
            version: 1, nodes: [{ id: "a", title: "生成", role: "generation", mediaType: "image" }], edges: [], outputNodeIds: ["a"],
        } }, { x: 0, y: 0 });
        const render = () => renderToStaticMarkup(<ReusableWorkflowNode node={control} nodes={nodes} readOnly={false}
            onAction={async () => {}} onValue={async () => {}} onUploadBusy={() => {}} onError={() => {}} />);
        const run = control.metadata!.reusableWorkflow!;
        run.run = state("r", 3, "running");
        expect(render()).toContain("暂停");
        const paused = await pauseWorkflowRun(run.run.id);
        expect(workflowRunCanApply(paused, run.run)).toBe(false);
        run.run = paused;
        expect(workflowRunActive(paused)).toBe(true);
        expect(workflowInstanceLocked(control)).toBe(true);
        const html = render();
        expect(html).toContain("继续运行");
        expect(html).toContain("停止");
        expect(html).not.toContain("重新运行");
        run.run = await resumeWorkflowRun(paused.id);
        expect(workflowRunCanApply(paused, run.run)).toBe(true);
        expect(workflowRunCanApply(run.run, paused)).toBe(false);
        expect(workflowRunCanApply(run.run, state("new", 6, "succeeded"))).toBe(false);
        const session = startTeamCanvasSession({ session: "test", member: { teamId: "team", id: "member", role: "editor", active: true } } as TeamSession, "canvas");
        try {
            await expect(pauseWorkflowRun("r")).rejects.toThrow("团队工作流");
            await expect(resumeWorkflowRun("r")).rejects.toThrow("团队工作流");
            await expect(waitWorkflowChanges([{ id: "r" }], new AbortController().signal)).rejects.toThrow("团队工作流");
        } finally { endTeamCanvasSession(session); }
        expect(calls).toEqual(["post /canvas-workflow-runs/r/pause", "post /canvas-workflow-runs/r/resume"]);
    } finally { apiClient.defaults.adapter = before; }
});

test("重试携带当前失败版本，断线后只核对原运行", async () => {
    const before = apiClient.defaults.adapter;
    const paths: string[] = [];
    const controller = new AbortController();
    apiClient.defaults.adapter = async request => {
        paths.push(request.method + " " + request.url);
        if (request.url?.endsWith("/retry")) {
            expect(JSON.parse(request.data)).toEqual({ expectedVersion: 13 });
            throw new Error("offline");
        }
        return { config: request, status: 200, statusText: "OK", headers: {}, data: { code: 0, data: { runs: [state("r", 15, "running")] }, msg: "ok" } };
    };
    try {
        await expect(retryWorkflowRun("r",13)).rejects.toThrow();
        let result = state("r", 13, "failed");
        await observeWorkflowRuns({
            signal: controller.signal,
            pending: () => [{ id: result.id, version: result.version }],
            apply: async run => { result = run; controller.abort(); return true; },
            failed(_, cause) { throw cause; },
        });
        expect(result.status).toBe("running");
        expect(paths).toEqual(["post /canvas-workflow-runs/r/retry", "post /canvas-workflow-runs/changes"]);
    } finally { apiClient.defaults.adapter = before; }
});

test("失效的运行记录不会阻断同一画布其他运行的同步", async () => {
    const before = apiClient.defaults.adapter;
    const paths: string[] = [];
    const controller = new AbortController();
    apiClient.defaults.adapter = async request => {
        paths.push(request.method + " " + request.url);
        const ok = request.url?.endsWith("/current");
        return { config: request, status: ok ? 200 : 404, statusText: "", headers: {}, data: ok
            ? { code: 0, data: state("current", 5, "succeeded"), msg: "ok" }
            : { code: 404, msg: "运行记录已不存在" } };
    };
    try {
        const failed: string[] = [];
        const applied: string[] = [];
        await observeWorkflowRuns({
            signal: controller.signal,
            pending: () => [{ id: "deleted" }, { id: "current" }],
            apply: async run => { applied.push(run.id); controller.abort(); return true; },
            failed(id) { failed.push(id); },
        });
        expect(applied).toEqual(["current"]);
        expect(failed).toEqual(["deleted"]);
        expect(paths).toEqual(["post /canvas-workflow-runs/changes", "get /canvas-workflow-runs/deleted", "get /canvas-workflow-runs/current"]);
    } finally { apiClient.defaults.adapter = before; }
});

test("按已应用版本分组等待 201 条变化，重复实例共用一次读取，终态停止", async () => {
    const before = apiClient.defaults.adapter;
    const pending = new Map(Array.from({ length: 201 }, (_, i) => [String(i), { id: String(i), version: 3 }]));
    const requests: Array<{ id: string; version?: number }[]> = [];
    const paths: string[] = [];
    apiClient.defaults.adapter = async request => {
        paths.push(request.method + " " + request.url);
        const { items, waitMs } = JSON.parse(request.data);
        expect(waitMs).toBe(15_000);
        requests.push(items);
        const runs = items.map(({ id }: { id: string }) => state(id, 4, "succeeded"));
        return { config: request, status: 200, statusText: "OK", headers: {}, data: { code: 0, data: { runs }, msg: "ok" } };
    };
    try {
        await observeWorkflowRuns({
            signal: new AbortController().signal,
            pending: () => [...pending.values(), ...(pending.has("0") ? [{ id: "0", version: 2 }] : [])],
            apply: async run => pending.delete(run.id),
            failed(_, cause) { throw cause; },
        });
        expect(pending.size).toBe(0);
        expect(requests.map(x => x.length).sort((a,b) => b-a)).toEqual([100, 100, 1]);
        expect(requests.flat().filter(x => x.id === "0")).toEqual([{ id: "0" }]);
        expect(paths).toEqual(Array(3).fill("post /canvas-workflow-runs/changes"));
    } finally { apiClient.defaults.adapter = before; }
});

test("等待通知使用最新已应用版本，换画布取消等待后不写回", async () => {
    const before = apiClient.defaults.adapter;
    const controller = new AbortController();
    const cursors: number[] = [];
    let version = 7;
    apiClient.defaults.adapter = async request => {
        cursors.push(JSON.parse(request.data).items[0].version);
        if (cursors.length === 2) controller.abort();
        return { config: request, status: 200, statusText: "OK", headers: {}, data: { code: 0, data: { runs: [state("r", version + 1, "running")] }, msg: "ok" } };
    };
    try {
        await observeWorkflowRuns({
            signal: controller.signal,
            pending: () => [{ id: "r", version }],
            apply: async run => { version = run.version!; return true; },
            failed(_, cause) { throw cause; },
        });
        expect(cursors).toEqual([7,8]);
        expect(version).toBe(8);
    } finally { apiClient.defaults.adapter = before; }
});

test("立即返回的过期回执不会被写回或触发连续重查", async () => {
    const before = apiClient.defaults.adapter;
    const controller = new AbortController();
    let requests = 0;
    apiClient.defaults.adapter = async request => {
        if (++requests > 1) controller.abort();
        else setTimeout(() => controller.abort(), 100);
        return { config: request, status: 200, statusText: "OK", headers: {}, data: { code: 0, data: { runs: [state("r", 9, "running")] }, msg: "ok" } };
    };
    try {
        await observeWorkflowRuns({
            signal: controller.signal,
            pending: () => [{ id: "r", version: 10 }],
            apply: async () => { throw new Error("过期回执不应应用"); },
            failed(_, cause) { throw cause; },
        });
        expect(requests).toBe(1);
    } finally { apiClient.defaults.adapter = before; }
});
