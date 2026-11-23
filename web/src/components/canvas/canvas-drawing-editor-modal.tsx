import { lazy, Suspense, useEffect, useLayoutEffect, useRef, useState } from "react";
import { AppModal } from "@/components/ui/product/app-modal";
import { Check, Maximize2, X } from "lucide-react";

import type { CanvasDrawingEditorHandle } from "@/components/canvas/canvas-drawing-editor-types";
import { drawingEngineForNode, drawingEngineLabel } from "@/lib/canvas/canvas-drawing-engine";
import { acquireTeamDrawingOperation } from "@/lib/canvas/canvas-drawing-guard";
import { loadCanvasDrawing, saveCanvasDrawing, type CanvasDrawingSnapshot } from "@/lib/canvas/canvas-drawing-storage";
import { useActiveTheme } from "@/stores/canvas/use-canvas-theme-store";
import type { CanvasNodeData } from "@/types/canvas";

const CanvasDrawingExcalidrawEditor = lazy(() => import("@/components/canvas/canvas-drawing-excalidraw-editor").then((module) => ({ default: module.CanvasDrawingExcalidrawEditor })));

type CanvasDrawingEditorModalProps = {
    open: boolean;
    projectId: string;
    node: CanvasNodeData | null;
    onClose: () => void;
    onSaved: (nodeId: string, summary: Pick<CanvasDrawingSnapshot, "engine" | "revision" | "updatedAt" | "shapeCount" | "pageCount">) => void;
};

