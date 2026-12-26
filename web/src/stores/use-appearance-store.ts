import { create } from "zustand";

import { resolveEmbeddedAssetUrl } from "@/lib/embedded-runtime";
import type { PublicAppearance } from "@/services/api/appearance";
import { applySkinTheme, DEFAULT_CLASSIC_SKIN, normalizeSkinDefinition, SKIN_COMPONENT_NUMBER_FIELDS } from "@/lib/skin-themes";

export const DEFAULT_PUBLIC_APPEARANCE: PublicAppearance = {
    schemaVersion: 7,
    brandName: "DXTV",
    brandSlug: "beeftv",
    authHeroTitle: "让一个故事，\n从文字走向银幕。",
    authHeroDescription: "",
    logoUrl: "/beef-logo.png",
    darkLogoUrl: "/beef-logo.png",
    logoFrameEnabled: false,
    authVideoUrl: "https://boss-shjd.biliapi.net/updream/aniforge/video/video_bbcb00bd-650d-4249-9346-5cd21fd2484c_m1hc-u0-1pu13x-3v1s.mp4",
    authVideoPosterUrl: "https://i0.hdslb.com/bfs/aitool/aniforge/image/02933f26-5f1b-49ff-a811-b7f95ee5e5b8_m1hc-u0-sau.jpg",
    authVideoAutoplay: true,
    skinId: "classic",
    activeSkin: DEFAULT_CLASSIC_SKIN,
    seoTitle: "DXTV",
    seoDescription: "DXTV，本地优先的开源 AI 视频创作工作台。",
    seoKeywords: "",
    footerCopyright: `© ${new Date().getFullYear()} DXTV. Open source video studio.`,
    icpFilingEnabled: false,
    icpFilingNumber: "",
    logoConfigured: false,
    darkLogoConfigured: false,
    authVideoConfigured: false,
    authVideoPosterConfigured: false,
    configured: false,
    revision: "builtin",
};

type AppearanceStore = {
    appearance: PublicAppearance;
    resolved: boolean;
    setAppearance: (appearance: PublicAppearance) => void;
};

export const useAppearanceStore = create<AppearanceStore>((set) => ({
    appearance: DEFAULT_PUBLIC_APPEARANCE,
    resolved: false,
    setAppearance: (appearance) => set({ appearance, resolved: true }),
}));

export function normalizePublicAppearance(value?: Partial<PublicAppearance> | null): PublicAppearance {
    const brandName = normalizeAppearanceCopy(value?.brandName, "").replace(/\n/g, " ").slice(0, 80);
    const brandSlug = normalizeBrandSlug(value?.brandSlug);
    const authHeroTitle = normalizeAppearanceCopy(value?.authHeroTitle, DEFAULT_PUBLIC_APPEARANCE.authHeroTitle);
    const authHeroDescription = normalizeAppearanceCopy(value?.authHeroDescription, DEFAULT_PUBLIC_APPEARANCE.authHeroDescription, true);
    const primary = value?.logoConfigured === true ? appearanceAsset(value.logoUrl, ["logo", "logo-dark"]) : "";
    const secondary = value?.darkLogoConfigured === true ? appearanceAsset(value.darkLogoUrl, ["logo-dark"]) : "";
    const video = value?.authVideoConfigured === true ? appearanceAsset(value.authVideoUrl, ["video"]) : "";
    const poster = value?.authVideoPosterConfigured === true ? appearanceAsset(value.authVideoPosterUrl, ["poster"]) : "";
    const customLogo = Boolean(primary || secondary);
    const logoUrl = primary || secondary || DEFAULT_PUBLIC_APPEARANCE.logoUrl;
    const darkLogoUrl = secondary || logoUrl;
    const skin = normalizeSkinDefinition(value?.activeSkin);
    const activeSkin = SKIN_COMPONENT_NUMBER_FIELDS.every(({ key, min, max }) => {
        const n = skin.tokens.components[key];
        return Number.isInteger(n) && n >= min && n <= max;
    }) ? skin : DEFAULT_CLASSIC_SKIN;
    const resolvedBrandName = brandName || DEFAULT_PUBLIC_APPEARANCE.brandName;
    const seoTitle = normalizeAppearanceCopy(value?.seoTitle, resolvedBrandName);
    const seoDescription = normalizeAppearanceCopy(value?.seoDescription, `${resolvedBrandName}，面向 AI 影视与短剧创作的工作台。`, true);
    const seoKeywords = normalizeAppearanceCopy(value?.seoKeywords, "", true);
    const footerCopyright = normalizeAppearanceCopy(value?.footerCopyright, `© ${new Date().getFullYear()} ${resolvedBrandName}. All rights reserved.`);
    const icpFilingNumber = normalizeAppearanceCopy(value?.icpFilingNumber, "", true);
    return {
        ...DEFAULT_PUBLIC_APPEARANCE,
        updatedAt: typeof value?.updatedAt === "string" ? value.updatedAt : undefined,
        schemaVersion: 7,
        brandName: resolvedBrandName,
        brandSlug,
        authHeroTitle,
        authHeroDescription,
        logoUrl,
        darkLogoUrl,
        logoFrameEnabled: customLogo ? value?.logoFrameEnabled !== false : DEFAULT_PUBLIC_APPEARANCE.logoFrameEnabled,
        authVideoUrl: video || DEFAULT_PUBLIC_APPEARANCE.authVideoUrl,
        authVideoPosterUrl: poster || (video ? "" : DEFAULT_PUBLIC_APPEARANCE.authVideoPosterUrl),
        authVideoAutoplay: value?.authVideoAutoplay !== false,
        skinId: activeSkin.id,
        activeSkin,
        seoTitle,
        seoDescription,
        seoKeywords,
        footerCopyright,
        icpFilingEnabled: value?.icpFilingEnabled === true && Boolean(icpFilingNumber),
        icpFilingNumber,
        logoConfigured: customLogo,
        darkLogoConfigured: Boolean(secondary),
        authVideoConfigured: Boolean(video),
        authVideoPosterConfigured: Boolean(poster),
        configured: value?.configured === true,
        revision: typeof value?.revision === "string" && value.revision ? value.revision : DEFAULT_PUBLIC_APPEARANCE.revision,
    };
}

