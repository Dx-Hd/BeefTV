import { canonicalize } from "json-canonicalize";

import { createClientId } from "@/lib/client-id";
import { DRAWING_DOCUMENTS_STORE_NAME, localForageInstance, localForageStorageForScope } from "@/lib/localforage-storage";
import { getActiveUserScope } from "@/lib/user-scope";
import type { TeamDrawingExportGuard } from "@/lib/canvas/canvas-drawing-guard";
import { ApiError, http } from "@/services/api/request";
import { getCanvasDrawing } from "@/services/api/workspace-data";
import type { TeamCanvasSession } from "@/services/team-canvas-session";
import type { CanvasProject } from "@/stores/canvas/use-canvas-store";

type DrawingReference = { drawingId: string; revision: number };
type DrawingCopyBody = { sourceCanvasId: string; sourceRevision: number; drawings: DrawingReference[] };
export type DrawingCopyIntent = { version: 1; scope: string; sourceId: string; operationId: string; body: string; requestHash: string };
type DrawingCopyReceipt = {
    operationId: string;
    requestHash: string;
    sourceCanvasId: string;
    sourceRevision: number;
    canvasId: string;
    canvasRevision: number;
    drawings: Array<{ sourceDrawingId: string; sourceRevision: number; drawingId: string; revision: number; snapshotHash: string }>;
};

type Check = () => void;

function intentKey(sourceId: string) { return `team-canvas-drawing-copy-intent:${sourceId}`; }

async function digest(value: string) {
    const bytes = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(value));
    return Array.from(new Uint8Array(bytes), (byte) => byte.toString(16).padStart(2, "0")).join("");
}

function parseBody(body: string, sourceId: string): DrawingCopyBody {
    let value: DrawingCopyBody;
    try { value = JSON.parse(body); } catch { throw new Error("绘图复制记录损坏，请先核对原操作"); }
    if (!value || value.sourceCanvasId !== sourceId || !Number.isSafeInteger(value.sourceRevision) || value.sourceRevision < 1 || !Array.isArray(value.drawings) || value.drawings.length === 0) throw new Error("绘图复制记录无效，请先核对原操作");
    const ids = new Set<string>();
    for (const item of value.drawings) {
        if (!item || typeof item.drawingId !== "string" || !item.drawingId || ids.has(item.drawingId) || !Number.isSafeInteger(item.revision) || item.revision < 1) throw new Error("绘图复制记录无效，请先核对原操作");
        ids.add(item.drawingId);
    }
    return value;
}

export async function readDrawingCopyIntent(scope: string, sourceId: string): Promise<DrawingCopyIntent | undefined> {
    const raw = await localForageStorageForScope(scope).getItem(intentKey(sourceId));
    if (!raw) return undefined;
    let value: DrawingCopyIntent;
    try { value = JSON.parse(raw); } catch { throw new Error("绘图复制记录损坏，请先核对原操作"); }
    if (!value || value.version !== 1 || value.scope !== scope || value.sourceId !== sourceId || typeof value.operationId !== "string" || !/^team-copy-[A-Za-z0-9._:-]+$/.test(value.operationId) || typeof value.body !== "string" || !/^[a-f0-9]{64}$/.test(value.requestHash)) throw new Error("绘图复制记录无效，请先核对原操作");
    parseBody(value.body, sourceId);
    if (await digest(value.body) !== value.requestHash) throw new Error("绘图复制记录已变化，请先核对原操作");
    return value;
}

function drawingReferences(project: CanvasProject): DrawingReference[] {
    const ids = new Map<string, number>();
    for (const node of project.nodes) {
        const drawingId = node.metadata?.drawingId;
        if (node.type !== "drawing") {
            if (drawingId) throw new Error("画布包含无法确认的绘图引用");
            continue;
        }
        const revision = node.metadata?.drawingRevision;
        if (!drawingId || !Number.isSafeInteger(revision) || (revision ?? 0) < 1) throw new Error("绘图尚未确认保存，请先打开并保存绘图");
        const existing = ids.get(drawingId);
        if (existing !== undefined && existing !== revision) throw new Error("画布中的绘图版本不一致，请先同步画布");
        ids.set(drawingId, revision!);
    }
    if (!ids.size) throw new Error("画布没有可复制的绘图");
    return [...ids].map(([drawingId, revision]) => ({ drawingId, revision }));
}

