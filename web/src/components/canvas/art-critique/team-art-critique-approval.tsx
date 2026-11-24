import { TeamAvailablePoints } from "@/components/team/team-available-points";
import { AppModal } from "@/components/ui/product/app-modal";
import type { TeamArtCritiqueQuote } from "@/services/team-art-critique-execution";

const stageLabels: Record<string, string> = {
    analyze_art_scene: "场景分析",
    review_art_composition: "构图检查",
    review_art_color: "色彩检查",
    review_art_lighting: "光影检查",
    review_art_structure: "结构检查",
    aggregate_art_critique: "汇总建议",
    ground_art_critique_issues: "定位问题",
    verify_art_critique: "复核问题",
    generate_art_edit_prompts: "生成修改建议",
};

export function TeamArtCritiqueApproval({ quote, decide }: { quote?: TeamArtCritiqueQuote; decide: (confirmed: boolean) => void }) {
    return <AppModal
        open={Boolean(quote)}
        title="确认批改积分"
        okText="确认"
        cancelText="取消"
        onOk={() => decide(true)}
        onCancel={() => decide(false)}
        maskClosable={false}
    >
        <p>{quote ? `${stageLabels[quote.pricing.stage] || "批改阶段"}：${quote.pricing.points} 积分` : ""}</p>
        {quote && <TeamAvailablePoints required={quote.pricing.points} />}
    </AppModal>;
}
