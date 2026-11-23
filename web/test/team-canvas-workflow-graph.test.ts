import { expect, test } from "bun:test";
import { apiClient } from "../src/services/api/request";
import { confirmTeamWorkflowStep, prepareNextTeamWorkflowStep, type TeamWorkflowRun } from "../src/services/api/team-canvas-workflow-runs";
import { endTeamCanvasSession, startTeamCanvasSession } from "../src/services/team-canvas-session";
import type { TeamSession } from "../src/services/api/team-member";

test("independent roots and non-adjacent branch references retain their own confirmations", async () => {
    const auth = { session: "fixture-session", member: { id: "member", teamId: "team", role: "editor", active: true } } as TeamSession;
    const base: TeamWorkflowRun = { id: "run", teamId: "team", memberId: "member", clientOperationId: "intent", canvasId: "canvas", instanceId: "instance", canvasNodeId: "slot-first", sourceCanvasRevision: 1, canvasRevision: 2, templateId: "template", templateName: "分支", templateRevision: 1, status: "waiting_next", points: 8, stepCount: 3, stepOperationId: "step:first", steps: [{ nodeId: "first", title: "首图", status: "succeeded", resourceId: "first-result" }, { nodeId: "root", title: "独立图", status: "pending" }, { nodeId: "branch", title: "分支", status: "pending" }], outputs: [], createdAt: "2026-01-01T00:00:00Z", updatedAt: "2026-01-01T00:00:00Z" };
    const independent: TeamWorkflowRun = { ...base, status: "waiting_confirmation", canvasNodeId: "slot-root", canvasRevision: 4, stepIndex: 1, stepOperationId: "step:root", points: 0 };
    const branch: TeamWorkflowRun = { ...independent, canvasNodeId: "slot-branch", canvasRevision: 6, stepIndex: 2, stepOperationId: "step:branch", referenceNodeId: "slot-first", referenceResourceId: "first-result" };
    const previous = apiClient.defaults.adapter;
    const confirmations: Array<Record<string, unknown>> = [];
    let current = independent;
    apiClient.defaults.adapter = async request => {
        let value: unknown = current;
        if (request.url?.endsWith("/quote")) value = { canvasId: "canvas", nodeId: current.canvasNodeId, canvasRevision: current.canvasRevision, configRevision: 3, referenceNodeIds: current.referenceNodeId ? [current.referenceNodeId] : [], pricing: { kind: "image", modelKey: "fixture::image", rateRevision: 4, points: 8, referenceImages: current.referenceNodeId ? 1 : 0 } };
        if (request.url?.endsWith("/confirm")) { confirmations.push(JSON.parse(String(request.data))); value = { ...current, status: "running", points: 8, taskId: `task:${current.stepIndex}` }; }
        return { config: request, status: 200, statusText: "OK", headers: {}, data: { code: 0, data: value, msg: "ok" } };
    };
    const session = startTeamCanvasSession(auth, "canvas");
    try {
        const next = await prepareNextTeamWorkflowStep(base);
        expect(next.referenceNodeId).toBeUndefined();
        await confirmTeamWorkflowStep(next, { beforeSubmit: async () => {}, unchanged: () => true, confirm: async value => value.pricing.referenceImages === 0 });
        current = branch;
        await confirmTeamWorkflowStep(branch, { beforeSubmit: async () => {}, unchanged: () => true, confirm: async value => value.referenceNodeIds?.[0] === "slot-first" });
        expect(confirmations.map(item => item.stepOperationId)).toEqual(["step:root", "step:branch"]);
        expect(confirmations.map(item => item.canvasRevision)).toEqual([4, 6]);
    } finally {
        endTeamCanvasSession(session);
        apiClient.defaults.adapter = previous;
    }
});

test("multi-image confirmations retain order and reject changed quotes", async () => {
    const auth = { session: "fixture-session", member: { id: "member", teamId: "team", role: "editor", active: true } } as TeamSession;
    const run: TeamWorkflowRun = { id: "run", teamId: "team", memberId: "member", clientOperationId: "intent", canvasId: "canvas", instanceId: "instance", canvasNodeId: "slot-final", sourceCanvasRevision: 1, canvasRevision: 6, templateId: "template", templateName: "多图", templateRevision: 1, status: "waiting_confirmation", points: 0, stepCount: 3, stepIndex: 2, stepOperationId: "step:final", referenceNodeId: "slot-a", referenceResourceId: "resource-a", referenceNodeIds: ["slot-a", "slot-b"], referenceResourceIds: ["resource-a", "resource-b"], steps: [{ nodeId: "a", title: "A", status: "succeeded" }, { nodeId: "b", title: "B", status: "succeeded" }, { nodeId: "final", title: "最终图", status: "pending" }], outputs: [], createdAt: "2026-01-01T00:00:00Z", updatedAt: "2026-01-01T00:00:00Z" };
    const previous = apiClient.defaults.adapter;
    let reversed = true, submits = 0;
    apiClient.defaults.adapter = async request => {
        let value: unknown;
        if (request.url?.endsWith("/quote")) value = { canvasId: "canvas", nodeId: run.canvasNodeId, canvasRevision: run.canvasRevision, configRevision: 3, referenceNodeIds: reversed ? ["slot-b", "slot-a"] : ["slot-a", "slot-b"], pricing: { kind: "image", modelKey: "fixture::image", rateRevision: 4, points: 12, referenceImages: 2 } };
        else { submits++; value = { ...run, status: "running", points: 12, taskId: "task" }; }
        return { config: request, status: 200, statusText: "OK", headers: {}, data: { code: 0, data: value, msg: "ok" } };
    };
    const session = startTeamCanvasSession(auth, "canvas");
    const options = { beforeSubmit: async () => {}, unchanged: () => true, confirm: async () => true };
    try {
        await expect(confirmTeamWorkflowStep(run, options)).rejects.toThrow("积分报价不完整");
        expect(submits).toBe(0);
        reversed = false;
        const result = await confirmTeamWorkflowStep(run, options);
        expect(result?.referenceNodeIds).toEqual(["slot-a", "slot-b"]);
        expect(result?.referenceResourceIds).toEqual(["resource-a", "resource-b"]);
        expect(submits).toBe(1);
    } finally {
        endTeamCanvasSession(session);
        apiClient.defaults.adapter = previous;
    }
});
