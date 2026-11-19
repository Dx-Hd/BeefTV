import { http } from "@/services/api/request";

export type VideoReferencePointRate = { frameRoles?: string; operation?: string; referenceImages: number; referenceVideos: number; referenceAudios: number; generateAudio: boolean; pointsPerSecond: number; apiCostMicros: number };

export type PointRate = {
    modelKey: string;
    resolution: string;
    pointsPerSecond: number;
    apiCostMicros: number;
    allowPortrait?: boolean;
    allowGenerateAudio?: boolean;
    allowImageReferences?: boolean;
    allowVideoReferences?: boolean;
    allowAudioReferences?: boolean;
    referenceRates?: VideoReferencePointRate[];
};

export type PointRates = { revision: number; referencePricingVersion?: number; items: PointRate[] };
export type ImageAdvancedPointRate = { referenceImages: number; hasMask: boolean; transparentBackground: boolean; pointsPerImage: number; apiCostMicros: number };
export type ImagePointRate = { modelKey: string; size: string; quality: string; pointsPerImage: number; apiCostMicros: number; allowReferenceImage?: boolean; referenceRates?: { referenceImages: number; pointsPerImage: number; apiCostMicros: number }[]; advancedRates?: ImageAdvancedPointRate[] };
export type ImagePointRates = { revision: number; referencePricingVersion?: number; advancedPricingVersion?: number; items: ImagePointRate[] };
export type AudioAdvancedPointRate = { audioSpeed: string; audioPitch: string; audioVolume: string; referenceAudios: number; samePrice: boolean; pointsPerThousand?: number; apiCostMicrosPerThousand?: number };
export type AudioPointRate = { modelKey: string; voice: string; format: string; pointsPerThousand: number; apiCostMicrosPerThousand: number; advancedRates?: AudioAdvancedPointRate[] };
export type AudioPointRates = { revision: number; advancedPricingVersion?: number; items: AudioPointRate[] };
export type TextPointRate = { modelKey: string; pointsPerCall: number; maxOutputTokens: number };
export type TextPointRates = { revision: number; items: TextPointRate[] };

export function getPointRates(signal?: AbortSignal) {
    return http.get<PointRates>("/settings/point-rates", { signal });
}

export function savePointRates(rates: PointRates) {
    return http.put<PointRates>("/settings/point-rates", rates);
}

export function getImagePointRates(signal?: AbortSignal) {
    return http.get<ImagePointRates>("/settings/image-point-rates", { signal });
}

export function saveImagePointRates(rates: ImagePointRates) {
    return http.put<ImagePointRates>("/settings/image-point-rates", rates);
}

export function getAudioPointRates(signal?: AbortSignal) {
    return http.get<AudioPointRates>("/settings/audio-point-rates", { signal });
}

export function saveAudioPointRates(rates: AudioPointRates) {
    return http.put<AudioPointRates>("/settings/audio-point-rates", rates);
}

export function getTextPointRates(signal?: AbortSignal) {
    return http.get<TextPointRates>("/settings/text-point-rates", { signal });
}

export function saveTextPointRates(rates: TextPointRates) {
    return http.put<TextPointRates>("/settings/text-point-rates", rates);
}
