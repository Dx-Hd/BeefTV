import React from "react";
import { createRoot } from "react-dom/client";
import { App, ConfigProvider, theme } from "antd";
import zhCN from "antd/locale/zh_CN";
import "antd/dist/reset.css";
import "./styles/globals.css";
import "./styles/skin-product-tokens.css";
import type { TeamSession } from "@/services/api/team-member";
import { protectTeamCanvasFetch } from "@/services/team-canvas-session";

document.title = "DXTV 团队空间";

const root = createRoot(document.getElementById("root")!);
const providers = (content: React.ReactNode) => <ConfigProvider locale={zhCN} theme={{ algorithm: document.documentElement.classList.contains("dark") ? theme.darkAlgorithm : theme.defaultAlgorithm }} button={{ autoInsertSpace: false }}><App>{content}</App></ConfigProvider>;

if (window.parent !== window && new URLSearchParams(window.location.search).get("editor") === "1") {
    protectTeamCanvasFetch();
    let requestedCanvas = "";
    const receive = (event: MessageEvent) => {
        if (event.origin !== window.location.origin || event.source !== window.parent || event.data?.type !== "dxtv-team-canvas-open") return;
        const auth = event.data.auth as TeamSession | undefined;
        const canvasId = event.data.canvasId;
        if (!auth?.session || !auth.member?.id || !auth.member.teamId || typeof canvasId !== "string" || !canvasId) return;
        if (requestedCanvas === canvasId) return;
        requestedCanvas = canvasId;
        void import("@/pages/team/team-canvas-frame").then(({ TeamCanvasFrame }) => {
            if (requestedCanvas === canvasId) root.render(providers(<TeamCanvasFrame key={canvasId} auth={auth} id={canvasId} />));
        });
    };
    window.addEventListener("message", receive);
    window.parent.postMessage({ type: "dxtv-team-canvas-ready" }, window.location.origin);
} else {
    void import("@/services/appearance-bootstrap")
        .then(({ bootstrapTeamAppearance }) => bootstrapTeamAppearance())
        .catch(() => console.warn("未能读取站点外观，继续使用默认登录页"));
    void import("@/pages/team/member-page").then(({ default: TeamMemberPage }) => root.render(<React.StrictMode>{providers(<TeamMemberPage standalone />)}</React.StrictMode>));
}
