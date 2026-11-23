import { useEffect, useState } from "react";
import type { ArtCritiqueNodeState } from "@/lib/art-critique/contracts";
import { onStorageNamespaceChange } from "@/lib/user-scope";
import { verifyTeamArtCritiqueReport } from "@/services/api/team-art-critique";
import { assertArtCritiqueOwner, captureArtCritiqueOwner } from "@/services/team-art-critique-scope";
import { getTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";

export type TeamArtCritiqueReportView =
    | { status: "checking" | "missing" | "unverified" | "changed" }
    | { status: "error"; message: string }
    | { status: "verified" | "stale"; state: ArtCritiqueNodeState; runId: string; canvasRevision: number };

type ReportSelection = { session: TeamCanvasSession; nodeId: string; revision: number; unconfirmed: boolean; value: TeamArtCritiqueReportView };

export function useTeamArtCritiqueReport(session: TeamCanvasSession | undefined, nodeId: string, revision: number, unconfirmed: boolean): TeamArtCritiqueReportView {
    const [selection, setSelection] = useState<ReportSelection>();
    useEffect(() => {
        if (!session || !nodeId) return;
        const publish = (value: TeamArtCritiqueReportView) => setSelection({ session, nodeId, revision, unconfirmed, value });
        const controller = new AbortController();
        const stopWatching = onStorageNamespaceChange(() => { controller.abort(); publish({ status: "changed" }); });
        if (unconfirmed || !Number.isSafeInteger(revision) || revision < 1) {
            publish({ status: "changed" });
            return () => { stopWatching(); controller.abort(); };
        }
        let owner: ReturnType<typeof captureArtCritiqueOwner>;
        try { owner = captureArtCritiqueOwner(session); }
        catch { publish({ status: "changed" }); return () => { stopWatching(); controller.abort(); }; }
        publish({ status: "checking" });
        void verifyTeamArtCritiqueReport(session, nodeId, controller.signal).then(result => {
            assertArtCritiqueOwner(owner);
            if (controller.signal.aborted) return;
            if (result.canvasRevision !== revision) { publish({ status: "changed" }); return; }
            if ((result.status === "verified" || result.status === "stale") && result.verifiedState && result.runId) {
                publish({ status: result.status, state: result.verifiedState, runId: result.runId, canvasRevision: result.canvasRevision });
            } else if (result.status === "missing" || result.status === "unverified") {
                publish({ status: result.status });
            } else {
                publish({ status: "error", message: "团队批改报告核验回执无效" });
            }
        }).catch((error: unknown) => {
            if (controller.signal.aborted) return;
            try { assertArtCritiqueOwner(owner); }
            catch { publish({ status: "changed" }); return; }
            publish({ status: "error", message: error instanceof Error ? error.message : "无法核验团队批改报告" });
        });
        return () => { stopWatching(); controller.abort(); };
    }, [session, nodeId, revision, unconfirmed]);
    if (!session || !nodeId) return { status: "missing" };
    if (getTeamCanvasSession() !== session) return { status: "changed" };
    if (!selection || selection.session !== session || selection.nodeId !== nodeId || selection.revision !== revision || selection.unconfirmed !== unconfirmed) return { status: "checking" };
    return selection.value;
}
