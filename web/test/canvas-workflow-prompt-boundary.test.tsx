import { expect, spyOn, test } from "bun:test";
import * as workflowState from "@/services/team-canvas-workflow-state";
import { endTeamCanvasSession, startTeamCanvasSession } from "@/services/team-canvas-session";
import type { TeamSession } from "@/services/api/team-member";
import type { TeamWorkflowRun } from "@/services/api/team-canvas-workflow-runs";
import { renderToStaticMarkup } from "react-dom/server";
import { CanvasFrameNode } from "@/components/canvas/canvas-frame-node";
import { ReusableWorkflowNode } from "@/components/canvas/nodes/reusable-workflow-node";
import { createWorkflowInstance } from "@/lib/canvas/reusable-workflow-instance";
import type { CanvasWorkflow, WorkflowRun } from "@/services/api/canvas-workflows";

const template: CanvasWorkflow = { id: "test", name: "人物替换", description: "", createdAt: "", updatedAt: "", definition: { version: 1, nodes: [
    { id: "in", role: "input", title: "动作参考", mediaType: "video", resourceId: "old" },
    { id: "depth", role: "depth", title: "深度", mediaType: "video" },
    { id: "out", role: "generation", title: "生成结果", mediaType: "video", sourceTaskId: "source" },
], edges: [{ fromNodeId: "in", toNodeId: "depth" }, { fromNodeId: "depth", toNodeId: "out" }], outputNodeIds: ["out"] } };
const noop = () => {};

test("archived team confirmations show read-only progress without billing or stop buttons", () => {
    const graph = createWorkflowInstance(template, { x: 0, y: 0 });
    const auth = { session: "test-session", member: { teamId: "team", id: "owner", role: "owner", active: true } } as TeamSession;
    const session = startTeamCanvasSession(auth, "canvas");
    const run = { memberId: "owner", status: "waiting_confirmation", steps: [{ nodeId: "depth", status: "succeeded" }], legacyReadOnly: true } as TeamWorkflowRun;
    const state = spyOn(workflowState, "useTeamWorkflowState").mockReturnValue({ phase: "ready", run });
    try {
        const render = () => renderToStaticMarkup(<ReusableWorkflowNode node={graph.control} nodes={graph.nodes} readOnly={false} onAction={async () => {}} onValue={async () => {}} onUploadBusy={noop} onError={noop} />);
        const html = render();
        expect(html).toContain("历史记录（只读）");
        expect(html).toContain('aria-valuenow="1"');
        expect(html).not.toContain("确认积分");
        expect(html).not.toContain("停止");
        state.mockReturnValue({ phase: "ready", run: { ...run, legacyReadOnly: false } });
        expect(render()).toContain("确认积分");
    } finally {
        state.mockRestore();
        endTeamCanvasSession(session);
    }
});

test("workflow header sits outside the frame and keeps its screen size", () => {
    const graph = createWorkflowInstance(template, { x: 0, y: 0 });
    const html = renderToStaticMarkup(<CanvasFrameNode data={graph.frame} scale={0.25} childNodes={graph.nodes.slice(1)} isSelected={false} isDropTarget={false} readOnly onMouseDown={noop} onResize={noop} onToggleCollapsed={noop} onFolderStyleChange={noop} onTitleChange={noop} onContextMenu={noop} />);
    expect(html).toMatch(/data-canvas-frame-header[^>]*bottom-full[^>]*transform:scale\(var\(--canvas-live-inverse-scale, 4\)\)/);
    expect(html).not.toContain("data-canvas-frame-count");
});

test("workflow progress counts executable steps and presents a running command", () => {
    const graph = createWorkflowInstance(template, { x: 0, y: 0 });
    graph.control.metadata!.reusableWorkflow!.run = { id: "run", status: "running", steps: [{ nodeId: "in", status: "succeeded" }, { nodeId: "depth", status: "succeeded" }, { nodeId: "out", status: "running" }] } as WorkflowRun;
    const html = renderToStaticMarkup(<ReusableWorkflowNode node={graph.control} nodes={graph.nodes} readOnly={false} onAction={async () => {}} onValue={async () => {}} onUploadBusy={noop} onError={noop} />);
    expect(html).toContain('aria-label="工作流执行进度"');
    expect(html).toContain('aria-valuemax="2"');
    expect(html).toContain('aria-valuenow="1"');
    expect(html).toContain("运行中");
    expect(html).not.toContain("重新运行");
    expect(html).not.toContain("运行将使用模型额度");
    expect(html).not.toContain("个生成步骤");
    expect(html).not.toContain("输入 ");
    expect(html).toMatch(/justify-end[^>]*data-workflow-actions/);
    expect(html).toContain("text-2xl");
});
