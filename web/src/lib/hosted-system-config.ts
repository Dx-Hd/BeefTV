export const systemSettingsPath = "/system-settings";
export const teamManagementPath = "/team#team-management";
export const teamPointManagementPath = "/team?manage=points";

export type SystemSettingsSection = "channels" | "points";

export const systemSettingsTitles: Record<SystemSettingsSection, string> = { channels: "模型配置", points: "积分定价" };

export function systemSettingsHref(section: SystemSettingsSection) {
    return `${systemSettingsPath}?section=${section}`;
}

export function hostedSystemConfigSections(): SystemSettingsSection[] {
    if (typeof document === "undefined") return [];
    const sections = document.querySelector<HTMLMetaElement>('meta[name="dxtv-system-config"]')?.content.split(" ") || [];
    return sections.filter((section): section is SystemSettingsSection => section === "channels" || section === "points");
}

export function isHostedSystemConfig() {
    return hostedSystemConfigSections().length > 0;
}
