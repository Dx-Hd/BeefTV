import { Alert, Button } from "antd";
import { useEffect, useRef, useState } from "react";
import { teamPointManagementPath } from "@/lib/hosted-system-config";
import { enterAccountTeam, logoutTeam, type TeamAccountSession, type TeamSession } from "@/services/api/team-member";
import { TeamCanvasHost } from "./team-canvas-host";

export function TeamLedgerCanvas({ account, teamId, canvasId }: { account: TeamAccountSession; teamId: string; canvasId: string }) {
    const [activeId, setActiveId] = useState(canvasId);
    const [auth, setAuth] = useState<TeamSession>();
    const [error, setError] = useState("");
    const entering = useRef<Promise<TeamSession> | undefined>(undefined);
    const member = account.teams.some((team) => team.teamId === teamId && team.active);
    useEffect(() => {
        if (!member) return;
        let current = true;
        entering.current ??= enterAccountTeam(account.session, teamId, account.user.id);
        void entering.current
            .then((session) => {
                if (current) setAuth(session);
            })
            .catch((cause: Error) => {
                if (current) setError(cause.message);
            });
        return () => {
            current = false;
        };
    }, [account.session, account.user.id, teamId, member]);

    if (member && auth && !error)
        return (
            <TeamCanvasHost
                auth={auth}
                id={activeId}
                onSwitch={(next) => {
                    const url = new URL(window.location.href);
                    url.searchParams.set("openCanvas", next);
                    window.history.replaceState(window.history.state, "", url);
                    setActiveId(next);
                }}
                onExpired={() => setError("团队会话已失效，请返回后重新打开画布。")}
                onClose={() => {
                    void logoutTeam(auth.session)
                        .finally(() => window.location.assign(teamPointManagementPath))
                        .catch(() => {});
                }}
            />
        );
    return (
        <main className="team-member-page team-member-auth">
            <section className="team-member-card team-member-form">
                {!member || error ? <Alert type="error" showIcon title={error || "当前账号没有这个团队的画布访问权限。"} /> : <p role="status">正在打开所属画布…</p>}
                <Button href={teamPointManagementPath}>返回团队积分</Button>
            </section>
        </main>
    );
}
