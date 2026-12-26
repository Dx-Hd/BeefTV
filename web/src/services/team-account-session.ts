import { useSyncExternalStore } from "react";

import type { SystemConfigPermissionKey, TeamAccountSession } from "@/services/api/team-member";

const accountSessionMarker = "dxtv-account-session";

export const SYSTEM_CONFIG_PERMISSIONS: ReadonlyArray<{ key: SystemConfigPermissionKey; label: string }> = [
    { key: "channels", label: "模型配置" },
    { key: "storage", label: "存储设置" },
    { key: "points", label: "积分定价" },
    { key: "agents", label: "DXTV MCP" },
];

let currentAccountSession: TeamAccountSession | undefined;
const accountSessionListeners = new Set<() => void>();

function notifyAccountSessionListeners() {
    for (const listener of accountSessionListeners) {
        listener();
    }
}

export function getTeamAccountSession(): TeamAccountSession | undefined {
    return currentAccountSession;
}

export function setTeamAccountSession(next: TeamAccountSession | undefined) {
    currentAccountSession = next;
    notifyAccountSessionListeners();
}

export function subscribeTeamAccountSession(listener: () => void) {
    accountSessionListeners.add(listener);
    return () => {
        accountSessionListeners.delete(listener);
    };
}

export function useTeamAccountSession(): TeamAccountSession | undefined {
    return useSyncExternalStore(subscribeTeamAccountSession, getTeamAccountSession, getTeamAccountSession);
}

export function hasSystemConfigPermission(
    account: Pick<TeamAccountSession, "user"> | undefined,
    key: SystemConfigPermissionKey,
): boolean {
    if (!account?.user) return false;
    if (account.user.isSuperAdmin) return true;
    return Array.isArray(account.user.permissions) && account.user.permissions.includes(key);
}

export function canViewDiagnostics(account: Pick<TeamAccountSession, "user"> | undefined, hosted: boolean): boolean {
    return !hosted || Boolean(account?.user.isSuperAdmin);
}

export function markAccountSession(active: boolean) {
    try {
        if (active) localStorage.setItem(accountSessionMarker, "1");
        else localStorage.removeItem(accountSessionMarker);
    } catch { /* Browser storage may be disabled. */ }
}

export function canManageAccountTeams(account?: Pick<TeamAccountSession, "user" | "teams">) {
    return Boolean(account?.user.isSuperAdmin || account?.teams.some(team => team.active && team.role === "admin"));
}

export function hasAccountSession() {
    try { return localStorage.getItem(accountSessionMarker) === "1"; }
    catch { return false; }
}
