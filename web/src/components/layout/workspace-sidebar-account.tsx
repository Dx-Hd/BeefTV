import { UserRound } from "lucide-react";
import { useUserStore } from "@/stores/use-user-store";
import { isPersonalAccountWorkspace } from "@/lib/runtime-mode";
import { WorkspaceTeamAccount } from "@/components/layout/workspace-team-account";

export function WorkspaceSidebarAccount({ collapsed }: { collapsed: boolean }) {
    const user = useUserStore((state) => state.user);
    if (isPersonalAccountWorkspace()) return <a href="/team" className="app-workspace-nav-link app-workspace-official-account" aria-label="账号与团队" title="账号与团队"><UserRound className="size-4" />{!collapsed ? <span>{user?.displayName || user?.username || "账号与团队"}</span> : null}</a>;
    return <WorkspaceTeamAccount collapsed={collapsed} />;
}