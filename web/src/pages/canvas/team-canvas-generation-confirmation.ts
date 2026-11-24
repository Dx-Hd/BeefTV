import { withTeamAvailablePoints } from "@/components/team/team-available-points";
import { createElement } from "react";
import type { TeamGenerationBatchQuote } from "@/services/api/team-member";

export function teamBatchGenerationConfirmation(quote: TeamGenerationBatchQuote) {
    const summary = `本次生成 ${quote.totalTasks} 项，预计使用 ${quote.totalPoints} 积分。`;
    const prompts = quote.items.flatMap((item, index) => item.quote.effectivePrompt ? [{ index, text: item.quote.effectivePrompt }] : []);
    const details = createElement("div", null, summary, ...prompts.map(({ index, text }) => createElement("details", { key: index },
        createElement("summary", null, `查看第 ${index + 1} 项实际发送的提示词`),
        createElement("pre", { style: { whiteSpace: "pre-wrap", overflowWrap: "anywhere", maxHeight: 240, overflowY: "auto" } }, text),
    )));
    return withTeamAvailablePoints(details, quote.totalPoints);
}
