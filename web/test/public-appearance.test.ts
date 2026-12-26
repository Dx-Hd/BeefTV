import { afterEach, expect, test } from "bun:test";
import { buildWorkspaceNav } from "@/components/layout/workspace-nav-config";
import { CARBON_BRONZE_SKIN, DEFAULT_CLASSIC_SKIN, cloneSkinDefinition, skinCSSVariables } from "@/lib/skin-themes";
import { apiClient } from "@/services/api/request";
import { getWorkspaceBootstrap } from "@/services/api/workspace";
import { bootstrapAppearance, bootstrapTeamAppearance, resolvePublicAppearance } from "@/services/appearance-bootstrap";
import {
    DEFAULT_PUBLIC_APPEARANCE, appearanceLogoURL, normalizePublicAppearance, useAppearanceStore,
} from "@/stores/use-appearance-store";
import { defaultFeatureAvailability, useUserStore } from "@/stores/use-user-store";

const adapter = apiClient.defaults.adapter;
const initial = useAppearanceStore.getState();
const user = useUserStore.getState();
afterEach(() => {
    apiClient.defaults.adapter = adapter;
    useAppearanceStore.setState(initial);
    useUserStore.setState(user);
});

test("team login and workspace consume the same public contract and only selected media", async () => {
    const calls: string[] = [];
    const activeSkin = cloneSkinDefinition(DEFAULT_CLASSIC_SKIN);
    activeSkin.id = "film";
    activeSkin.tokens.dark.primary = "#ab12cc";
    const darkLogoUrl = "/api/public/appearance/assets/logo-dark?v=ab12";
    const appearance = {
        ...DEFAULT_PUBLIC_APPEARANCE, configured: true, brandName: "  片场  ", brandSlug: "Film-Studio",
        activeSkin, skinId: "film", darkLogoUrl, logoUrl: darkLogoUrl, darkLogoConfigured: true, logoConfigured: true,
        authVideoUrl: "/api/public/appearance/assets/video?v=ab12", authVideoConfigured: true,
        updatedBy: "not-for-public", logoResourceId: "private-image", seoTitle: "片场首页",
    };
    apiClient.defaults.adapter = async config => {
        calls.push([config.method, config.url, config.signal instanceof AbortSignal].join(" "));
        return { status: 200, statusText: "OK", headers: {}, config, data: { code: 0, msg: "ok", data: { appearance } } };
    };
    const before = await bootstrapTeamAppearance();
    const after = await bootstrapAppearance();
    expect(calls).toEqual(["get /public/appearance true", "get /public/appearance true"]);
    expect(after).toEqual(before);
    expect(useAppearanceStore.getState().appearance).toEqual(before);
    expect(after.brandName).toBe("片场");
    expect(after.seoTitle).toBe("片场首页");
    expect(after.brandSlug).toBe("film-studio");
    expect(after).not.toHaveProperty("logoResourceId");
    expect(after).not.toHaveProperty("updatedBy");
    expect(skinCSSVariables(after.activeSkin, "dark")["--primary"]).toBe("#ab12cc");
    expect(appearanceLogoURL(before, "light")).toBe(darkLogoUrl);
    expect(appearanceLogoURL(after, "dark")).toBe(darkLogoUrl);
    expect(after.authVideoUrl).toBe(appearance.authVideoUrl);
    expect(after.authVideoPosterUrl).toBe("");
});

test("missing, outdated or unreachable configuration preserves both existing startup themes", async () => {
    const before = await bootstrapTeamAppearance(async () => ({ ...DEFAULT_PUBLIC_APPEARANCE, brandName: "未启用" }));
    expect(before).toEqual(DEFAULT_PUBLIC_APPEARANCE);
    expect(useAppearanceStore.getState()).toEqual(initial);
    const desktop = await bootstrapAppearance(async () => DEFAULT_PUBLIC_APPEARANCE);
    expect(desktop.activeSkin.id).toBe(CARBON_BRONZE_SKIN.id);
    expect(desktop.brandName).toBe(DEFAULT_PUBLIC_APPEARANCE.brandName);
    const old = await bootstrapAppearance(async () => ({ ...DEFAULT_PUBLIC_APPEARANCE, schemaVersion: 1, configured: true, brandName: "旧配置" }));
    expect(old).toEqual(desktop);
    expect(await bootstrapAppearance(async () => { throw new Error("offline"); })).toEqual(desktop);
    apiClient.defaults.adapter = async config => ({
        status: 200, statusText: "OK", headers: {}, config,
        data: { code: 403, msg: "refused", data: { appearance: { ...DEFAULT_PUBLIC_APPEARANCE, configured: true } } },
    });
    expect(await resolvePublicAppearance()).toEqual(DEFAULT_PUBLIC_APPEARANCE);
});

test("unsafe URLs and invalid style tokens never reach image attributes or CSS", () => {
    const activeSkin = cloneSkinDefinition(CARBON_BRONZE_SKIN);
    activeSkin.tokens.dark.primary = "url(https://example.org/)";
    const appearance = normalizePublicAppearance({
        configured: true, activeSkin, brandSlug: "bad/slug", logoConfigured: true, darkLogoConfigured: true,
        logoUrl: "//example.org/logo", darkLogoUrl: "/api/public/appearance/assets/logo-dark?v=abc&other=1",
        authVideoConfigured: true, authVideoUrl: "/api/resources/other/file", authVideoPosterConfigured: true,
        authVideoPosterUrl: "/api/public/appearance/assets/video?v=ab12",
    });
    expect(appearance.activeSkin.id).toBe(DEFAULT_CLASSIC_SKIN.id);
    expect(appearance.logoConfigured).toBe(false);
    expect(appearance.darkLogoConfigured).toBe(false);
    expect(appearance.logoUrl).toBe(DEFAULT_PUBLIC_APPEARANCE.logoUrl);
    expect(appearance.authVideoConfigured).toBe(false);
    expect(appearance.authVideoPosterConfigured).toBe(false);
    expect(appearance.brandSlug).toBe(DEFAULT_PUBLIC_APPEARANCE.brandSlug);
    const tooLarge = cloneSkinDefinition(CARBON_BRONZE_SKIN);
    tooLarge.tokens.components.buttonRadius = 10000;
    expect(normalizePublicAppearance({ activeSkin: tooLarge }).activeSkin.id).toBe(DEFAULT_CLASSIC_SKIN.id);
});

test("bootstrap feature availability updates navigation without changing personal storage or access rights", async () => {
    const features = { ...defaultFeatureAvailability, timelineTranscriptionEnabled: true, pluginCenterEnabled: false };
    apiClient.defaults.adapter = async config => ({
        status: 200, statusText: "OK", headers: {}, config, data: {
            code: 0, msg: "ok", data: { profile: "local", storageMode: "local", features },
        },
    });
    const payload = await getWorkspaceBootstrap();
    user.setStorageMode(payload.storageMode);
    user.setFeatures(payload.features);
    const session = useUserStore.getState();
    expect(session.features.timelineTranscriptionEnabled).toBe(true);
    expect(session.storageMode).toBe("local");
    const ids = buildWorkspaceNav(session.features, true, "片场").groups.flatMap(group => group.items.map(item => item.id));
    expect(ids).not.toContain("plugins");
    expect(ids).not.toContain("settings:team");
    expect(ids).not.toContain("settings:points");
    expect(ids).toContain("settings:channels");
    user.clearSession();
    expect(useUserStore.getState().features).toEqual(defaultFeatureAvailability);
});
