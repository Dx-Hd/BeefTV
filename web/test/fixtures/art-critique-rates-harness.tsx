import { App, ConfigProvider } from "antd";
import { createRoot } from "react-dom/client";
import { ArtCritiquePointRatesSection } from "@/pages/settings/art-critique-point-rates-section";
import { createModelChannel, defaultConfig, normalizeConfigSnapshot, useConfigStore } from "@/stores/use-config-store";

const channel = createModelChannel({ id: "fixture", name: "测试渠道", models: ["vision"], modelProfiles: [{ model: "vision", capability: "text", protocol: "chat-completion" }] });
const config = normalizeConfigSnapshot({ config: { ...defaultConfig, channels: [channel], textModel: "fixture::vision" } }).config;
useConfigStore.setState({ config });
createRoot(document.getElementById("root")!).render(<ConfigProvider><App><ArtCritiquePointRatesSection /></App></ConfigProvider>);
