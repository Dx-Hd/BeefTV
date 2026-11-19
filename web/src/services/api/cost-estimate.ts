import { http } from "@/services/api/request";
import { getTeamCanvasSession, requireCurrentTeamCanvasSession } from "@/services/team-canvas-session";

/** 服务端积分估算；amount 为 null 表示当前参数尚未配置积分。 */
export type CostEstimate = {
    amount: number | null;
    /** 服务端生成的按钮旁积分标签。 */
    label?: string;
    basis: string;
    text: string;
};

export type CostSummary = {
    amount: number;
    priced: number;
    unknown: number;
    approx?: boolean;
    text: string;
};

export type CostEstimateTarget = {
    modelKey: string;
    kind: "image" | "video" | "audio";
    parameters?: Record<string, string>;
    referenceImages?: number;
    referenceVideos?: number;
    referenceAudios?: number;
    text?: string;
};

export type GenerationCostEstimate = {
    items: CostEstimate[];
    summary: CostSummary;
};

/** 只读积分估算，不建任务或扣减积分。 */
export async function estimateGenerationCost(targets: CostEstimateTarget[], signal?: AbortSignal) {
    const team = getTeamCanvasSession();
    if (team) {
        const result = await http.post<GenerationCostEstimate>("/team/points/estimate", { targets }, { signal, headers: { Authorization: `Bearer ${team.auth.session}` } });
        requireCurrentTeamCanvasSession(team);
        return result;
    }
    return http.post<GenerationCostEstimate>("/points/estimate", { targets }, { signal });
}
