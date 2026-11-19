import { App, ConfigProvider } from "antd";
import { useState } from "react";
import { createRoot } from "react-dom/client";
import { MemoryRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { CanvasAssistantSidebar } from "@/pages/canvas/canvas-assistant-sidebar";
import { useCanvasAssistant } from "@/pages/canvas/use-canvas-assistant";
import { startTeamCanvasSession } from "@/services/team-canvas-session";
import { setWorkspaceStorageScope } from "@/lib/user-scope";
import type { TeamSession } from "@/services/api/team-member";

const fixture = (window as typeof window & { teamAssistantFixture: TeamSession }).teamAssistantFixture;
const session = startTeamCanvasSession(fixture, "team-canvas");
setWorkspaceStorageScope(session.scope, { persist: false });
const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
function Harness() {
    const [refreshes, setRefreshes] = useState(0);
    const assistant = useCanvasAssistant({ canvasId: "team-canvas", enabled: true, onCanvasChanged: () => setRefreshes((value) => value + 1) });
    return <QueryClientProvider client={queryClient}><ConfigProvider><App><MemoryRouter>
        <output data-testid="active-call">{assistant.teamModelQuote?.callId || ""}</output>
        <output data-testid="canvas-refreshes">{refreshes}</output>
        <CanvasAssistantSidebar assistant={assistant} canvasTitle="团队画布" dockable readOnly={session.auth.member.role === "viewer"}
            selectedNodeIds={[]} references={[]} onLocateNodes={() => {}} onRunProposal={() => {}} onOpenModelSettings={() => {}} />
    </MemoryRouter></App></ConfigProvider></QueryClientProvider>;
}
createRoot(document.getElementById("root")!).render(<Harness />);
