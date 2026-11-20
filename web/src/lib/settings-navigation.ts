import { appHref } from "@/lib/app-routing";

export type SettingsSection = "channels" | "models" | "preferences" | "prompts" | "storage";

export function settingsPath(section: SettingsSection = "channels", continueCreation = false) {
    const params = new URLSearchParams({ section });
    if (continueCreation) params.set("continue", "1");
    return `/settings?${params.toString()}`;
}

export function isSettingsPath(value: unknown): value is string {
    return typeof value === "string" && /^\/settings\?section=(channels|models|preferences|prompts|storage)(&continue=1)?$/.test(value);
}

export function openWorkspaceSettings(to: string) {
    const event = new CustomEvent<{ to: string }>("workspace:navigate", { detail: { to }, cancelable: true });
    if (window.dispatchEvent(event)) window.location.assign(appHref(to));
}

export function navigateToSettings(options?: { section?: SettingsSection; continueCreation?: boolean }) {
    openWorkspaceSettings(settingsPath(options?.section, options?.continueCreation));
}
