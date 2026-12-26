import { expect, test } from "bun:test";
import { diagnosticsSummary } from "@/pages/settings/diagnostics-summary";

test("诊断预览区分真实零次、没有采集、读取失败和截断", () => {
    const summary = diagnosticsSummary({
        clientEventLimit: 500, taskCount: 0, taskLogCount: 0, apiCallCount: 0,
        assistantTurnCount: 0, estimatedBytes: 512, willTruncate: true,
        collectors: {
            tasks: { status: "complete", records: 0 },
            upstreamCalls: { status: "unavailable", records: 0 },
            assistantTurns: { status: "failed", records: 0 },
            clientEvents: { status: "truncated", records: 500 },
        },
    });
    expect(summary).toContain("生成任务 0 个");
    expect(summary).toContain("媒体请求未采集");
    expect(summary).not.toContain("0 次");
    expect(summary).toContain("助手记录读取失败");
    expect(summary).toContain("前端日志已采集 500 条");
});
