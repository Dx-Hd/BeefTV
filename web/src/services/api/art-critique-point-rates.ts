import { http } from "@/services/api/request";

export type ArtCritiqueStage = "analyze_art_scene" | "review_art_composition" | "review_art_color" | "review_art_lighting" | "review_art_structure" | "aggregate_art_critique" | "ground_art_critique_issues" | "verify_art_critique" | "generate_art_edit_prompts";

export type ArtCritiquePointRate = {
    modelKey: string;
    stage: ArtCritiqueStage;
    pointsPerCall: number;
    apiCostMicros: number;
    maxOutputTokens: number;
    maxRequestBytes: number;
    maxImageBytes: number;
    maxImagePixels: number;
};

export type ArtCritiquePointRates = { revision: number; items: ArtCritiquePointRate[] };

export function getArtCritiquePointRates(signal?: AbortSignal) {
    return http.get<ArtCritiquePointRates>("/settings/art-critique-point-rates", { signal });
}

export function saveArtCritiquePointRates(rates: ArtCritiquePointRates) {
    return http.put<ArtCritiquePointRates>("/settings/art-critique-point-rates", rates);
}
