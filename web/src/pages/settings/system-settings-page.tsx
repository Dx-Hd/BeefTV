import { Alert, Button, ConfigProvider } from "antd";
import { useEffect, useState } from "react";

import { PageHeader } from "@/components/layout/workspace-page";
import { WorkspaceRouteLoader } from "@/components/ui/aceternity/full-screen-loader";
import { getWorkspaceAntThemeConfig } from "@/lib/app-theme";
import { hostedSystemConfigSections, systemSettingsHref, systemSettingsTitles } from "@/lib/hosted-system-config";
import { commitModelConfig, hydrateModelConfig } from "@/services/model-config-repository";
import { normalizeConfigSnapshot, useConfigStore } from "@/stores/use-config-store";
import { ChannelSettingsPane } from "./channel-settings-pane";
import { PointRatesPane } from "./point-rates-pane";
import "@/styles/workspace-product.css";
import "./system-settings-page.css";

const workspaceTheme = getWorkspaceAntThemeConfig();

export default function SystemSettingsPage() {
    const sections = hostedSystemConfigSections();
    const requested = new URLSearchParams(window.location.search).get("section");
    const section = requested === "points" || requested === "channels" ? requested : sections[0];
    const allowed = sections.includes(section);
    const [ready, setReady] = useState(false);
    const [error, setError] = useState("");

    useEffect(() => {
        if (!allowed) return;
        let active = true;
        void hydrateModelConfig().then(({ config }) => {
            if (!active) return;
            useConfigStore.getState().replaceConfig(normalizeConfigSnapshot({ config }).config);
            setReady(true);
        }).catch((cause: unknown) => {
            if (active) setError(cause instanceof Error ? cause.message : "系统模型配置读取失败");
        });
        return () => { active = false; };
    }, [allowed]);

    useEffect(() => {
        if (!ready || section !== "channels") return;
        return useConfigStore.subscribe((state, previous) => {
            if (state.config !== previous.config) void commitModelConfig(state.config);
        });
    }, [ready, section]);

    return <ConfigProvider theme={workspaceTheme}>
        <main className="app-user-workspace app-product-workspace flex h-dvh flex-col overflow-hidden text-foreground">
            <div className="app-section-page system-settings-page min-h-0 flex-1">
                <div className="app-section-page-content flex h-full min-h-0 min-w-0 flex-col">
                    <div className="system-settings-topbar shrink-0">
                        <PageHeader title="系统配置" actions={<Button href="/team">返回团队空间</Button>} />
                    </div>
                    <nav aria-label="系统配置" className="flex shrink-0 flex-wrap gap-2 pb-2">
                        {sections.map(item => (
                            <Button key={item} href={systemSettingsHref(item)} aria-current={section === item ? "page" : undefined}>
                                {systemSettingsTitles[item]}
                            </Button>
                        ))}
                    </nav>
                    <div className="app-workspace-scroll min-h-0 min-w-0 flex-1 overflow-y-auto">
                        {!allowed ? <Alert type="warning" showIcon title="当前账号无权访问此项系统配置" />
                            : error ? <Alert type="error" showIcon title={error} action={<Button onClick={() => window.location.reload()}>重新加载</Button>} />
                            : !ready ? <WorkspaceRouteLoader label="正在加载系统模型配置" />
                            : section === "points" ? <PointRatesPane />
                            : <div className="settings-pane"><ChannelSettingsPane /></div>}
                    </div>
                </div>
            </div>
        </main>
    </ConfigProvider>;
}
