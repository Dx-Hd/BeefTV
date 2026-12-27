import { expect, test } from "bun:test";
import { apiClient } from "../src/services/api/request";
import { cancelTeamWorkflowRun, confirmTeamWorkflowStep, getTeamWorkflowRun, prepareNextTeamWorkflowStep, prepareRetryTeamWorkflowStep, recoverTeamWorkflowDelivery, startTeamWorkflowRun, type TeamWorkflowRun } from "../src/services/api/team-canvas-workflow-runs";
import { endTeamCanvasSession, startTeamCanvasSession } from "../src/services/team-canvas-session";
import type { TeamSession } from "../src/services/api/team-member";

const auth = { session: "fixture-session", member: { id: "member", teamId: "team", role: "editor", active: true } } as TeamSession;
const waiting: TeamWorkflowRun = { id: "run", teamId: "team", memberId: "member", clientOperationId: "intent", canvasId: "canvas", instanceId: "instance", canvasNodeId: "slot", sourceCanvasRevision: 1, canvasRevision: 2, templateId: "template", templateName: "图片", templateRevision: 1, status: "waiting_confirmation", points: 0, steps: [{ nodeId: "picture", title: "图片", status: "pending" }], outputs: [], createdAt: "2026-01-01T00:00:00Z", updatedAt: "2026-01-01T00:00:00Z" };
const quote = { canvasId: "canvas", nodeId: "slot", canvasRevision: 2, configRevision: 3, pricing: { kind: "image", modelKey: "fixture::image", size: "1024x1024", quality: "standard", rateRevision: 4, points: 8, resolution: "", durationMs: 0, pointsPerSecond: 0 } };
const input = { canvasId: "canvas", instanceId: "instance", canvasRevision: 1, templateRevision: 1, clientOperationId: "intent" };

test("imported waiting runs remain visible without quote, retry or confirmation requests", async () => {
    const previous = apiClient.defaults.adapter;
    const calls: string[] = [];
    const session = startTeamCanvasSession(auth, "canvas");
    apiClient.defaults.adapter = async request => {
        calls.push(`${request.method} ${request.url}`);
        return { config: request, status: 200, statusText: "OK", headers: {}, data: { code: 0, data: { ...waiting, legacyReadOnly: true } } };
    };
    try {
        const old = await getTeamWorkflowRun("run");
        expect(old.status).toBe("waiting_confirmation");
        expect(old.legacyReadOnly).toBe(true);
        await expect(confirmTeamWorkflowStep(old, { beforeSubmit: async () => {}, confirm: async () => true, unchanged: () => true })).rejects.toThrow("历史运行只可查看");
        await expect(prepareNextTeamWorkflowStep(old)).rejects.toThrow("历史运行只可查看");
        await expect(prepareRetryTeamWorkflowStep(old)).rejects.toThrow("历史运行只可查看");
        expect(calls).toEqual(["get /team/canvas-workflow-runs/run"]);
    } finally {
        endTeamCanvasSession(session);
        apiClient.defaults.adapter = previous;
    }
});

test("team workflow submits only after the member confirms the quoted points", async () => {
    const previous = apiClient.defaults.adapter;
    const calls: Array<{ method?: string; url?: string; authorization?: unknown; data?: unknown }> = [];
    let run: TeamWorkflowRun = waiting;
    let persisted = false;
    apiClient.defaults.adapter = async request => {
        calls.push({ method: request.method, url: request.url, authorization: request.headers.get("Authorization"), data: request.data });
        let value: unknown = run;
        if (request.url?.endsWith("/quote")) value = quote;
        if (request.url?.endsWith("/confirm")) { expect(persisted).toBe(true); run = { ...waiting, status: "running", points: 8, chargeId: "charge", taskId: "task" }; value = run; }
        return { config: request, status: 200, statusText: "OK", headers: {}, data: { code: 0, data: value, msg: "ok" } };
    };
    const session = startTeamCanvasSession(auth, "canvas");
    try {
        const started = await startTeamWorkflowRun("template", input);
        let displayed = -1;
        const declined = await confirmTeamWorkflowStep(started, { beforeSubmit: async () => {}, unchanged: () => true, confirm: async value => { displayed = value.pricing.points; return false; } });
        expect(displayed).toBe(8);
        expect(declined).toBeUndefined();
        expect(persisted).toBe(false);
        expect(calls.some(call => call.url?.endsWith("/confirm"))).toBe(false);
        await expect(confirmTeamWorkflowStep(started, { beforeSubmit: async () => { throw new Error("fixture journal unavailable"); }, unchanged: () => true, confirm: async () => true })).rejects.toThrow("journal unavailable");
        expect(calls.some(call => call.url?.endsWith("/confirm"))).toBe(false);
        const submitted = await confirmTeamWorkflowStep(started, { beforeSubmit: async () => { persisted = true; }, unchanged: () => true, confirm: async value => value.pricing.points === 8 });
        expect(submitted?.chargeId).toBe("charge");
        const confirmation = calls.find(call => call.url?.endsWith("/confirm"));
        expect(JSON.parse(String(confirmation?.data))).toEqual({ canvasRevision: 2, configRevision: 3, rateRevision: 4, points: 8 });
        expect(calls.every(call => call.url?.startsWith("/team/") && call.authorization === "Bearer fixture-session")).toBe(true);
        await getTeamWorkflowRun("run");
        expect(calls.filter(call => call.url?.endsWith("/confirm"))).toHaveLength(1);
    } finally {
        endTeamCanvasSession(session);
        apiClient.defaults.adapter = previous;
    }
});

