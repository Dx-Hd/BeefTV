import { http } from "@/services/api/request";
import type { UpscaleMode } from "@/services/api/media-upscale";

export type UpscalePointRate = {
    mediaType: "image" | "video";
    mode: UpscaleMode;
    model: string;
    scale: number;
    outputFormat: string;
    maxSourcePixels: number;
    pointsPerUnit: number;
    apiCostMicros: number;
};

export type UpscalePointRates = { revision: number; items: UpscalePointRate[] };

export function getUpscalePointRates(signal?: AbortSignal) {
    return http.get<UpscalePointRates>("/settings/upscale-point-rates", { signal });
}

export function saveUpscalePointRates(rates: UpscalePointRates) {
    return http.put<UpscalePointRates>("/settings/upscale-point-rates", rates);
}
