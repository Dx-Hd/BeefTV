import React from "react";
import { createRoot } from "react-dom/client";
import "antd/dist/reset.css";
import "./styles/globals.css";
import "./styles/skin-product-tokens.css";
import "./styles/beeftv-local-overrides.css";
// 全局自举内置插件注册（editor-shell 等预设以模块副作用注册编辑器插槽）：
// 冷启动直达编辑器时素材/时间线等插槽不再为空。
import "@/lib/plugins/builtin";
import { RouterProvider } from "react-router";

import { AppProviders } from "@/components/layout/app-providers";
import { FullScreenLoader } from "@/components/ui/aceternity/full-screen-loader";
import { installBackspaceNavigationGuard } from "@/lib/backspace-navigation-guard";
import { isHostedSystemConfig } from "@/lib/hosted-system-config";
import { isNativeDesktopRuntime, isPersonalAccountWorkspace } from "@/lib/runtime-mode";
import { router } from "@/router";
import { configureApiRuntime } from "@/services/api/request";

installBackspaceNavigationGuard();

const systemConfig = isHostedSystemConfig();
// Hosted navigation can update browser history while the transition leaves the previous page mounted.
const workspaceTransitions = isPersonalAccountWorkspace() || !isNativeDesktopRuntime() ? false : undefined;
const SystemSettingsPage = React.lazy(() => import("@/pages/settings/system-settings-page"));
if (systemConfig) configureApiRuntime("/api/system-config");

document.body.style.fontFamily = '"SF Pro Display","SF Pro Text","PingFang SC","Microsoft YaHei","Helvetica Neue",sans-serif';

createRoot(document.getElementById("root")!).render(
    <React.StrictMode>
        <AppProviders>
            {systemConfig ? (
                <React.Suspense fallback={<FullScreenLoader label="正在加载系统配置" />}>
                    <SystemSettingsPage />
                </React.Suspense>
            ) : <RouterProvider router={router} useTransitions={workspaceTransitions} />}
        </AppProviders>
    </React.StrictMode>,
);
