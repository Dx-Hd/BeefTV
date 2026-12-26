import type { UserStyleProfile } from "@/services/api/style-profiles";

// 旧版风格存储属于这台设备，只有用户主动切换到本机库时才写入。
export const STYLE_FAVORITES_KEY = "canvas:style-library:favorites";
export const STYLE_RECENT_KEY = "canvas:style-library:recent";
const LOCAL_STYLE_PROFILES_KEY = "canvas:style-library:profiles";

export function readStyleIds(key: string) {
    try {
        const parsed = JSON.parse(localStorage.getItem(key) || "[]");
        return Array.isArray(parsed) ? parsed.filter((value): value is string => typeof value === "string").slice(0, 100) : [];
    } catch {
        return [];
    }
}

export function readLocalStyleProfiles(): UserStyleProfile[] {
    try {
        const parsed = JSON.parse(localStorage.getItem(LOCAL_STYLE_PROFILES_KEY) || "[]") as unknown;
        return Array.isArray(parsed) ? parsed.filter((value): value is UserStyleProfile => Boolean(value && typeof value === "object" && typeof (value as UserStyleProfile).id === "string" && typeof (value as UserStyleProfile).profileJson === "string")) : [];
    } catch {
        return [];
    }
}

export function persistLocalStyleProfiles(profiles: UserStyleProfile[]) {
    try {
        localStorage.setItem(LOCAL_STYLE_PROFILES_KEY, JSON.stringify(profiles));
    } catch {
        throw new Error("本机风格未保存，请检查浏览器存储空间和权限");
    }
}
