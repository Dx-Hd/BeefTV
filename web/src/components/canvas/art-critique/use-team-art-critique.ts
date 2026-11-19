import { useCallback, useEffect, useRef, useState } from "react";
import { artCritiqueSourceFingerprint, type ArtCritiquePipelineStage } from "@/lib/art-critique/contracts";
import { getTeamArtCritiqueModels, getActiveTeamArtCritique, verifyTeamArtCritiqueReport, type TeamArtCritiqueModel } from "@/services/api/team-art-critique";
import { hasUnconfirmedCanvasEdits, refreshLocalCanvasProjectIfChanged } from "@/services/local-workspace-repository";
import { teamArtCritiqueStorageJournal, type TeamArtCritiqueQuote } from "@/services/team-art-critique-execution";
import { runTeamArtCritiqueAndApply, teamArtCritiqueDeliveryStorage } from "@/services/team-art-critique-run";
import { assertArtCritiqueOwner, captureArtCritiqueOwner } from "@/services/team-art-critique-scope";
import { getTeamCanvasSession } from "@/services/team-canvas-session";
import { useCanvasStore } from "@/stores/canvas/use-canvas-store";
import type { CanvasNodeData } from "@/types/canvas";
import { useTeamArtCritiqueReport } from "./use-team-art-critique-report";

type Approval = { quote: TeamArtCritiqueQuote; resolve: (confirmed: boolean) => void };
const deliveries = teamArtCritiqueDeliveryStorage();

