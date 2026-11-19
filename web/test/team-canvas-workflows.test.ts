import { expect, test } from "bun:test";
import { apiClient } from "../src/services/api/request";
import {
    cancelWorkflowRun, deleteCanvasWorkflow, getCanvasWorkflow, getWorkflowEditor, getWorkflowRun,
    listCanvasWorkflows, listWorkflowOperations, listWorkflowRuns, retryWorkflowRun, saveCanvasWorkflow,
    selectWorkflowImage, startWorkflowRun, updateCanvasWorkflow, validateCanvasWorkflow,
    type WorkflowDefinition,
} from "../src/services/api/canvas-workflows";
import { endTeamCanvasSession, startTeamCanvasSession } from "../src/services/team-canvas-session";
import type { TeamSession } from "../src/services/api/team-member";

const auth = { session: "fixture-session", member: { id: "member", teamId: "team", role: "editor", active: true } } as TeamSession;
const definition: WorkflowDefinition = { version: 1, nodes: [], edges: [], outputNodeIds: [] };
const input = { name: "测试", description: "", definition };

test("team workflow templates use authenticated team routes and never submit personal runs", async () => {
    const previous = apiClient.defaults.adapter;
    const calls: Array<{ method?: string; url?: string; authorization?: unknown }> = [];
    apiClient.defaults.adapter = async request => {
        calls.push({ method: request.method, url: request.url, authorization: request.headers.get("Authorization") });
        return { config: request, status: 200, statusText: "OK", headers: {}, data: { code: 0, data: { id: "template", workflows: [], operations: [], workflow: { ...input, id: "template" }, valid: true, definition }, msg: "ok" } };
    };
    const team = startTeamCanvasSession(auth, "canvas");
    try {
        await listCanvasWorkflows();
        await getCanvasWorkflow("template", { headers: { Authorization: "Bearer stale-session", "X-Test": "fixture" } });
        await saveCanvasWorkflow(input);
        await getWorkflowEditor("template", 1);
        await listWorkflowOperations();
        await validateCanvasWorkflow(definition, undefined, { templateId: "template", templateRevision: 1 });
        await updateCanvasWorkflow("template", { ...input, expectedRevision: 1 });
        await deleteCanvasWorkflow("template");
        expect(calls.map(call => `${call.method} ${call.url}`)).toEqual([
            "get /team/canvas-workflows", "get /team/canvas-workflows/template", "post /team/canvas-workflows",
            "get /team/canvas-workflows/template/editor", "get /team/canvas-workflow-operations",
            "post /team/canvas-workflows/validate", "put /team/canvas-workflows/template", "delete /team/canvas-workflows/template",
        ]);
        expect(calls.every(call => call.authorization === "Bearer fixture-session")).toBe(true);
        const count = calls.length;
        for (const action of [
            () => listWorkflowRuns("template"),
            () => startWorkflowRun("template", { clientOperationId: "operation", inputs: {} }),
            () => getWorkflowRun("run"),
            () => selectWorkflowImage("run", { nodeId: "node", resourceId: "resource" }),
            () => retryWorkflowRun("run"),
            () => cancelWorkflowRun("run"),
        ]) await expect(action()).rejects.toThrow("团队工作流暂不支持运行");
        expect(calls).toHaveLength(count);
    } finally {
        endTeamCanvasSession(team);
        apiClient.defaults.adapter = previous;
    }
});

test("team workflow responses cannot cross a changed team session", async () => {
    const previous = apiClient.defaults.adapter;
    let release!: () => void;
    const pending = new Promise<void>(resolve => { release = resolve; });
    apiClient.defaults.adapter = async request => {
        await pending;
        return { config: request, status: 200, statusText: "OK", headers: {}, data: { code: 0, data: { workflows: [] }, msg: "ok" } };
    };
    const first = startTeamCanvasSession(auth, "canvas");
    let second: ReturnType<typeof startTeamCanvasSession> | undefined;
    try {
        const read = listCanvasWorkflows();
        endTeamCanvasSession(first);
        second = startTeamCanvasSession({ ...auth, member: { ...auth.member, teamId: "other" } }, "canvas");
        release();
        await expect(read).rejects.toThrow("团队已切换");
    } finally {
        if (second) endTeamCanvasSession(second);
        else endTeamCanvasSession(first);
        apiClient.defaults.adapter = previous;
    }
});

test("personal workflow routes retain their existing paths", async () => {
    const previous = apiClient.defaults.adapter;
    const calls: string[] = [];
    apiClient.defaults.adapter = async request => {
        calls.push(request.url || "");
        return { config: request, status: 200, statusText: "OK", headers: {}, data: { code: 0, data: { workflows: [], id: "run" }, msg: "ok" } };
    };
    try {
        await listCanvasWorkflows();
        await startWorkflowRun("template", { clientOperationId: "operation", inputs: {} });
        expect(calls).toEqual(["/canvas-workflows", "/canvas-workflows/template/runs"]);
    } finally {
        apiClient.defaults.adapter = previous;
    }
});
