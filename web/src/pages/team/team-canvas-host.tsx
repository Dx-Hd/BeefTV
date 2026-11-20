import { useEffect, useRef } from "react";

import { isSettingsPath, openWorkspaceSettings } from "@/lib/settings-navigation";
import type { TeamSession } from "@/services/api/team-member";

export function TeamCanvasHost({ auth, id, onClose, onExpired, onSwitch }: { auth: TeamSession; id: string; onClose: () => void; onExpired: () => void; onSwitch: (id: string) => void }) {
    const frame = useRef<HTMLIFrameElement>(null);

    useEffect(() => {
        const receive = (event: MessageEvent) => {
            if (event.origin !== window.location.origin || event.source !== frame.current?.contentWindow) return;
            if (event.data?.type === "dxtv-team-canvas-ready") {
                frame.current?.contentWindow?.postMessage({ type: "dxtv-team-canvas-open", auth, canvasId: id }, window.location.origin);
            } else if (event.data?.type === "dxtv-team-canvas-close") {
                onClose();
                if (isSettingsPath(event.data.settings)) openWorkspaceSettings(event.data.settings);
            } else if (event.data?.type === "dxtv-team-canvas-expired") {
                onExpired();
            } else if (event.data?.type === "dxtv-team-canvas-switch" && typeof event.data.canvasId === "string" && event.data.canvasId) {
                onSwitch(event.data.canvasId);
            }
        };
        window.addEventListener("message", receive);
        return () => window.removeEventListener("message", receive);
    }, [auth, id, onClose, onExpired, onSwitch]);

    return <iframe ref={frame} title="团队画布" className="team-canvas-frame" src="/team.html?editor=1" />;
}
