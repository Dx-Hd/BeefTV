import { useMemo } from "react";

import { useGenerationCostEstimate } from "@/components/generation/generation-cost-badge";
import { referencedAssetIdsInPrompt } from "@/lib/canvas/canvas-resource-references";
import { canvasNodeCostTarget, formatInlineCostEstimate } from "@/lib/generation-cost-estimate";
import type { ModelRequirements } from "@/lib/model-selection";
import type { AiConfig } from "@/stores/use-config-store";
import type { CanvasGenerationMode } from "@/types/canvas";

export function useCanvasPromptCost({ mode, config, prompt, authoredPrompt, team, input, refreshKey }: {
    mode: CanvasGenerationMode;
    config: AiConfig;
    prompt: string;
    authoredPrompt: string;
    team: boolean;
    input: ModelRequirements["input"];
    refreshKey: number;
}) {
    const { imageCount = 0, characterCount = 0, videoCount = 0, audioCount = 0 } = input || {};
    const teamTextNeedsQuote = team && mode === "text";
    const teamMediaNeedsQuote = team && mode !== "text" && (characterCount > 0 || referencedAssetIdsInPrompt(authoredPrompt).length > 0);
    const costTarget = useMemo(() => teamMediaNeedsQuote ? null : canvasNodeCostTarget({
        mode, config, prompt, referenceImages: imageCount + characterCount, referenceVideos: videoCount, referenceAudios: audioCount,
    }), [mode, config, prompt, imageCount, characterCount, videoCount, audioCount, teamMediaNeedsQuote]);
    const estimate = useGenerationCostEstimate(costTarget, { refreshKey });
    const costDisplay = teamTextNeedsQuote
        ? { label: "积分待报价", tooltip: "确认生成前将核对文本生成的积分" }
        : teamMediaNeedsQuote
            ? { label: "积分待报价", tooltip: "确认生成前将计算引用素材的积分" }
            : formatInlineCostEstimate(estimate);
    return { costDisplay, teamTextNeedsQuote };
}
