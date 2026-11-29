import { expect, test } from "bun:test";
import { applyTeamUnsentRefundOutcome, canvasGenerationTaskNodes } from "../src/pages/canvas/canvas-generation-failure";
import { canvasNodeFailureExplanation } from "../src/lib/canvas/canvas-depth-capture";
import { CanvasNodeType, type CanvasNodeData } from "../src/types/canvas";
import type { GenerationTask } from "../src/stores/use-config-store";

const savedNode = (): CanvasNodeData => ({
    id: "clip",
    title: "镜头",
    type: CanvasNodeType.Video,
    position: { x: 0, y: 0 },
    width: 320,
    height: 180,
    metadata: {
        taskId: "task-1",
        taskOutcome: { phase: "retrievable", regenerate: "blocked", reason: "delivery_pending" },
    },
});

test("后端已判定结果不可取回时，前端不能再把它改回「继续取回」", () => {
    const [synced] = canvasGenerationTaskNodes([savedNode()], "clip", {
        id: "task-1",
        type: "canvas_video",
        status: "succeeded",
        outcome: { phase: "failed", regenerate: "blocked", reason: "result_unrecoverable" },
        error: "生成结果已不可取回",
    } as GenerationTask);
    expect(synced.metadata?.taskOutcome).toEqual({ phase: "failed", regenerate: "blocked", reason: "result_unrecoverable" });
    expect(synced.metadata?.status).toBe("error");
    expect(synced.metadata?.errorDetails).toContain("不可取回");
});

test("团队失败节点使用与它绑定的未提交退款结论", () => {
    const node = savedNode();
    node.metadata = {
        ...node.metadata,
        status: "error",
        taskStatus: "failed",
        errorDetails: "未能连接服务，本次请求尚未提交。",
        taskErrorCode: "request_not_sent",
        taskOutcome: { phase: "failed", regenerate: "confirm", reason: "result_unrecoverable" },
    };
    const other = { ...node, id: "other" };
    const nodes = [node, other];
    const task = {
        id: "task-1", type: "canvas_team_media", status: "failed", clientContext: { nodeId: node.id },
        outcome: { phase: "failed", regenerate: "confirm", reason: "request_not_sent_refunded" },
    } as GenerationTask;
    const updated = applyTeamUnsentRefundOutcome(nodes, task);
    expect(canvasNodeFailureExplanation(updated[0]).reason).toBe("请求未提交，积分已退回");
    expect(canvasNodeFailureExplanation(updated[0]).action).toBe("");
    expect(updated[0].metadata?.taskOutcome?.regenerate).toBe("confirm");
    expect(updated[1]).toBe(other);
    expect(applyTeamUnsentRefundOutcome(updated, task)).toBe(updated);

    const unconfirmed = { ...task, outcome: node.metadata.taskOutcome };
    expect(applyTeamUnsentRefundOutcome(nodes, unconfirmed)).toBe(nodes);
    expect(canvasNodeFailureExplanation(node).reason).not.toBe("请求未提交，积分已退回");
    const replacement = [{ ...node, metadata: { ...node.metadata, taskId: "task-2" } }];
    expect(applyTeamUnsentRefundOutcome(replacement, task)).toBe(replacement);
});