function normalizeAppearanceCopy(value: unknown, fallback: string, allowEmpty = false) {
    if (typeof value !== "string") return fallback;
    const normalized = value.replace(/\r\n?/g, "\n").trim();
    return normalized || (allowEmpty ? "" : fallback);
}

export function commitPublicAppearance(value?: Partial<PublicAppearance> | null) {
    const appearance = normalizePublicAppearance(value);
    useAppearanceStore.getState().setAppearance(appearance);
    applySkinTheme(appearance.activeSkin, "dark");
    applyAppearanceMetadata(appearance);
    return appearance;
}

export function applyAppearanceMetadata(appearance: PublicAppearance, targetDocument: Document | undefined = typeof document === "undefined" ? undefined : document) {
    if (!targetDocument) return;
    targetDocument.title = appearance.seoTitle || appearance.brandName;
    setMeta(targetDocument, "name", "description", appearance.seoDescription);
    setMeta(targetDocument, "name", "keywords", appearance.seoKeywords);
    setMeta(targetDocument, "property", "og:title", appearance.seoTitle || appearance.brandName);
    setMeta(targetDocument, "property", "og:description", appearance.seoDescription);
    setMeta(targetDocument, "property", "og:site_name", appearance.brandName);
    setMeta(targetDocument, "property", "og:type", "website");
    setMeta(targetDocument, "name", "twitter:card", "summary");
    setMeta(targetDocument, "name", "twitter:title", appearance.seoTitle || appearance.brandName);
    setMeta(targetDocument, "name", "twitter:description", appearance.seoDescription);
    const mode = "dark";
    setMeta(targetDocument, "name", "theme-color", appearance.activeSkin.tokens[mode].canvas);
    let favicon = targetDocument.querySelector<HTMLLinkElement>('link[rel~="icon"]');
    if (!favicon) {
        favicon = targetDocument.createElement("link");
        favicon.rel = "icon";
        targetDocument.head.appendChild(favicon);
    }
    favicon.href = appearanceLogoURL(appearance, "dark");

    const location = targetDocument.defaultView?.location;
    if (location && (location.protocol === "http:" || location.protocol === "https:")) {
        let canonical = targetDocument.querySelector<HTMLLinkElement>('link[rel="canonical"]');
        if (!canonical) {
            canonical = targetDocument.createElement("link");
            canonical.rel = "canonical";
            targetDocument.head.appendChild(canonical);
        }
        canonical.href = `${location.origin}${location.pathname}`;
    }
}

function setMeta(targetDocument: Document, attribute: "name" | "property", key: string, content: string) {
    let element = targetDocument.querySelector<HTMLMetaElement>(`meta[${attribute}="${key}"]`);
    if (!content) {
        element?.remove();
        return;
    }
    if (!element) {
        element = targetDocument.createElement("meta");
        element.setAttribute(attribute, key);
        targetDocument.head.appendChild(element);
    }
    element.content = content;
}

export function appearanceLogoURL(appearance: PublicAppearance, theme: "light" | "dark") {
    return resolveEmbeddedAssetUrl(theme === "dark" ? appearance.darkLogoUrl || appearance.logoUrl : appearance.logoUrl || appearance.darkLogoUrl);
}

export function brandStudioLabel(appearance: PublicAppearance) {
    if (appearance.brandName === DEFAULT_PUBLIC_APPEARANCE.brandName && appearance.brandSlug === DEFAULT_PUBLIC_APPEARANCE.brandSlug) return "DX CREATIVE STUDIO";
    return appearance.brandSlug.replace(/-+/g, " ").toLocaleUpperCase();
}

function normalizeBrandSlug(value: unknown) {
    const candidate = String(value || "")
        .trim()
        .toLocaleLowerCase();
    return /^[a-z0-9](?:[a-z0-9-]{0,46}[a-z0-9])?$/.test(candidate) ? candidate : DEFAULT_PUBLIC_APPEARANCE.brandSlug;
}

function appearanceAsset(value: unknown, slots: string[]) {
    if (typeof value !== "string") return "";
    const slot = /^\/api\/public\/appearance\/assets\/(logo|logo-dark|video|poster)(?:\?v=[a-zA-Z0-9_-]{1,128})?$/.exec(value)?.[1];
    return slot && slots.includes(slot) ? value : "";
}