test("changed canvas, stale session, and viewers cannot confirm a workflow charge", async () => {
    const previous = apiClient.defaults.adapter;
    const calls: string[] = [];
    apiClient.defaults.adapter = async request => {
        calls.push(`${request.method} ${request.url}`);
        return { config: request, status: 200, statusText: "OK", headers: {}, data: { code: 0, data: request.url?.endsWith("/quote") ? quote : waiting, msg: "ok" } };
    };
    let session = startTeamCanvasSession(auth, "canvas");
    try {
        await expect(confirmTeamWorkflowStep(waiting, { beforeSubmit: async () => {}, unchanged: () => false, confirm: async () => true })).rejects.toThrow("画布已变化");
        await expect(confirmTeamWorkflowStep(waiting, { beforeSubmit: async () => {}, unchanged: () => true, confirm: async () => {
            endTeamCanvasSession(session);
            session = startTeamCanvasSession({ ...auth, member: { ...auth.member, teamId: "other" } }, "canvas");
            return true;
        } })).rejects.toThrow("团队已切换");
        expect(calls.every(call => !call.endsWith("/confirm"))).toBe(true);
        endTeamCanvasSession(session);
        session = startTeamCanvasSession({ ...auth, member: { ...auth.member, role: "viewer" } }, "canvas");
        const before = calls.length;
        await expect(confirmTeamWorkflowStep(waiting, { beforeSubmit: async () => {}, unchanged: () => true, confirm: async () => true })).rejects.toThrow("没有运行权限");
        await expect(cancelTeamWorkflowRun("run")).rejects.toThrow("没有运行权限");
        await expect(recoverTeamWorkflowDelivery("run")).rejects.toThrow("没有运行权限");
        expect(calls).toHaveLength(before);
    } finally {
        endTeamCanvasSession(session);
        apiClient.defaults.adapter = previous;
    }
});

test("linear image steps confirm their own operation and previous result", async () => {
    const previous = apiClient.defaults.adapter;
    const calls: Array<{ url?: string; data?: unknown }> = [];
    const first: TeamWorkflowRun = { ...waiting, status: "waiting_next", stepCount: 2, stepOperationId: "step:first", taskId: "task:first", steps: [{ nodeId: "picture", title: "图片", status: "succeeded", resourceId: "result:first" }, { nodeId: "picture2", title: "后续图片", status: "pending" }] };
    const second: TeamWorkflowRun = { ...first, status: "waiting_confirmation", canvasNodeId: "slot2", canvasRevision: 4, stepIndex: 1, stepOperationId: "step:second", referenceNodeId: "slot", referenceResourceId: "result:first", taskId: undefined };
    let wrongReference = false;
    apiClient.defaults.adapter = async request => {
        calls.push({ url: request.url, data: request.data });
        let value: unknown = second;
        if (request.url?.endsWith("/quote")) value = { ...quote, nodeId: "slot2", canvasRevision: 4, referenceNodeIds: [wrongReference ? "foreign" : "slot"], pricing: { ...quote.pricing, referenceImages: 1 } };
        if (request.url?.endsWith("/confirm")) value = { ...second, status: "running", points: 8, taskId: "task:second" };
        return { config: request, status: 200, statusText: "OK", headers: {}, data: { code: 0, data: value, msg: "ok" } };
    };
    const session = startTeamCanvasSession(auth, "canvas");
    try {
        const prepared = await prepareNextTeamWorkflowStep(first);
        expect(JSON.parse(String(calls[0].data))).toEqual({ afterStepOperationId: "step:first" });
        wrongReference = true;
        await expect(confirmTeamWorkflowStep(prepared, { beforeSubmit: async () => {}, unchanged: () => true, confirm: async () => true })).rejects.toThrow("积分报价不完整");
        expect(calls.some(call => call.url?.endsWith("/confirm"))).toBe(false);
        wrongReference = false;
        const run = await confirmTeamWorkflowStep(prepared, { beforeSubmit: async () => {}, unchanged: () => true, confirm: async value => value.pricing.points === 8 });
        expect(run?.taskId).toBe("task:second");
        expect(JSON.parse(String(calls.find(call => call.url?.endsWith("/confirm"))?.data))).toEqual({ canvasRevision: 4, configRevision: 3, rateRevision: 4, points: 8, stepOperationId: "step:second" });
    } finally {
        endTeamCanvasSession(session);
        apiClient.defaults.adapter = previous;
    }
});

test("an unknown confirmation result is only checked through the original run", async () => {
    const previous = apiClient.defaults.adapter;
    const calls: string[] = [];
    apiClient.defaults.adapter = async request => {
        calls.push(`${request.method} ${request.url}`);
        if (request.url?.endsWith("/confirm")) throw new Error("fixture network interruption");
        const value = request.url?.endsWith("/quote") ? quote : { ...waiting, status: "checking", points: 8 };
        return { config: request, status: 200, statusText: "OK", headers: {}, data: { code: 0, data: value, msg: "ok" } };
    };
    const session = startTeamCanvasSession(auth, "canvas");
    try {
        await expect(confirmTeamWorkflowStep(waiting, { beforeSubmit: async () => {}, unchanged: () => true, confirm: async () => true })).rejects.toThrow();
        const status = await getTeamWorkflowRun("run");
        expect(status.status).toBe("checking");
        await expect(confirmTeamWorkflowStep(status, { beforeSubmit: async () => {}, unchanged: () => true, confirm: async () => true })).rejects.toThrow("核对原工作流操作");
        expect((await recoverTeamWorkflowDelivery("run")).status).toBe("checking");
        expect(calls).toContain("post /team/canvas-workflow-runs/run/recover-delivery");
        expect(calls.filter(call => call.endsWith("/confirm"))).toHaveLength(1);
    } finally {
        endTeamCanvasSession(session);
        apiClient.defaults.adapter = previous;
    }
});
