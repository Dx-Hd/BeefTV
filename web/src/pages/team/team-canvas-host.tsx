import { useCallback, useEffect, useRef } from "react";

import { isSettingsPath, openWorkspaceSettings } from "@/lib/settings-navigation";
import type { TeamSession } from "@/services/api/team-member";

export function TeamCanvasHost({ auth, id, onClose, onExpired, onSwitch }: { auth: TeamSession; id: string; onClose: () => void; onExpired: () => void; onSwitch: (id: string) => void }) {
    const frame = useRef<HTMLIFrameElement>(null);
    const readyFrame = useRef<HTMLIFrameElement | null>(null);
    const open = useCallback(() => {
        frame.current?.contentWindow?.postMessage({ type: "dxtv-team-canvas-open", auth, canvasId: id }, window.location.origin);
    }, [auth, id]);

    useEffect(() => {
        const receive = (event: MessageEvent) => {
            if (event.origin !== window.location.origin || event.source !== frame.current?.contentWindow) return;
            if (event.data?.type === "dxtv-team-canvas-ready") {
                readyFrame.current = frame.current;
                open();
                return;
            }
            if (event.data?.fromCanvasId !== id) return;
            if (event.data.type === "dxtv-team-canvas-close") {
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
    }, [id, open, onClose, onExpired, onSwitch]);

    useEffect(() => {
        if (readyFrame.current && readyFrame.current === frame.current) open();
    }, [open]);

    return <iframe key={auth.session} ref={frame} title="团队画布" className="team-canvas-frame" src="/team.html?editor=1" />;
}
