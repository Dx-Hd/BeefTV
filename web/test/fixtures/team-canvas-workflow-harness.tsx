import { useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { App, ConfigProvider } from "antd";
import { CanvasWorkflowWorkspace, type CanvasWorkflowsHandle } from "@/pages/canvas/canvas-workflow-workspace";
import { endTeamCanvasSession, getTeamCanvasSession, startTeamCanvasSession } from "@/services/team-canvas-session";
import type { TeamSession } from "@/services/api/team-member";

if (new URLSearchParams(location.search).get("scope") !== "personal") {
    startTeamCanvasSession({ session: "fixture-session", member: { id: "member", teamId: "team", role: "editor", active: true } } as TeamSession, "canvas");
}

function Harness() {
    const workspace = useRef<CanvasWorkflowsHandle>(null);
    const [selected, setSelected] = useState("");
    const switchLibrary = () => {
        const current = getTeamCanvasSession();
        if (current) {
            endTeamCanvasSession(current);
            startTeamCanvasSession({ ...current.auth, session: "other-session", member: { ...current.auth.member, id: "other-member", teamId: "other-team" } }, "canvas");
        } else {
            const account = document.createElement("meta");
            account.name = "dxtv-personal-account";
            account.content = "other-account";
            document.head.appendChild(account);
        }
        workspace.current?.openLibrary();
    };
    return <>
        <button onClick={() => workspace.current?.openLibrary()}>打开工作流</button>
        <button onClick={switchLibrary}>切换工作区</button>
        <output>{selected}</output>
        <CanvasWorkflowWorkspace ref={workspace} nodes={[]} connections={[]} selection={new Set()} readOnly={false} dockable={false} visible onOpenChange={() => {}} onInstantiate={async workflow => setSelected(workflow.id)} />
    </>;
}

const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
createRoot(document.getElementById("root")!).render(<QueryClientProvider client={client}><ConfigProvider theme={{ token: { motion: false } }}><App><Harness /></App></ConfigProvider></QueryClientProvider>);
