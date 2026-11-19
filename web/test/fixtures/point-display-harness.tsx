import { useState } from "react";
import { createRoot } from "react-dom/client";
import { App, ConfigProvider } from "antd";

import { ModelPicker } from "@/components/model-picker";
import { defaultModelCapabilityConfig } from "@/lib/model-capabilities";
import { CanvasAssistantTurnView } from "@/pages/canvas/canvas-assistant-turn";
import type { AssistantTurn } from "@/services/api/agent-assistant";
import { defaultConfig, useConfigStore, type AiConfig } from "@/stores/use-config-store";

const model = "seedance-2.0-portrait";
const config: AiConfig = {
    ...defaultConfig,
    channels: [{ id: "fixture", name: "测试渠道", apiFormat: "openai", baseUrl: "", apiKey: "", models: [model], modelProfiles: [{
        model, capability: "video", protocol: "newapi", capabilityConfig: defaultModelCapabilityConfig("newapi", model),
        videoPricing: { currency: "CNY", mode: "tokens", rates: { "720p": { output: 69, reference_video: 42 } } },
    }] }],
    models: [`fixture::${model}`], videoModels: [`fixture::${model}`],
};
useConfigStore.setState({ config });

function Harness() {
    const [legacy, setLegacy] = useState(false);
    const [selected, setSelected] = useState(config.models[0]);
    const turn: AssistantTurn = {
        turnId: "fixture-turn", userText: "准备视频", selectedNodeIds: [], reply: "请确认方案", toolCalls: [], change: null,
        error: null, cancelled: false, createdAt: "2026-01-01", proposals: [{
            proposalId: "fixture-proposal", kind: "video", nodeIds: ["video"], model, modelKey: config.models[0],
            estimate: legacy ? { amount: 69, basis: "旧报价", text: "预计 ¥69" } : { amount: 405, basis: "720p", text: "积分预览 405 积分" },
        }],
    };
    return <ConfigProvider><App><main style={{ padding: 20, maxWidth: 700 }}>
        <ModelPicker config={config} value={selected} capability="video" onChange={setSelected} />
        <button type="button" onClick={() => setLegacy(!legacy)}>切换历史方案</button>
        <CanvasAssistantTurnView turn={turn} handledProposals={new Set()} onLocate={() => {}} onUndo={() => {}} onRunProposal={() => {}} onDismissProposal={() => {}} />
    </main></App></ConfigProvider>;
}

createRoot(document.getElementById("root")!).render(<Harness />);
