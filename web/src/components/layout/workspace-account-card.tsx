import { ArrowUpRight, Settings, Users } from "lucide-react";
import { Link } from "react-router";
import { useUserStore } from "@/stores/use-user-store";
import { UserAvatar } from "./user-avatar";
import { isPersonalAccountWorkspace } from "@/lib/runtime-mode";
import "./workspace-account-card.css";

/** 本地工作区账户卡片，只保留本地设置入口。 */
export function WorkspaceAccountCard({ onNavigate }: { onNavigate: () => void }) {
    const user = useUserStore((state) => state.user);
    const personal = isPersonalAccountWorkspace();
    if (!user) return null;
    return <section className="workspace-account-card" aria-label="我的账户">
        <header className="workspace-account-card-identity">
            <UserAvatar user={user} className="workspace-account-card-avatar" />
            <div><strong>{user.displayName || user.username}</strong><span>@{user.username}</span></div>
            <em>{user.role === "admin" ? "管理员" : "创作者"}</em>
        </header>
        <nav className="workspace-account-card-actions" aria-label="账户操作">
            <Link to="/settings" onClick={onNavigate}><Settings /><span>{personal ? "设置" : "本地设置"}</span><ArrowUpRight /></Link>
            {personal ? <a href="/team" onClick={onNavigate}><Users /><span>账号与团队</span><ArrowUpRight /></a> : null}
        </nav>
    </section>;
}
