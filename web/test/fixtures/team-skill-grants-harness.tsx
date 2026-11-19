import { ConfigProvider } from "antd";
import { useState } from "react";
import { createRoot } from "react-dom/client";

import { TeamMemberSkillGrants } from "../../src/pages/team/member-skill-grants";
import type { TeamMember } from "../../src/services/api/team";
import type { TeamSession } from "../../src/services/api/team-member";

const members: TeamMember[] = [
    { id: "member-a", teamId: "team-a", login: "a", displayName: "合成成员甲", role: "editor", active: true },
    { id: "member-b", teamId: "team-a", login: "b", displayName: "合成成员乙", role: "viewer", active: true },
    { id: "member-disabled", teamId: "team-a", login: "disabled", displayName: "停用成员", role: "editor", active: false },
    { id: "member-foreign", teamId: "team-b", login: "foreign", displayName: "其他团队成员", role: "editor", active: true },
];
const admin: TeamSession = { session: "synthetic-admin-one", member: { id: "admin-a", teamId: "team-a", login: "admin", displayName: "管理员", role: "admin", active: true } };

function Harness() {
    const [auth, setAuth] = useState<TeamSession>(admin);
    const [expired, setExpired] = useState(false);
    return <ConfigProvider>
        <button onClick={() => setAuth(admin)}>管理员会话</button>
        <button onClick={() => setAuth({ ...admin, session: "synthetic-admin-two" })}>同成员重新登录</button>
        <button onClick={() => setAuth({ ...admin, session: "synthetic-viewer", member: { ...admin.member, role: "viewer" } })}>切换查看成员</button>
        <output>{expired ? "登录已过期" : "登录有效"}</output>
        <TeamMemberSkillGrants auth={auth} members={members} onExpired={() => setExpired(true)} />
    </ConfigProvider>;
}

createRoot(document.getElementById("root")!).render(<Harness />);
