import { useQuery } from "@tanstack/react-query";
import { Coins, Plug, Settings2, Users } from "lucide-react";

import { systemSettingsHref, systemSettingsTitles, teamManagementPath, teamPointManagementPath } from "@/lib/hosted-system-config";
import { appQueryClient } from "@/lib/query-client";
import { personalAccountId } from "@/services/api/request";
import type { TeamMember } from "@/services/api/team";
import { teamAccountMe } from "@/services/api/team-member";
import { canManageAccountTeams, hasSystemConfigPermission } from "@/services/team-account-session";

export function useHostedManagementLinks(member?: TeamMember) {
    const accountId = personalAccountId();
    const { data } = useQuery({
        queryKey: ["hosted-management-account", accountId, member?.id],
        queryFn: ({ signal }) => teamAccountMe("", signal, accountId || undefined),
        enabled: Boolean(accountId || member),
        refetchOnWindowFocus: "always",
    }, appQueryClient);
    // A team-number login may coexist with a different account cookie in this browser.
    const account = !member || data?.teams.some(t => t.active && t.teamId === member.teamId && t.memberId === member.id) ? data : undefined;
    const canManageTeam = member?.role === "admin" || canManageAccountTeams(account);
    const links = canManageTeam ? [{ id: "hosted:team", title: "团队管理", to: teamManagementPath, icon: Users, reloadDocument: true }] : [];
    if (account?.user.isSuperAdmin) {
        links.push({ id: "hosted:team-points", title: "团队积分", to: teamPointManagementPath, icon: Coins, reloadDocument: true });
    }
    for (const section of ["channels", "points"] as const) {
        if (hasSystemConfigPermission(account, section)) {
            links.push({ id: `hosted:${section}`, title: systemSettingsTitles[section], to: systemSettingsHref(section), icon: section === "channels" ? Settings2 : Coins, reloadDocument: true });
        }
    }
    // 普通账号的个人工作台不挂载管理员账号菜单，由这里读取实际授权。
    if (accountId && !member && !account?.user.isSuperAdmin && hasSystemConfigPermission(account, "agents")) {
        links.push({ id: "agents", title: "MCP 连接", to: "/agents", icon: Plug, reloadDocument: false });
    }
    return links;
}
