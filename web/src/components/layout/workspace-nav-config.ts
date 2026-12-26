import { Coins, HardDrive, Home, Plug, Plus, Settings2, TextQuote, Users } from "lucide-react";
import type { ComponentType } from "react";

import { navigationTools, type NavigationToolSlug } from "@/constant/navigation-tools";
import type { TeamAccountSession } from "@/services/api/team-member";
import { hasSystemConfigPermission } from "@/services/team-account-session";
import type { FeatureAvailability } from "@/stores/use-user-store";

export type WorkspaceNavItem = {
    id: string;
    title: string;
    icon?: ComponentType<{ className?: string; strokeWidth?: number }>;
    to?: string;
    reloadDocument?: boolean;
    shortcut?: string;
    badge?: string | number;
    disabled?: boolean;
    action?: "search";
    children?: WorkspaceNavItem[];
};

export type WorkspaceNavGroup = {
    heading?: string;
    items: WorkspaceNavItem[];
};

function toolItem(slug: NavigationToolSlug, to: string): WorkspaceNavItem {
    const tool = navigationTools.find((item) => item.slug === slug);
    return { id: slug, title: tool?.label ?? slug, icon: tool?.icon, to };
}

export function buildWorkspaceNav(
    features: FeatureAvailability,
    personal: boolean,
    brandName: string,
    account?: TeamAccountSession,
    hostedLinks: WorkspaceNavItem[] = [],
): { groups: WorkspaceNavGroup[]; footer: WorkspaceNavItem[] } {
    const canChannels = hasSystemConfigPermission(account, "channels");
    const canStorage = personal || hasSystemConfigPermission(account, "storage");
    const canPoints = !personal && hasSystemConfigPermission(account, "points");
    const canAgents = !personal && hasSystemConfigPermission(account, "agents");
    const systemItems: WorkspaceNavItem[] = [
        ...hostedLinks,
        ...(personal || canChannels ? [{ id: "settings:channels", title: personal ? "个人模型服务" : "模型配置", icon: Settings2, to: "/settings?section=channels" }] : []),
        ...(personal ? [{ id: "settings:prompts", title: "提示词偏好", icon: TextQuote, to: "/settings?section=prompts" }] : []),
        ...(canStorage ? [{ id: "settings:storage", title: personal ? "个人存储" : "存储设置", icon: HardDrive, to: "/settings?section=storage" }] : []),
        ...(canPoints ? [{ id: "settings:points", title: "积分定价", icon: Coins, to: "/settings?section=points" }] : []),
        ...(personal ? [] : [{ id: "settings:team", title: "团队管理", icon: Users, to: "/settings?section=team" }]),
        ...(canAgents ? [{ id: "agents", title: `${brandName} MCP`, icon: Plug, to: "/agents" }] : []),
    ];
    const groups: WorkspaceNavGroup[] = [
        {
            items: [
                { id: "new", title: "新建项目", icon: Plus, to: "/canvas?mode=new" },
            ],
        },
        {
            items: [
                { id: "home", title: "首页", icon: Home, to: "/" },
                { ...toolItem("canvas", "/project"), title: "项目" },
                { ...toolItem("assets", "/assets"), title: "资产" },
                { ...toolItem("skills", "/skills"), title: "技能" },
                ...(features.pluginCenterEnabled ? [{ ...toolItem("plugins", "/plugins"), title: "插件" }] : []),
                ...(personal ? [] : [{ id: "teams", title: "团队空间", icon: Users, to: "/teams" }]),
            ],
        },
        ...(systemItems.length
            ? [
                  {
                      heading: "系统与配置",
                      items: systemItems,
                  },
              ]
            : []),
    ];

    // 管理、设置和退出登录不再占据参考站式侧栏底部，而是通过用户卡片菜单进入。
    // 路由和写操作仍保留，避免把用户端导航变成无法访问的装饰。
    return { groups, footer: [] };
}
