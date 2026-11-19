import { createRoot } from "react-dom/client";
import { App, ConfigProvider } from "antd";
import { getAntThemeConfig } from "@/lib/app-theme";
import { applySkinTheme, DEFAULT_CLASSIC_SKIN } from "@/lib/skin-themes";
import { TeamPane } from "@/pages/settings/team-pane";

const dark = new URLSearchParams(location.search).get("theme") === "dark";
applySkinTheme(DEFAULT_CLASSIC_SKIN, dark ? "dark" : "light");
createRoot(document.getElementById("root")!).render(<ConfigProvider theme={getAntThemeConfig(dark, DEFAULT_CLASSIC_SKIN)}><App>
    <main className="app-user-workspace app-section-page" style={{ padding: 20 }}><TeamPane /></main>
</App></ConfigProvider>);