export function hasCanvasDrawings(project: Pick<CanvasProject, "nodes">) {
    return project.nodes.some((node) => node.type === "drawing" || Boolean(node.metadata?.drawingId));
}

async function assertDrawingCopyClean(project: CanvasProject, refs: DrawingReference[], guard: TeamDrawingExportGuard, signal: AbortSignal, check: Check) {
    const activeScope = getActiveUserScope();
    const store = localForageInstance(DRAWING_DOCUMENTS_STORE_NAME);
    const prefix = `${activeScope}:${project.id}:`;
    const entries = new Map<string, { version?: unknown; draft?: unknown; removedGeneration?: unknown; committed?: { version?: unknown; engine?: unknown; revision?: unknown; snapshot?: unknown } }>();
    for (const key of await store.keys()) {
        check();
        guard.assertHeld();
        if (!key.startsWith(prefix)) continue;
        const raw = await store.getItem<unknown>(key);
        check();
        guard.assertHeld();
        if (!raw || typeof raw !== "object" || Array.isArray(raw)) throw new Error("绘图本地记录损坏，请先核对草稿");
        const entry = raw as { version?: unknown; draft?: unknown; removedGeneration?: unknown; committed?: { version?: unknown; engine?: unknown; revision?: unknown; snapshot?: unknown } };
        if (entry.version !== 3 || entry.draft != null || entry.removedGeneration) throw new Error("画布存在未保存的绘图草稿或待处理操作，请先处理后复制");
        entries.set(key.slice(prefix.length), entry);
    }
    if (!activeScope) throw new Error("团队画布作用域不可用");
    for (const ref of refs) {
        const result = await getCanvasDrawing(project.id, ref.drawingId, { signal }, guard);
        check();
        guard.assertHeld();
        const drawing = result.drawing;
        if (drawing.revision !== ref.revision) throw new Error("绘图已变化，请先同步画布后复制");
        const entry = entries.get(ref.drawingId);
        if (entry?.committed) {
            const committed = entry.committed;
            if (committed.version !== 2 || committed.engine !== "excalidraw" || !Number.isSafeInteger(committed.revision) || Number(committed.revision) > drawing.revision || (committed.revision === drawing.revision && canonicalize(committed.snapshot) !== canonicalize(drawing.snapshot))) throw new Error("绘图本地记录与团队版本不一致，请先核对绘图");
        }
    }
}

function validateReceipt(intent: DrawingCopyIntent, receipt: DrawingCopyReceipt): string {
    const body = parseBody(intent.body, intent.sourceId);
    if (!receipt || receipt.operationId !== intent.operationId || receipt.requestHash !== intent.requestHash || receipt.sourceCanvasId !== intent.sourceId || receipt.sourceRevision !== body.sourceRevision || typeof receipt.canvasId !== "string" || !receipt.canvasId || receipt.canvasId === intent.sourceId || !Number.isSafeInteger(receipt.canvasRevision) || receipt.canvasRevision < 1 || !Array.isArray(receipt.drawings) || receipt.drawings.length !== body.drawings.length) throw new Error("绘图复制回执不匹配，请核对原操作");
    const expected = new Map(body.drawings.map((item) => [item.drawingId, item.revision]));
    const sources = new Set(expected.keys());
    const targets = new Set<string>();
    for (const item of receipt.drawings) {
        if (!item || expected.get(item.sourceDrawingId) !== item.sourceRevision || typeof item.drawingId !== "string" || !item.drawingId || sources.has(item.drawingId) || targets.has(item.drawingId) || !Number.isSafeInteger(item.revision) || item.revision < 1 || !/^[a-f0-9]{64}$/.test(item.snapshotHash)) throw new Error("绘图复制回执不匹配，请核对原操作");
        expected.delete(item.sourceDrawingId);
        targets.add(item.drawingId);
    }
    if (expected.size) throw new Error("绘图复制回执不匹配，请核对原操作");
    return receipt.canvasId;
}

