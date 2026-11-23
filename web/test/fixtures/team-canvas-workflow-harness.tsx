import { useRef } from "react";
import { createRoot } from "react-dom/client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { App, ConfigProvider } from "antd";
import { CanvasWorkflowWorkspace, type CanvasWorkflowsHandle } from "@/pages/canvas/canvas-workflow-workspace";
import { startTeamCanvasSession } from "@/services/team-canvas-session";
import type { TeamSession } from "@/services/api/team-member";

startTeamCanvasSession({ session: "fixture-session", member: { id: "member", teamId: "team", role: "editor", active: true } } as TeamSession, "canvas");

function Harness() {
    const workspace = useRef<CanvasWorkflowsHandle>(null);
    return <>
        <button onClick={() => workspace.current?.openLibrary()}>打开工作流</button>
        <CanvasWorkflowWorkspace ref={workspace} nodes={[]} connections={[]} selection={new Set()} readOnly={false} dockable={false} visible onOpenChange={() => {}} onInstantiate={async () => {}} />
    </>;
}

const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
createRoot(document.getElementById("root")!).render(<QueryClientProvider client={client}><ConfigProvider theme={{ token: { motion: false } }}><App><Harness /></App></ConfigProvider></QueryClientProvider>);