export function CanvasDrawingEditorModal({ open, projectId, node, onClose, onSaved }: CanvasDrawingEditorModalProps) {
    const colorScheme = useActiveTheme();
    const engine = drawingEngineForNode(node);
    const currentRef = useRef<CanvasDrawingSnapshot | null>(null);
    const editorRef = useRef<CanvasDrawingEditorHandle | null>(null);
    const [snapshot, setSnapshot] = useState<unknown>(null);
    const [loaded, setLoaded] = useState(false);
    const [ready, setReady] = useState(false);
    const [saving, setSaving] = useState(false);
    const [loadError, setLoadError] = useState("");
    const [saveError, setSaveError] = useState("");
    const [draftHint, setDraftHint] = useState("");
    const [guardedDrawing, setGuardedDrawing] = useState<{ projectId: string; drawingId: string } | null>(null);
    const drawingId = node?.metadata?.drawingId;
    const guardReady = guardedDrawing?.projectId === projectId && guardedDrawing?.drawingId === drawingId;

    useLayoutEffect(() => {
        if (!open || !drawingId) return;
        let active = true;
        let release: (() => void) | undefined;
        setGuardedDrawing(null);
        setLoadError("");
        setSaveError("");
        void (async () => {
            try {
                const unlock = await acquireTeamDrawingOperation(projectId);
                if (!active) { unlock(); return; }
                release = unlock;
                setGuardedDrawing({ projectId, drawingId });
            } catch (error) {
                if (!active) return;
                const detail = error instanceof Error ? error.message : "绘图暂时无法打开";
                setLoadError(detail);
            }
        })();
        return () => { active = false; release?.(); };
    }, [drawingId, open, projectId]);

    useEffect(() => {
        if (!open || !drawingId || !guardReady) return;
        let cancelled = false;
        setLoaded(false);
        setReady(false);
        setLoadError("");
        setDraftHint("");
        setSnapshot(null);
        currentRef.current = null;
        void loadCanvasDrawing(projectId, drawingId).then((saved) => {
            if (cancelled) return;
            if (saved && saved.engine !== engine) throw new Error(`绘图节点标记为 ${drawingEngineLabel(engine)}，但文档属于 ${drawingEngineLabel(saved.engine)}`);
            currentRef.current = saved;
            setSnapshot(saved?.snapshot || null);
            setDraftHint(saved?.canonicalMissing ? "工作区里没有这份绘图，草稿已留在本机" : saved?.origin === "draft" ? "有未保存的修改" : "");
            setLoaded(true);
        }).catch((error) => {
            if (cancelled) return;
            const detail = error instanceof Error ? error.message : "绘图文档无法读取";
            setLoadError(detail);
        });
        return () => { cancelled = true; };
    }, [drawingId, engine, guardReady, open, projectId]);

    const handleSave = async () => {
        const editor = editorRef.current;
        if (!node?.metadata?.drawingId || !guardReady || !ready || !editor) return false;
        setSaving(true);
        let release: (() => void) | undefined;
        try {
            release = await acquireTeamDrawingOperation(projectId);
            const draft = await editor.createSave();
            const saved = await saveCanvasDrawing(projectId, node.metadata.drawingId, engine, draft.snapshot, currentRef.current, draft.preview, draft.render);
            currentRef.current = saved;
            setDraftHint(saved.canonicalMissing ? "工作区里没有这份绘图，草稿已留在本机" : "");
            setSaveError("");
            onSaved(node.id, saved);
            return true;
        } catch (error) {
            setSaveError(error instanceof Error ? `绘图保存失败：${error.message}` : "绘图保存失败");
            return false;
        } finally {
            release?.();
            setSaving(false);
        }
    };

    const handleClose = async () => {
        if (saving) return;
        if (!loadError && ready && !(await handleSave())) return;
        onClose();
    };

    return (
        <AppModal flush open={open} onCancel={() => void handleClose()} footer={null} closable={false} destroyOnHidden width="100vw" centered className="canvas-drawing-editor-modal">
            <div className="flex h-[min(92dvh,980px)] flex-col">
                <div className="flex h-12 shrink-0 items-center justify-between border-b px-4" style={{ background: "var(--background)", borderColor: "var(--border)" }}>
                    <div className="flex min-w-0 items-center gap-2"><Maximize2 className="size-4 opacity-55" /><span className="truncate text-sm font-semibold">{node?.title || "绘图"}</span><span className="text-[var(--fs-label)] opacity-45">{drawingEngineLabel(engine)} · {ready ? "已加载" : "正在加载"}</span>{draftHint ? <span className="truncate text-[var(--fs-label)] text-amber-700 dark:text-amber-300">{draftHint}</span> : null}</div>
                    <div className="flex items-center gap-2">
                        <button type="button" className="inline-flex h-8 items-center gap-1.5 rounded-md border px-3 text-xs font-medium transition hover:bg-black/5 disabled:opacity-45 dark:hover:bg-white/10" disabled={!ready || saving} onClick={() => void handleSave()}><Check className="size-3.5" />{saving ? "保存中" : "保存绘图"}</button>
                        <button type="button" className="grid size-8 place-items-center rounded-md border transition hover:bg-black/5 disabled:opacity-45 dark:hover:bg-white/10" aria-label="关闭绘图编辑器" disabled={saving} onClick={() => void handleClose()}><X className="size-4" /></button>
                    </div>
                </div>
                {saveError ? <div role="alert" className="shrink-0 break-words border-b px-4 py-2 text-sm" style={{ color: "var(--status-error)", borderColor: "var(--border)", background: "var(--background)" }}>{saveError}</div> : null}
                <div className="relative min-h-0 flex-1">
                    {loadError ? <EditorState title="绘图无法打开" detail={loadError} /> : guardReady && loaded ? (
                        <Suspense fallback={<EditorState title="正在载入绘图工具" />}>
                            <CanvasDrawingExcalidrawEditor ref={editorRef} snapshot={snapshot} colorScheme={colorScheme} onReady={() => setReady(true)} />
                        </Suspense>
                    ) : <EditorState title="正在准备绘图画布" />}
                </div>
            </div>
        </AppModal>
    );
}

function EditorState({ title, detail }: { title: string; detail?: string }) {
    return <div className="grid h-full place-items-center px-6 text-center"><div role={detail ? "alert" : undefined}><div className="text-sm font-medium">{title}</div>{detail ? <div className="mt-1 break-words text-sm">{detail}</div> : null}</div></div>;
}
