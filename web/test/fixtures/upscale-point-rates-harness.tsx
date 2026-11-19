import { App, ConfigProvider } from "antd";
import { createRoot } from "react-dom/client";
import { UpscalePointRatesSection } from "@/pages/settings/upscale-point-rates-section";

createRoot(document.getElementById("root")!).render(<ConfigProvider><App><UpscalePointRatesSection /></App></ConfigProvider>);
