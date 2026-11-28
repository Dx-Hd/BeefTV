import { useCallback, useEffect, useRef, useState } from "react";

import { acquireTeamDrawingExportGuard, type TeamDrawingExportGuard } from "@/lib/canvas/canvas-drawing-guard";
import { onStorageNamespaceChange } from "@/lib/user-scope";
import { ApiError } from "@/services/api/request";
import type { TeamCanvas } from "@/services/api/team-member";
import type { StoryboardVideoSettings } from "@/lib/canvas/storyboard-import-document";
import { acknowledgeTeamCanvasCopy, confirmTeamCanvasSaved, duplicateTeamCanvasProject, listTeamCanvasProjects, renameTeamCanvasProject, switchTeamCanvasProject, type TeamCanvasEditorAccess, type TeamCanvasMenuItem } from "@/services/team-canvas-management";
import { clearTeamCanvasCreationIntent, createTeamCanvasRequest, teamCanvasCreationIntent } from "./use-team-canvas-creation";
import { deleteOtherTeamCanvas, prepareTeamCanvasDelete, type TeamCanvasDeleteTarget } from "@/services/team-canvas-delete";
import { exportTeamCanvasArchive } from "@/services/team-canvas-export";
import { getTeamCanvasImportStatus, prepareAnotherTeamCanvasImport, prepareTeamCanvasImport, submitTeamCanvasImport, type TeamCanvasImportIntent } from "@/services/team-canvas-import";
import { prepareTeamCanvasOpen, requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import { loadWorkspaceAssetLibraryPage } from "@/services/workspace-asset-read";

function requestHostSwitch(session: TeamCanvasSession, document: TeamCanvas) {
    if (window.parent === window) throw new Error("团队画布宿主不可用，请重新打开画布");
    prepareTeamCanvasOpen(session, document);
    window.parent.postMessage({ type: "dxtv-team-canvas-switch", fromCanvasId: session.canvasId, canvasId: document.id }, window.location.origin);
}

export function useTeamCanvasManagement(session: TeamCanvasSession | undefined, readOnly: boolean, access: TeamCanvasEditorAccess, projectId: string, defaults: StoryboardVideoSettings) {
    const [canvases, setCanvases] = useState<TeamCanvasMenuItem[]>([]);
    const [listLoading, setListLoading] = useState(false);
    const [listError, setListError] = useState("");
    const [feedback, setFeedback] = useState<{ type: "success" | "warning" | "error"; text: string }>();
    const [repeatImport, setRepeatImport] = useState<TeamCanvasImportIntent>();
    const [pendingDeletion, setPendingDeletion] = useState<TeamCanvasDeleteTarget>();
    const [busy, setBusy] = useState(false);
    const operation = useRef<AbortController | null>(null);
    const listRequest = useRef<AbortController | null>(null);

    const refresh = useCallback(async () => {
        if (!session) return false;
        listRequest.current?.abort();
        const controller = new AbortController();
        listRequest.current = controller;
        setListLoading(true);
        setListError("");
        try {
            const result = await listTeamCanvasProjects(session, controller.signal);
            if (!controller.signal.aborted) setCanvases(result);
            return !controller.signal.aborted;
        } catch (error) {
            if (!controller.signal.aborted) setListError(error instanceof Error ? error.message : "团队画布列表读取失败");
            return false;
        } finally {
            if (!controller.signal.aborted) setListLoading(false);
            if (listRequest.current === controller) listRequest.current = null;
        }
    }, [session]);

    useEffect(() => {
        setCanvases([]);
        setListError("");
        setFeedback(undefined);
        setRepeatImport(undefined);
        setPendingDeletion(undefined);
        setBusy(false);
        const stopWatching = onStorageNamespaceChange(() => {
            listRequest.current?.abort();
            operation.current?.abort();
            operation.current = null;
            setCanvases([]);
            setListLoading(false);
            setPendingDeletion(undefined);
            setRepeatImport(undefined);
            setBusy(false);
        });
        if (session) void refresh();
        return () => {
            stopWatching();
            listRequest.current?.abort();
            operation.current?.abort();
            operation.current = null;
        };
    }, [session, refresh]);

    const switchCanvas = useCallback(async (id: string) => {
        if (!session || operation.current) return;
        const controller = new AbortController();
        operation.current = controller;
        setFeedback(undefined);
        setBusy(true);
        let switched = false;
        try {
            await switchTeamCanvasProject(session, id, access, (_target, document) => {
                requestHostSwitch(session, document);
                switched = true;
            }, controller.signal);
        } catch (error) {
            if (!controller.signal.aborted) setFeedback({ type: "error", text: error instanceof Error ? error.message : "切换画布失败" });
        } finally {
            if (!switched && !controller.signal.aborted) setBusy(false);
            if (!switched && operation.current === controller) operation.current = null;
        }
    }, [access, session]);

    const createCanvas = useCallback(async () => {
        if (!session || readOnly || operation.current) return;
        const controller = new AbortController();
        operation.current = controller;
        setFeedback(undefined);
        setBusy(true);
        let switched = false;
        try {
            await confirmTeamCanvasSaved(session, access, controller.signal);
            const { id, fresh } = teamCanvasCreationIntent(session);
            try {
                await createTeamCanvasRequest(session, id, controller.signal);
            } catch (error) {
                if (fresh && error instanceof ApiError && error.status && error.status < 500 && ![408, 409, 425, 429].includes(error.status)) clearTeamCanvasCreationIntent(session, id);
                throw error;
            }
            await switchTeamCanvasProject(session, id, access, (_target, document) => {
                requestHostSwitch(session, document);
                switched = true;
                clearTeamCanvasCreationIntent(session, id);
            }, controller.signal);
        } catch (error) {
            if (!controller.signal.aborted) setFeedback({ type: "error", text: error instanceof Error ? error.message : "画布创建失败，请重试" });
        } finally {
            if (!switched && !controller.signal.aborted) setBusy(false);
            if (!switched && operation.current === controller) operation.current = null;
        }
    }, [access, readOnly, session]);

    const duplicateCanvas = useCallback(async (id: string) => {
        if (!session || readOnly || operation.current) return;
        const controller = new AbortController();
        operation.current = controller;
        setFeedback(undefined);
        setBusy(true);
        try {
            const copyId = await duplicateTeamCanvasProject(session, id, access, controller.signal);
            if (controller.signal.aborted) return;
            setFeedback({ type: "success", text: "画布副本已创建" });
            void refresh();
            try { await acknowledgeTeamCanvasCopy(session, id, copyId, controller.signal); }
            catch (error) {
                if (!controller.signal.aborted) setFeedback({ type: "warning", text: error instanceof Error ? `副本已创建，但复制记录未清理：${error.message}` : "副本已创建，但复制记录未清理" });
            }
        } catch (error) {
            if (!controller.signal.aborted) setFeedback({ type: "error", text: error instanceof Error ? error.message : "复制画布失败" });
        } finally {
            if (!controller.signal.aborted) setBusy(false);
            if (operation.current === controller) operation.current = null;
        }
    }, [access, readOnly, refresh, session]);

    const renameCanvas = useCallback(async (id: string, title: string) => {
        if (!session || readOnly || operation.current) return;
        const controller = new AbortController();
        operation.current = controller;
        setFeedback(undefined);
        setBusy(true);
        try {
            await renameTeamCanvasProject(session, id, title, access, controller.signal);
            if (!controller.signal.aborted) await refresh();
        } catch (error) {
            if (!controller.signal.aborted) {
                setFeedback({ type: "error", text: error instanceof Error ? error.message : "重命名画布失败" });
                void refresh();
            }
        } finally {
            if (!controller.signal.aborted) setBusy(false);
            if (operation.current === controller) operation.current = null;
        }
    }, [access, readOnly, refresh, session]);

    const requestDeleteCanvas = useCallback(async (id: string) => {
        if (!session || readOnly || session.auth.member.role !== "admin" || operation.current) return;
        const controller = new AbortController();
        operation.current = controller;
        setFeedback(undefined);
        setBusy(true);
        try {
            const target = await prepareTeamCanvasDelete(session, id, controller.signal);
            if (!controller.signal.aborted) setPendingDeletion(target);
        } catch (error) {
            if (!controller.signal.aborted) setFeedback({ type: "error", text: error instanceof Error ? error.message : "无法读取目标画布" });
        } finally {
            if (!controller.signal.aborted) setBusy(false);
            if (operation.current === controller) operation.current = null;
        }
    }, [readOnly, session]);

    const confirmDeleteCanvas = useCallback(async () => {
        if (!session || readOnly || !pendingDeletion || operation.current) throw new Error("无法确认目标画布，请重新操作");
        const controller = new AbortController();
        operation.current = controller;
        setBusy(true);
        try {
            await deleteOtherTeamCanvas(session, pendingDeletion, controller.signal);
            const refreshed = await refresh();
            controller.signal.throwIfAborted();
            requireCurrentTeamCanvasSession(session);
            setFeedback(refreshed
                ? { type: "success", text: "画布已删除，团队素材和任务记录已保留。" }
                : { type: "warning", text: "画布已删除，但列表刷新失败，请稍后刷新。" });
        } catch (error) {
            if (!controller.signal.aborted && error instanceof ApiError && error.status === 409) void refresh();
            throw error;
        } finally {
            if (!controller.signal.aborted) setBusy(false);
            if (operation.current === controller) operation.current = null;
        }
    }, [pendingDeletion, readOnly, refresh, session]);

    const importCanvases = useCallback(async (archive: Blob, previous?: TeamCanvasImportIntent) => {
        if (!session || readOnly || operation.current) return;
        const controller = new AbortController();
        operation.current = controller;
        setRepeatImport(undefined);
        setFeedback(undefined);
        setBusy(true);
        try {
            const intent = previous
                ? await prepareAnotherTeamCanvasImport(session, previous, controller.signal)
                : await prepareTeamCanvasImport(session, archive, controller.signal);
            let result: Awaited<ReturnType<typeof getTeamCanvasImportStatus>> | undefined;
            if (!previous) {
                try { result = await getTeamCanvasImportStatus(session, intent, controller.signal); }
                catch (error) {
                    if (!(error instanceof ApiError && error.status === 404)) throw new Error("无法核对原导入，请重新选择同一备份重试", { cause: error });
                }
            }
            const alreadyImported = result?.status === "committed";
            let statusChecked = alreadyImported;
            if (!alreadyImported) {
                try { result = await submitTeamCanvasImport(session, intent, controller.signal); }
                catch (error) {
                    controller.signal.throwIfAborted();
                    try { result = await getTeamCanvasImportStatus(session, intent, controller.signal); }
                    catch (statusError) {
                        if (statusError instanceof ApiError && statusError.status === 404 && error instanceof ApiError && error.status && error.status < 500 && ![408, 409, 425, 429].includes(error.status)) throw error;
                        throw new Error("导入结果尚未确认，请重新选择同一备份核对原操作", { cause: error });
                    }
                    if (result.status !== "committed") throw new Error("导入尚未完成，请重新选择同一备份继续核对原操作", { cause: error });
                    statusChecked = true;
                }
            }
            let stagingUnconfirmed = false;
            if (!statusChecked) {
                try {
                    const status = await getTeamCanvasImportStatus(session, intent, controller.signal);
                    if (status.status !== "committed" || JSON.stringify(status.projectIds) !== JSON.stringify(result?.projectIds)) throw new Error("导入状态与回执不一致");
                    result = status;
                } catch {
                    controller.signal.throwIfAborted();
                    stagingUnconfirmed = true;
                }
            }
            if (result?.hasStaging) {
                try {
                    await submitTeamCanvasImport(session, intent, controller.signal);
                    const status = await getTeamCanvasImportStatus(session, intent, controller.signal);
                    if (status.status !== "committed" || JSON.stringify(status.projectIds) !== JSON.stringify(result.projectIds)) throw new Error("导入状态与回执不一致");
                    stagingUnconfirmed = status.hasStaging === true;
                } catch {
                    controller.signal.throwIfAborted();
                    stagingUnconfirmed = true;
                }
            }
            controller.signal.throwIfAborted();
            requireCurrentTeamCanvasSession(session);
            const canvasRefreshed = await refresh();
            controller.signal.throwIfAborted();
            requireCurrentTeamCanvasSession(session);
            let assetsRefreshed = true;
            try { await loadWorkspaceAssetLibraryPage({ page: 1, pageSize: 100, status: "active", signal: controller.signal }); }
            catch { assetsRefreshed = false; }
            controller.signal.throwIfAborted();
            requireCurrentTeamCanvasSession(session);
            const count = result?.projectIds?.length || 0;
            const followups = [];
            if (stagingUnconfirmed) followups.push("临时文件尚未确认清理，请重新选择同一备份核对");
            if (!canvasRefreshed || !assetsRefreshed) followups.push("列表刷新失败，请稍后刷新");
            setFeedback(followups.length
                ? { type: "warning", text: `已导入 ${count} 个团队画布，但${followups.join("；")}。` }
                : { type: "success", text: `已导入 ${count} 个团队画布。` });
            if (alreadyImported && !stagingUnconfirmed) setRepeatImport(intent);
        } catch (error) {
            if (!controller.signal.aborted) setFeedback({ type: "error", text: error instanceof Error ? error.message : "团队画布导入失败" });
        } finally {
            if (!controller.signal.aborted) setBusy(false);
            if (operation.current === controller) operation.current = null;
        }
    }, [readOnly, refresh, session]);

    const exportCanvases = useCallback(async (scope: "all" | "current") => {
        if (!session || operation.current) return;
        const controller = new AbortController();
        operation.current = controller;
        setFeedback(undefined);
        setBusy(true);
        let drawingGuard: TeamDrawingExportGuard | undefined;
        try {
            const guard = await acquireTeamDrawingExportGuard(session.canvasId);
            drawingGuard = guard;
            controller.signal.throwIfAborted();
            const result = await exportTeamCanvasArchive(session, {
                readLive: access.readLive,
                assertTransactionIdle: () => {
                    if (operation.current !== controller || controller.signal.aborted) throw new Error("团队画布操作已取消，请重新导出");
                },
                assertDrawingIdle: (canvasId) => {
                    if (canvasId !== guard.canvasId) throw new Error("其他画布的绘图状态无法确认，请打开该画布后单独导出");
                    guard.assertHeld();
                },
            }, { scope, signal: controller.signal });
            if (!controller.signal.aborted && result === "saved") setFeedback({ type: "warning", text: "画布已导出；团队导入目前支持文字、常见图片、WAV 和 MP3 音频、MP4 和 WebM 视频、单页绘图及分组背板，导入个人空间时团队素材关联可能无法恢复。" });
        } catch (error) {
            if (!controller.signal.aborted) setFeedback({ type: "error", text: error instanceof Error ? error.message : "团队画布导出失败" });
        } finally {
            drawingGuard?.release();
            if (!controller.signal.aborted) setBusy(false);
            if (operation.current === controller) operation.current = null;
        }
    }, [access, session]);

    const clearFeedback = useCallback(() => { setFeedback(undefined); setListError(""); }, []);

    const importProps = session && !readOnly ? {
        onImportTeamCanvases: importCanvases,
        repeatTeamImport: Boolean(repeatImport),
        onConfirmRepeatTeamImport: () => { if (repeatImport) void importCanvases(repeatImport.archive, repeatImport); },
        onCancelRepeatTeamImport: () => setRepeatImport(undefined),
        storyboardImport: {
            session, projectId, defaults, access,
            onComplete: ({ id }: { id: string }) => { if (id !== session.canvasId) void switchCanvas(id); },
        },
    } : {};
    return { canvases, listLoading, listError, feedback, clearFeedback, busy, refresh, createCanvas, switchCanvas, duplicateCanvas, renameCanvas, requestDeleteCanvas, confirmDeleteCanvas, pendingDeletion, cancelDeleteCanvas: () => setPendingDeletion(undefined), exportCanvases, importProps };
}
