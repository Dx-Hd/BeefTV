import React, { useState } from "react";
import { createRoot } from "react-dom/client";
import { useTeamArtCritiqueReport } from "@/components/canvas/art-critique/use-team-art-critique-report";
import { setActiveUserScope } from "@/lib/user-scope";
import { startTeamCanvasSession } from "@/services/team-canvas-session";

const session = startTeamCanvasSession({ session: "fixture-token", member: { id: "member", teamId: "team", login: "fixture", displayName: "测试", role: "viewer", active: true } }, "canvas");
setActiveUserScope(session.scope);

function App() {
    const [revision, setRevision] = useState(2);
    const [unconfirmed, setUnconfirmed] = useState(false);
    const result = useTeamArtCritiqueReport(session, "critique", revision, unconfirmed);
    return <main>
        <output data-testid="status">{result.status}</output>
        {(result.status === "verified" || result.status === "stale") && <p data-testid="summary">{result.state.report?.summary}</p>}
        <button onClick={() => setRevision(3)}>修改本地版本</button>
        <button onClick={() => setUnconfirmed(true)}>产生未保存编辑</button>
        <button onClick={() => { setActiveUserScope("other-scope"); setActiveUserScope(session.scope); }}>切换作用域</button>
    </main>;
}

createRoot(document.getElementById("root")!).render(<App />);
