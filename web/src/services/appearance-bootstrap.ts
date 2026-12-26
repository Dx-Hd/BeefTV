import { getPublicAppearance, type PublicAppearance } from "@/services/api/appearance";
import { CARBON_BRONZE_SKIN } from "@/lib/skin-themes";
import { commitPublicAppearance, DEFAULT_PUBLIC_APPEARANCE } from "@/stores/use-appearance-store";

const APPEARANCE_BOOTSTRAP_TIMEOUT_MS = 4_000;

export async function resolvePublicAppearance(fetchAppearance: (signal: AbortSignal) => Promise<PublicAppearance> = getPublicAppearance) {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), APPEARANCE_BOOTSTRAP_TIMEOUT_MS);
    try {
        const value = await fetchAppearance(controller.signal);
        return value?.schemaVersion === 7 && typeof value.configured === "boolean" ? value : DEFAULT_PUBLIC_APPEARANCE;
    } catch {
        return DEFAULT_PUBLIC_APPEARANCE;
    } finally {
        clearTimeout(timer);
    }
}

export async function bootstrapAppearance(fetchAppearance?: (signal: AbortSignal) => Promise<PublicAppearance>) {
    const value = await resolvePublicAppearance(fetchAppearance);
    return commitPublicAppearance(value.configured ? value : {
        ...DEFAULT_PUBLIC_APPEARANCE, skinId: CARBON_BRONZE_SKIN.id, activeSkin: CARBON_BRONZE_SKIN,
    });
}

export async function bootstrapTeamAppearance(fetchAppearance?: (signal: AbortSignal) => Promise<PublicAppearance>) {
    const value = await resolvePublicAppearance(fetchAppearance);
    // 独立登录页没有站点配置时沿用原样式，不套用个人工作台主题。
    if (!value.configured) return DEFAULT_PUBLIC_APPEARANCE;
    const appearance = commitPublicAppearance(value);
    if (typeof document !== "undefined") document.title = `${appearance.brandName} 团队空间`;
    return appearance;
}