export function useTeamArtCritique(open: boolean, node: CanvasNodeData | null, source: CanvasNodeData | undefined) {
    const session = open ? getTeamCanvasSession() : undefined;
    const project = useCanvasStore((store) => store.projects.find((item) => item.id === session?.canvasId));
    const revision = project?.revision ?? 0;
    const unconfirmed = session ? hasUnconfirmedCanvasEdits(session.canvasId) : false;
    const report = useTeamArtCritiqueReport(session, node?.id || "", revision, unconfirmed);
    const [models, setModels] = useState<TeamArtCritiqueModel[]>([]);
    const [modelKey, setModelKey] = useState("");
    const [loading, setLoading] = useState(false);
    const [error, setError] = useState("");
    const [running, setRunning] = useState(false);
    const [stage, setStage] = useState<ArtCritiquePipelineStage>();
    const [approval, setApproval] = useState<Approval>();
    const controller = useRef<AbortController | undefined>(undefined);
    const pendingApproval = useRef<Approval | undefined>(undefined);
    const latest = useRef({ node, source });
    latest.current = { node, source };

    const decide = useCallback((confirmed: boolean) => {
        const pending = pendingApproval.current;
        pendingApproval.current = undefined;
        setApproval(undefined);
        pending?.resolve(confirmed);
    }, []);
    const stop = useCallback(() => { controller.current?.abort(); decide(false); }, [decide]);
    useEffect(() => stop, [stop, session, node?.id, source?.id]);
    useEffect(() => {
        setModels([]);
        setModelKey("");
        setError("");
        if (!session) return;
        let owner: ReturnType<typeof captureArtCritiqueOwner>;
        try { owner = captureArtCritiqueOwner(session); }
        catch (cause) { setError(cause instanceof Error ? cause.message : "团队会话已变化"); setLoading(false); return; }
        const abort = new AbortController();
        setLoading(true);
        void getTeamArtCritiqueModels(session, abort.signal).then((items) => {
            assertArtCritiqueOwner(owner);
            if (abort.signal.aborted) return;
            setModels(items);
            setModelKey((current) => items.some((item) => item.modelKey === current) ? current : items[0]?.modelKey || "");
        }).catch((cause: unknown) => {
            if (!abort.signal.aborted) setError(cause instanceof Error ? cause.message : "无法读取团队批改模型");
        }).finally(() => { if (!abort.signal.aborted) setLoading(false); });
        return () => { abort.abort(); setLoading(false); };
    }, [session]);

    const run = useCallback(async () => {
        if (!session || !node || !source || controller.current) return;
        let owner: ReturnType<typeof captureArtCritiqueOwner>;
        try { owner = captureArtCritiqueOwner(session); }
        catch (cause) { setError(cause instanceof Error ? cause.message : "团队会话已变化"); return; }
        const abort = new AbortController();
        controller.current = abort;
        setRunning(true);
        setStage("preparing");
        setError("");
        try {
            if (!session.auth.member.active || !["admin", "editor"].includes(session.auth.member.role)) throw new Error("当前成员没有批改权限");
            const pending = await deliveries.load(session, node.id);
            assertArtCritiqueOwner(owner);
            abort.signal.throwIfAborted();
            const active = pending ? undefined : await getActiveTeamArtCritique(session, node.id, abort.signal);
            assertArtCritiqueOwner(owner);
            abort.signal.throwIfAborted();
            const current = useCanvasStore.getState().projects.find((item) => item.id === session.canvasId);
            if (!current || !Number.isSafeInteger(current.revision) || !current.revision || hasUnconfirmedCanvasEdits(session.canvasId)) throw new Error("画布尚未保存，请先保存并确认后重试");
            const sourceKey = source.metadata?.storageKey || "";
            if (!sourceKey.startsWith("resource:") || sourceKey.length <= 9) throw new Error("请连接团队画布中已保存的图片");
            const resourceId = sourceKey.slice(9);
            const activeRequest = active?.state === "open" ? active.request : undefined;
            if (active && active.state !== "missing" && (!activeRequest || !active.runId || active.canvasId !== session.canvasId || active.nodeId !== node.id || active.sourceNodeId !== source.id || active.resourceId !== resourceId || active.canvasRevision !== current.revision)) throw new Error("原批改或画布版本需要核对，请先恢复原操作");
            if (pending && (pending.canvasId !== session.canvasId || pending.nodeId !== node.id || pending.sourceNodeId !== source.id || pending.resourceId !== resourceId)) throw new Error("原批改交付与当前画布不一致，请先核对");
            const model = models.find((item) => item.modelKey === modelKey);
            if (!pending && !activeRequest && !model) throw new Error("暂无可用的团队批改模型，请联系管理员配置积分");
            const runId = pending?.runId || active?.runId || `art-critique-${crypto.randomUUID()}`;
            const selectedModel = pending?.state.lastRunModel || activeRequest?.modelKey || model?.modelKey;
            if (!selectedModel) throw new Error("原批改模型无法确认，请先核对原操作");
            const maxOutputTokens = activeRequest?.maxOutputTokens || (model ? Math.min(model.maxOutputTokens, 4096) : 1);
            const sourceFingerprint = artCritiqueSourceFingerprint(source);
            const liveTarget = JSON.stringify([node, source]);
            const projectTarget = JSON.stringify([current.nodes, current.connections]);
            const check = () => {
                assertArtCritiqueOwner(owner);
                abort.signal.throwIfAborted();
                const latestProject = useCanvasStore.getState().projects.find((item) => item.id === session.canvasId);
                if (!pending && (!latestProject || latestProject.revision !== current.revision || hasUnconfirmedCanvasEdits(session.canvasId) || JSON.stringify([latestProject.nodes, latestProject.connections]) !== projectTarget || JSON.stringify([latest.current.node, latest.current.source]) !== liveTarget)) throw new Error("画布已变化，请保存后重新核对批改");
            };
            check();
            const result = await runTeamArtCritiqueAndApply({
                session, runId, nodeId: node.id, sourceNodeId: source.id, resourceId,
                canvasRevision: pending?.canvasRevision || current.revision, modelKey: selectedModel, maxOutputTokens,
                title: source.title || "", sourceFingerprint, signal: abort.signal,
                stageJournal: teamArtCritiqueStorageJournal(window.localStorage), deliveryJournal: deliveries,
                onStage: (value) => { check(); setStage(value); },
                confirm: (quote) => new Promise<boolean>((resolve) => {
                    check();
                    const entry = { quote, resolve: (confirmed: boolean) => {
                        try { check(); resolve(confirmed); } catch { resolve(false); }
                    } };
                    pendingApproval.current = entry;
                    setApproval(entry);
                }),
            });
            assertArtCritiqueOwner(owner);
            await refreshLocalCanvasProjectIfChanged(session.canvasId, () => assertArtCritiqueOwner(owner));
            assertArtCritiqueOwner(owner);
            const verified = await verifyTeamArtCritiqueReport(session, node.id, abort.signal);
            assertArtCritiqueOwner(owner);
            const projected = useCanvasStore.getState().projects.find((item) => item.id === session.canvasId);
            if (verified.status !== "verified" || verified.runId !== result.receipt.runId || !projected || projected.revision !== verified.canvasRevision || projected.nodes.find((item) => item.id === node.id)?.metadata?.artCritique?.lastRunId !== result.receipt.runId || hasUnconfirmedCanvasEdits(session.canvasId)) throw new Error("批改已交付，画布仍在同步，请恢复原操作后核对");
            await deliveries.acknowledge(session, node.id, result.receipt.runId);
        } catch (cause) {
            if (!abort.signal.aborted) setError(cause instanceof Error ? cause.message : "团队批改失败");
        } finally {
            if (controller.current === abort) controller.current = undefined;
            decide(false);
            setRunning(false);
            setStage(undefined);
        }
    }, [session, node, source, models, modelKey, decide]);

    return { report, models, modelKey, setModelKey, loading, error, running, stage, approval, decide, run, stop, revision, unconfirmed, canEdit: Boolean(session?.auth.member.active && ["admin", "editor"].includes(session.auth.member.role)) };
}
