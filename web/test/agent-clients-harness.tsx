import { App } from "antd";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createRoot } from "react-dom/client";
import AgentsPage from "@/pages/agents";
import { setTeamAccountSession } from "@/services/team-account-session";
import "@/styles/globals.css";
import "@/styles/workspace-product.css";

const queries = new QueryClient();
function account(id: string, allowed: boolean) {
    setTeamAccountSession({
        user: { id, active: true, login: id, displayName: id, createdAt: "", permissions: allowed ? ["agents"] : [] },
        session: "", teams: [],
    });
}

account("viewer", false);
Object.assign(window, { changeAccount: account, checkClients: () => queries.refetchQueries({ queryKey: ["agent-clients"] }) });
createRoot(document.getElementById("root")!).render(
    <QueryClientProvider client={queries}>
        <App><AgentsPage /></App>
    </QueryClientProvider>,
);
