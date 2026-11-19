import React, { useState } from "react";
import { createRoot } from "react-dom/client";
import { executeTeamArtCritique, teamArtCritiqueStorageJournal, type TeamArtCritiqueQuote, type TeamArtCritiqueReceipt, type TeamArtCritiqueTransport } from "@/services/team-art-critique-execution";
import { endTeamCanvasSession, startTeamCanvasSession } from "@/services/team-canvas-session";
import { setActiveUserScope } from "@/lib/user-scope";

const digest = "a".repeat(64);
const scene = { imageType: "landscape", style: [], subjects: [], intendedFocus: "风景", compositionType: [], lightingType: [], mood: "平静", estimatedIntent: "空间感", sceneDepth: "medium" };
const auth = (value: string) => ({ session: value, member: { id: "member", teamId: "team", login: "fixture", displayName: "测试", role: "editor" as const, active: true } });
let session = startTeamCanvasSession(auth("fixture-one"), "canvas");
setActiveUserScope(session.scope);
let disconnect = new URLSearchParams(window.location.search).get("scenario") === "disconnect";
const calls: string[] = [];
const receipts = new Map<string, { request: string; receipt: TeamArtCritiqueReceipt }>();
Object.assign(window, { __teamArtCritiqueCalls: calls });

const transport: TeamArtCritiqueTransport = {
    async lookup(_session, _runId, request) {
        const saved = receipts.get(request.operationId);
        if (saved && saved.request !== JSON.stringify(request)) throw new Error("原调用请求已变化");
        return saved?.receipt || { state: "missing" };
    },
    async quote(_session, request): Promise<TeamArtCritiqueQuote> {
        return { operationId: request.operationId, canvasId: request.canvasId, canvasRevision: request.canvasRevision, nodeId: request.nodeId, sourceNodeId: request.sourceNodeId, resourceId: "image", contentSha256: digest, configRevision: 1, pricing: { modelKey: request.modelKey, stage: request.stage, rateRevision: 1, points: 5 }, confirmation: digest };
    },
    async resume() { throw new Error("未预期的恢复请求"); },
    async submit(_session, _runId, request, quote) {
        calls.push(request.stage);
        const data = request.stage === "analyze_art_scene" ? { scene } : { candidates: [] };
        const receipt: TeamArtCritiqueReceipt = { state: "received", operationId: request.operationId, stage: request.stage, confirmation: quote.confirmation, resourceId: quote.resourceId, contentSha256: quote.contentSha256, canvasRevision: quote.canvasRevision, configRevision: quote.configRevision, response: { content: "", toolCalls: [{ id: request.stage, type: "function", function: { name: request.stage, arguments: JSON.stringify(data) } }] } };
        receipts.set(request.operationId, { request: JSON.stringify(request), receipt });
        if (disconnect) { disconnect = false; throw new Error("模拟断线"); }
        return receipt;
    },
};

function App() {
    const [status, setStatus] = useState("等待开始");
    const [approval, setApproval] = useState<{ stage: string; resolve: (accepted: boolean) => void } | null>(null);
    const run = async () => {
        setStatus("运行中");
        try {
            await executeTeamArtCritique({ session, runId: "run", nodeId: "critique", sourceNodeId: "source", resourceId: "image", canvasRevision: 1, modelKey: "fixture::vision", maxOutputTokens: 100, title: "测试", sourceFingerprint: "source", signal: new AbortController().signal, transport, journal: teamArtCritiqueStorageJournal(window.localStorage), confirm: (quote) => new Promise((resolve) => setApproval({ stage: quote.pricing.stage, resolve })) });
            setStatus("已完成");
        } catch (error) {
            setStatus(error instanceof Error ? error.message : String(error));
        }
    };
    const answer = (accepted: boolean) => {
        approval?.resolve(accepted);
        setApproval(null);
    };
    const switchSession = () => {
        endTeamCanvasSession(session);
        session = startTeamCanvasSession(auth("fixture-two"), "canvas");
    };
    return <main>
        <button onClick={() => void run()}>开始或恢复</button>
        <button onClick={switchSession}>切换登录</button>
        {approval && <section aria-label="积分确认">
            <span data-testid="stage">{approval.stage}</span>
            <button onClick={() => answer(true)}>确认 5 积分</button>
            <button onClick={() => answer(false)}>取消</button>
        </section>}
        <output data-testid="status">{status}</output>
    </main>;
}

createRoot(document.getElementById("root")!).render(<App />);
