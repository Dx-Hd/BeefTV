import type { DiagnosticPreview } from "@/services/diagnostics/diagnostics-api";

export function diagnosticsSummary(preview: DiagnosticPreview) {
    const parts: string[] = [];
    const append = (key: string, title: string, count: number | undefined, measure: string) => {
        const source = preview.collectors?.[key];
        if (source?.status === "unavailable") {
            parts.push(title + "未采集");
        } else if (source?.status === "failed") {
            parts.push(title + "读取失败");
        } else if (source?.status === "partial" || source?.status === "truncated") {
            parts.push(title + "已采集 " + source.records + measure);
        } else if (count !== undefined) {
            parts.push(title + " " + count + measure);
        }
    };
    append("tasks", "生成任务", preview.taskCount, " 个");
    append("upstreamCalls", "媒体请求", preview.apiCallCount, " 次");
    append("assistantTurns", "助手记录", preview.assistantTurnCount, " 轮");
    append("clientEvents", "前端日志", preview.collectors?.clientEvents?.records, " 条");
    return parts.join("，") + "。";
}
