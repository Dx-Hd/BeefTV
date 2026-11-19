import { useState } from "react";
import { createRoot } from "react-dom/client";
import { App, ConfigProvider } from "antd";

import { GenerationCostBadge } from "@/components/generation/generation-cost-badge";

import { getAntThemeConfig } from "@/lib/app-theme";
import { applySkinTheme, DEFAULT_CLASSIC_SKIN } from "@/lib/skin-themes";
import { PointRatesPane } from "@/pages/settings/point-rates-pane";
import { createModelChannel, defaultConfig, normalizeConfigSnapshot, useConfigStore } from "@/stores/use-config-store";

const channel = createModelChannel({
    id: "fixture",
    name: "测试渠道",
    models: ["fixture-video", "fixture-image", "fixture-speech", "fixture-text", "fixture-response"],
    modelProfiles: [{ model: "fixture-video", capability: "video", protocol: "newapi" }, { model: "fixture-image", capability: "image", protocol: "openai-image" }, { model: "fixture-speech", capability: "audio", protocol: "openai-audio" }, { model: "fixture-text", capability: "text", protocol: "chat-completion" }, { model: "fixture-response", capability: "text", protocol: "openai-response" }],
});
const config = normalizeConfigSnapshot({ config: { ...defaultConfig, channels: [channel], videoModel: "fixture::fixture-video", imageModel: "fixture::fixture-image", audioModel: "fixture::fixture-speech" } }).config;
useConfigStore.setState({ config });
const dark = new URLSearchParams(location.search).get("theme") === "dark";
applySkinTheme(DEFAULT_CLASSIC_SKIN, dark ? "dark" : "light");

function Harness() {
    const [resolution, setResolution] = useState("480");
    return <ConfigProvider theme={getAntThemeConfig(dark, DEFAULT_CLASSIC_SKIN)}><App style={{ height: "100%" }}>
        <main className="app-user-workspace app-section-page" style={{ padding: 20, height: "100%", overflowY: "auto" }}>
            <PointRatesPane />
            <button type="button" onClick={() => setResolution("720")}>切换 720P</button>
            <GenerationCostBadge target={{ modelKey: "fixture::fixture-video", kind: "video", parameters: { size: "16:9", seconds: "15", vquality: resolution } }} />
        </main>
    </App></ConfigProvider>;
}

createRoot(document.getElementById("root")!).render(<Harness />);
