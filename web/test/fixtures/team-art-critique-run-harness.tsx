import React, { useState } from "react";
import { createRoot } from "react-dom/client";
import { teamArtCritiqueStorageJournal } from "@/services/team-art-critique-execution";
import { runTeamArtCritiqueAndApply, teamArtCritiqueDeliveryStorage } from "@/services/team-art-critique-run";
import { startTeamCanvasSession } from "@/services/team-canvas-session";
import { setActiveUserScope } from "@/lib/user-scope";

const session = startTeamCanvasSession({ session: "fixture-token", member: { id: "member", teamId: "team", login: "fixture", displayName: "测试", role: "editor", active: true } }, "canvas");
setActiveUserScope(session.scope);
const stageJournal = teamArtCritiqueStorageJournal(window.localStorage);
const deliveryJournal = teamArtCritiqueDeliveryStorage();

function App() {
    const [status, setStatus] = useState("等待开始");
    const [approval, setApproval] = useState<{ stage: string; resolve: (accepted: boolean) => void } | null>(null);
    const run = async () => {
        setStatus("运行中");
        try {
            const result = await runTeamArtCritiqueAndApply({ session, runId: "run", nodeId: "critique", sourceNodeId: "source", resourceId: "image", canvasRevision: 1, modelKey: "fixture::vision", maxOutputTokens: 100, title: "测试", sourceFingerprint: "source", signal: new AbortController().signal, stageJournal, deliveryJournal, confirm: quote => new Promise(resolve => setApproval({ stage: quote.pricing.stage, resolve })) });
            setStatus(result.receipt.replayed ? "已恢复交付" : "已完成交付");
        } catch (error) {
            setStatus(`失败：${error instanceof Error ? error.message : String(error)}`);
        }
    };
    const approve = () => { approval?.resolve(true); setApproval(null); };
    return <main>
        <button onClick={() => void run()}>开始或恢复</button>
        {approval && <section><span data-testid="stage">{approval.stage}</span><button onClick={approve}>确认 5 积分</button></section>}
        <output data-testid="status">{status}</output>
    </main>;
}

createRoot(document.getElementById("root")!).render(<App />);