export async function verifyDrawingCopyIntent(session: TeamCanvasSession, intent: DrawingCopyIntent, signal: AbortSignal, check: Check) {
    const receipt = await http.get<DrawingCopyReceipt>(`/team/canvas-copies/${encodeURIComponent(intent.operationId)}`, { headers: { Authorization: `Bearer ${session.auth.session}` }, signal });
    check();
    return validateReceipt(intent, receipt);
}

export async function acknowledgeDrawingCopyIntent(session: TeamCanvasSession, intent: DrawingCopyIntent, canvasId: string, signal: AbortSignal, check: Check) {
    if (await verifyDrawingCopyIntent(session, intent, signal, check) !== canvasId) throw new Error("绘图复制记录与确认结果不一致");
    check();
    await localForageStorageForScope(intent.scope).removeItem(intentKey(intent.sourceId));
    check();
}

export async function duplicateCanvasWithDrawings(session: TeamCanvasSession, project: CanvasProject, scope: string, guard: TeamDrawingExportGuard, signal: AbortSignal, check: Check, assertLive: Check): Promise<string> {
    if (project.id !== session.canvasId || guard.canvasId !== project.id) throw new Error("请先打开含绘图的画布，再单独复制");
    const revision = project.revision;
    if (typeof revision !== "number" || !Number.isSafeInteger(revision) || revision < 1) throw new Error("源画布版本未确认，请先保存后复制");
    const refs = drawingReferences(project);
    await assertDrawingCopyClean(project, refs, guard, signal, check);
    check();
    guard.assertHeld();
    assertLive();
    const body = JSON.stringify({ sourceCanvasId: project.id, sourceRevision: revision, drawings: refs } satisfies DrawingCopyBody);
    const intent: DrawingCopyIntent = { version: 1, scope, sourceId: project.id, operationId: `team-copy-${createClientId()}`, body, requestHash: await digest(body) };
    check();
    guard.assertHeld();
    assertLive();
    await localForageStorageForScope(scope).setItem(intentKey(project.id), JSON.stringify(intent));
    try {
        check();
        guard.assertHeld();
        assertLive();
    } catch (error) {
        await localForageStorageForScope(scope).removeItem(intentKey(project.id));
        throw error;
    }
    try {
        const receipt = await http.post<DrawingCopyReceipt>(`/team/canvas-copies/${encodeURIComponent(intent.operationId)}`, body, {
            headers: { Authorization: `Bearer ${session.auth.session}`, "Content-Type": "application/json" }, signal, timeout: 180_000, transformRequest: [(data) => data],
        });
        check();
        guard.assertHeld();
        return validateReceipt(intent, receipt);
    } catch (error) {
        check();
        guard.assertHeld();
        if (error instanceof ApiError && (error.status === 409 && error.reason === "team_canvas_copy_source_changed" || error.status && error.status < 500 && ![408, 409, 425, 429].includes(error.status))) {
            await localForageStorageForScope(scope).removeItem(intentKey(project.id));
            throw error;
        }
        try { return await verifyDrawingCopyIntent(session, intent, signal, () => { check(); guard.assertHeld(); }); }
        catch (cause) {
            check();
            guard.assertHeld();
            if (cause instanceof ApiError && cause.status === 401) throw cause;
            if (cause instanceof Error && cause.message === "绘图复制回执不匹配，请核对原操作") throw cause;
            throw new Error("画布复制结果未确认，请重试核对原操作");
        }
    }
}
