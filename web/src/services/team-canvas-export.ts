import { canonicalize } from "json-canonicalize";

import { sameCanvasDocument } from "@/lib/canvas/canvas-content";
import { summarizeCanvasDrawing } from "@/lib/canvas/canvas-drawing-storage";
import { preflightCanvasArchive } from "@/lib/canvas/canvas-export";
import { parseCanvasStorageDocument } from "@/lib/canvas/canvas-storage-revision";
import { archiveFileExtension } from "@/lib/export-integrity";
import { sanitizeDownloadFileName } from "@/lib/canvas/canvas-media-download";
import { isEmbeddedRuntime } from "@/lib/embedded-runtime";
import { APP_STATE_STORE_NAME, DRAWING_DOCUMENTS_STORE_NAME, localForageInstance, localForageStorageForScope } from "@/lib/localforage-storage";
import { getActiveUserScope, onStorageNamespaceChange } from "@/lib/user-scope";
import { ARCHIVE_MAX_ENTRY_BYTES, ARCHIVE_MAX_FILES, ARCHIVE_MAX_TOTAL_BYTES, createZip } from "@/lib/zip";
import { teamMemberMe, type TeamAsset, type TeamCanvas } from "@/services/api/team-member";
import type { CanvasDrawingRecord } from "@/services/api/workspace-data";
import { http } from "@/services/api/request";
import { loadCanvasOperationJournal } from "@/services/canvas-operation-journal";
import { isWailsNativeShell, MAX_OWNED_ARTIFACT_BYTES, saveOwnedOrBrowserBlob } from "@/services/desktop-media-save";
import { hasUnconfirmedCanvasEdits } from "@/services/local-workspace-repository";
import { normalizeTeamCanvasProject } from "@/services/team-canvas-document";
import { teamCanvasLiveMatchesSaved } from "@/services/team-canvas-management";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import { lookupTeamResource, readTeamResource } from "@/services/team-resource";
import { CANVAS_STORE_KEY, useCanvasStore, type CanvasProject } from "@/stores/canvas/use-canvas-store";
import type { CanvasDrawingExport, CanvasExportAsset, CanvasExportFile } from "@/types/canvas-export";

export type TeamCanvasExportAccess = {
    readLive: () => Pick<CanvasProject, "nodes" | "connections" | "chatSessions" | "activeChatId">;
    assertTransactionIdle: () => void;
    assertDrawingIdle?: (canvasId: string) => void;
};

export type TeamCanvasExportProgress = { phase: "loading" | "media" | "packing" | "saving"; completed?: number; total?: number };

type ExportSave = (name: string, blob: Blob, check: () => void) => Promise<"saved" | "cancelled">;
export type TeamCanvasExportOptions = { scope?: "all" | "current"; signal?: AbortSignal; onProgress?: (progress: TeamCanvasExportProgress) => void; saveNewFile?: ExportSave };
type Media = { blob: Blob; mimeType: string };
type AssetItem = { document: TeamAsset; files: CanvasExportAsset[] };
type DrawingRef = { canvasId: string; drawingId: string; revision?: number; shapeCount: number; pageCount: number };
type DrawingSource = { reference: DrawingRef; record: CanvasDrawingRecord };

function guardTeamSession(session: TeamCanvasSession, signal?: AbortSignal) {
    requireCurrentTeamCanvasSession(session);
    signal?.throwIfAborted();
    const scope = getActiveUserScope();
    const expected = isEmbeddedRuntime() ? `embedded-workspace-v1:${session.scope}` : session.scope;
    if (scope !== expected) throw new Error("团队画布作用域不匹配，请重新打开画布");
    const controller = new AbortController();
    const close = onStorageNamespaceChange(() => controller.abort());
    const combined = signal ? AbortSignal.any([signal, controller.signal]) : controller.signal;
    const check = () => {
        combined.throwIfAborted();
        requireCurrentTeamCanvasSession(session);
        if (getActiveUserScope() !== scope) throw new Error("团队画布作用域已切换，请重新打开画布");
    };
    return { scope, signal: combined, check, close };
}

type ExportGuard = ReturnType<typeof guardTeamSession>;

function decimalIdentity(source: string) {
    const match = /^(-?)(\d+)(?:\.(\d+))?(?:[eE]([+-]?\d+))?$/.exec(source);
    if (!match) return "invalid";
    let digits = `${match[2]}${match[3] || ""}`.replace(/^0+/, "");
    if (!digits) return "0";
    let exponent = Number(match[4] || 0) - (match[3]?.length || 0);
    while (digits.endsWith("0")) { digits = digits.slice(0, -1); exponent++; }
    return `${match[1]}${digits}e${exponent}`;
}

function parseExactResponse(data: unknown) {
    if (typeof data !== "string") throw new Error("团队数据原文不可用，无法核对数字精度");
    return JSON.parse(data, (_key, value: unknown, context?: { source?: string }) => {
        if (typeof value === "number") {
            if (!context?.source) throw new Error("当前浏览器无法核对团队数据的数字精度");
            if (!Number.isFinite(value) || decimalIdentity(context.source) !== decimalIdentity(String(value))) throw new Error("团队数据含无法精确保留的数字，导出已停止");
        }
        return value;
    });
}

function readTeamExportJSON<T>(session: TeamCanvasSession, path: string, signal: AbortSignal) {
    return http.get<T>(path, {
        headers: { Authorization: `Bearer ${session.auth.session}` }, signal, transformResponse: [parseExactResponse],
    });
}

async function readTeamExportCanvases(session: TeamCanvasSession, signal: AbortSignal) {
    const rows = await readTeamExportJSON<TeamCanvas[]>(session, "/team/canvases", signal);
    if (!Array.isArray(rows)) throw new Error("团队画布列表无效");
    // 摘要列表只有节点缩略。分次获取完整文档，避免后端一次加载所有画布。
    const ids = new Set<string>();
    for (const [index, row] of rows.entries()) {
        signal.throwIfAborted();
        if (!row || typeof row.id !== "string" || !row.id.trim() || row.id !== row.id.trim() || ids.has(row.id) || !Number.isSafeInteger(row.revision) || (row.revision ?? 0) < 1) throw new Error("团队画布列表无效");
        ids.add(row.id);
        if (row.connections !== undefined) continue;
        requireCurrentTeamCanvasSession(session);
        const document = await readTeamExportJSON<TeamCanvas>(session, `/team/canvases/${encodeURIComponent(row.id)}`, signal);
        signal.throwIfAborted();
        if (document?.id !== row.id || document.revision !== row.revision) throw new Error("团队画布已变化，请重新导出");
        rows[index] = document;
    }
    return rows;
}

function readTeamExportAsset(session: TeamCanvasSession, id: string, signal: AbortSignal) {
    return readTeamExportJSON<TeamAsset>(session, `/team/assets/${encodeURIComponent(id)}`, signal);
}

function assertSafeDocument(value: unknown, token: string): void {
    if (typeof value === "number") {
        if (!Number.isFinite(value) || (Number.isInteger(value) && !Number.isSafeInteger(value))) throw new Error("画布或素材含无法精确保留的数字，导出已停止");
        return;
    }
    if (typeof value === "string") {
        if ((token && value.includes(token)) || /\bBearer\s+\S+/i.test(value)) throw new Error("画布或素材包含凭据，导出已停止");
        if (/^(?:https?:\/\/|\/)/i.test(value)) {
            let url: URL;
            try { url = new URL(value, "http://localhost"); } catch { throw new Error("画布或素材包含无效地址，导出已停止"); }
            if (url.username || url.password || [...url.searchParams.keys()].some((key) => /(?:token|secret|signature|credential|password|api[_-]?key)/i.test(key))) throw new Error("画布或素材地址包含私密凭据，导出已停止");
        }
        return;
    }
    if (!value || typeof value !== "object") return;
    if (Array.isArray(value)) {
        value.forEach((item) => assertSafeDocument(item, token));
        return;
    }
    for (const [key, child] of Object.entries(value)) {
        if (/^(?:authorization|api[_-]?key|access[_-]?token|refresh[_-]?token|token|password|secret|client[_-]?secret|credentials|model[_-]?config)$/i.test(key) && child != null && child !== "") throw new Error("画布或素材包含私密配置，导出已停止");
        assertSafeDocument(child, token);
    }
}

function collectReferences(value: unknown, keys: Set<string>, assets: Set<string>, drawingMetadata?: WeakSet<object>) {
    if (typeof value === "string") {
        for (const match of value.matchAll(/@\[asset:([^\]]+)\]/g)) assets.add(match[1]);
        if (/^resource:[^\s]+$/.test(value)) keys.add(value);
        if (value.startsWith("/api/team/resources/") || value.startsWith("/api/resources/")) {
            const match = /^\/api\/(?:team\/)?resources\/([^/?#]+)\/file$/.exec(value);
            let id = "";
            try { id = match ? decodeURIComponent(match[1]) : ""; } catch { /* invalid encoding */ }
            if (!id || /[\s/]/.test(id)) throw new Error("团队资源地址无效，导出已停止");
            keys.add(`resource:${id}`);
        }
        return;
    }
    if (!value || typeof value !== "object") return;
    if (Array.isArray(value)) {
        value.forEach((child) => collectReferences(child, keys, assets, drawingMetadata));
        return;
    }
    const record = value as Record<string, unknown>;
    if (record.drawingId != null && record.drawingId !== "" && !drawingMetadata?.has(record)) throw new Error("画布包含无法确认的画板引用，导出已停止");
    if (typeof record.characterAssetId === "string" && record.characterAssetId.trim()) throw new Error("团队角色素材文档无法完整读取，导出已停止");
    if (record.storageKey != null && record.storageKey !== "") {
        if (typeof record.storageKey !== "string" || !/^resource:[^\s]+$/.test(record.storageKey)) throw new Error("画布或素材含未保存到团队的文件，导出已停止");
        keys.add(record.storageKey);
    }
    if (record.assetId != null && record.assetId !== "") {
        if (typeof record.assetId !== "string" || !record.assetId.trim() || record.assetId !== record.assetId.trim()) throw new Error("团队素材身份无效");
        assets.add(record.assetId);
    }
    for (const child of Object.values(record)) collectReferences(child, keys, assets, drawingMetadata);
}

function collectProjectDrawings(project: CanvasProject, allowed: WeakSet<object>): DrawingRef[] {
    const drawings = new Map<string, DrawingRef>();
    for (const node of project.nodes) {
        if (node.type !== "drawing") continue;
        const metadata = node.metadata;
        const id = metadata?.drawingId;
        if (!metadata || typeof id !== "string" || !id.trim() || id !== id.trim()) throw new Error("画布包含无效的画板引用");
        if (metadata?.drawingEngine && metadata.drawingEngine !== "excalidraw") throw new Error("画板引擎无法恢复，导出已停止");
        if (metadata?.drawingPreviewStorageKey || (metadata?.drawingPreviewUrl && !metadata.drawingPreviewUrl.startsWith("data:image/")) || (metadata?.content && !metadata.content.startsWith("data:image/"))) throw new Error("画板包含无法恢复的预览引用，导出已停止");
        const revision = metadata.drawingRevision;
        const shapeCount = metadata.drawingShapeCount ?? 0;
        const pageCount = metadata.drawingPageCount ?? 1;
        if (revision !== undefined && (!Number.isSafeInteger(revision) || revision < 1)) throw new Error("画板版本尚未确认，请先保存绘图");
        if (!Number.isSafeInteger(shapeCount) || shapeCount < 0 || !Number.isSafeInteger(pageCount) || pageCount !== 1) throw new Error("画板摘要无效，导出已停止");
        const existing = drawings.get(id);
        if (existing && (existing.revision !== revision || existing.shapeCount !== shapeCount || existing.pageCount !== pageCount)) throw new Error("画板引用的版本不一致，导出已停止");
        drawings.set(id, { canvasId: project.id, drawingId: id, revision, shapeCount, pageCount });
        allowed.add(metadata);
    }
    return [...drawings.values()];
}

function checkProjects(input: unknown, session: TeamCanvasSession): CanvasProject[] {
    if (!Array.isArray(input) || !input.length) throw new Error("团队画布列表为空或无法读取");
    const seen = new Set<string>();
    return input.map((value) => {
        if (!value || typeof value !== "object") throw new Error("团队画布列表无效");
        const project = value as CanvasProject;
        if (typeof project.id !== "string" || !project.id.trim() || project.id !== project.id.trim() || seen.has(project.id) || typeof project.title !== "string" || !Number.isSafeInteger(project.revision) || (project.revision ?? 0) < 1 || !Array.isArray(project.nodes) || !Array.isArray(project.connections)) throw new Error("团队画布列表无效");
        if (project.folderId) throw new Error("团队画布引用的文件夹无法完整读取，导出已停止");
        seen.add(project.id);
        assertSafeDocument(project, session.auth.session);
        for (const node of project.nodes) {
            if (!node || typeof node.id !== "string" || !node.id || typeof node.type !== "string") throw new Error("团队画布节点无效");
            if (node.metadata?.fileUpload || node.metadata?.mediaConversion?.status === "processing" || node.metadata?.generationSubmissionState === "submitting" || node.metadata?.generationSubmissionState === "unknown") throw new Error("团队画布存在未完成的上传或事务，请先处理后重试");
            if (["image", "video", "audio"].includes(node.type)) {
                const content = node.metadata?.content;
                const key = node.metadata?.storageKey;
                if (content && !key && !content.startsWith("data:")) throw new Error("团队画布含未保存的媒体，导出已停止");
            }
        }
        return project;
    });
}

async function readSelectedProjects(session: TeamCanvasSession, singleCanvasOnly: boolean, signal: AbortSignal) {
    if (!singleCanvasOnly) return checkProjects(await readTeamExportCanvases(session, signal), session);
    const document = await readTeamExportJSON<TeamCanvas>(session, `/team/canvases/${encodeURIComponent(session.canvasId)}`, signal);
    const projects = checkProjects([document], session);
    if (projects[0].id !== session.canvasId) throw new Error("团队画布回执不匹配，请重新打开画布");
    return projects;
}

function requireDrawingIdle(session: TeamCanvasSession, access: TeamCanvasExportAccess, canvasId: string) {
    if (canvasId !== session.canvasId) throw new Error("其他画布的绘图状态无法确认，请打开该画布后单独导出");
    if (!access.assertDrawingIdle) throw new Error("无法确认绘图编辑状态，请先保存并关闭绘图后重试");
    access.assertDrawingIdle(canvasId);
}

function drawingResourceId(value: unknown) {
    if (value === undefined || value === "") return "";
    if (typeof value !== "string" || !value.trim() || value !== value.trim() || /\s/.test(value)) throw new Error("画板资源身份无效，导出已停止");
    return value;
}

function validateDrawingSnapshot(snapshot: unknown) {
    if (!snapshot || typeof snapshot !== "object" || Array.isArray(snapshot)) throw new Error("画板快照无效，导出已停止");
    const document = snapshot as Record<string, unknown>;
    if (document.elements !== undefined && !Array.isArray(document.elements)) throw new Error("画板快照无效，导出已停止");
    if (document.files !== undefined && (!document.files || typeof document.files !== "object" || Array.isArray(document.files))) throw new Error("画板素材无效，导出已停止");
    const embedded = (document.files || {}) as Record<string, unknown>;
    for (const element of (document.elements || []) as unknown[]) {
        if (!element || typeof element !== "object" || Array.isArray(element)) throw new Error("画板快照无效，导出已停止");
        const shape = element as Record<string, unknown>;
        if (shape.type !== "image" || shape.isDeleted === true) continue;
        if (shape.status === "pending" || shape.status === "error") throw new Error("画板图片尚未就绪，导出已停止");
        const file = typeof shape.fileId === "string" ? embedded[shape.fileId] : undefined;
        if (!file || typeof file !== "object" || Array.isArray(file) || typeof (file as Record<string, unknown>).dataURL !== "string" || !/^data:image\/[^,]+,.+/is.test((file as Record<string, unknown>).dataURL as string)) throw new Error("画板缺少嵌入图片，导出已停止");
    }
    const keys = new Set<string>();
    const assets = new Set<string>();
    collectReferences(snapshot, keys, assets);
    if (keys.size || assets.size) throw new Error("画板包含无法恢复的外部素材引用，导出已停止");
}

async function readTeamDrawing(session: TeamCanvasSession, reference: DrawingRef, guard: ExportGuard): Promise<CanvasDrawingRecord> {
    const path = `/team/canvases/${encodeURIComponent(reference.canvasId)}/drawings/${encodeURIComponent(reference.drawingId)}`;
    const result = await readTeamExportJSON<{ drawing: CanvasDrawingRecord }>(session, path, guard.signal);
    guard.check();
    const record = result?.drawing;
    if (!record || record.drawingId !== reference.drawingId || record.engine !== "excalidraw" || !Number.isSafeInteger(record.revision) || record.revision < 1 || !Number.isSafeInteger(record.shapeCount) || record.shapeCount < 0 || !Number.isSafeInteger(record.pageCount) || record.pageCount !== 1 || typeof record.updatedAt !== "string" || !record.updatedAt) throw new Error("团队画板回执无效，导出已停止");
    if (reference.revision !== undefined && reference.revision !== record.revision) throw new Error("画布引用的画板版本已变化，请先同步画布");
    if (reference.shapeCount !== record.shapeCount || reference.pageCount !== record.pageCount) throw new Error("画布中的画板摘要与保存内容不一致，请先同步画布");
    assertSafeDocument(record, session.auth.session);
    validateDrawingSnapshot(record.snapshot);
    const summary = summarizeCanvasDrawing(record.engine, record.snapshot);
    if (summary.shapeCount !== record.shapeCount || summary.pageCount !== record.pageCount) throw new Error("画板摘要与快照不一致，导出已停止");
    const previewId = drawingResourceId(record.previewResourceId);
    if (record.shapeCount > 0 && (!previewId || !record.render)) throw new Error("画板缺少预览或生成图，请重新保存绘图后导出");
    if (record.render) {
        const id = drawingResourceId(record.render.resourceId);
        if (!id || !record.render.pageId || !Number.isSafeInteger(record.render.width) || (record.render.width ?? 0) < 1 || !Number.isSafeInteger(record.render.height) || (record.render.height ?? 0) < 1 || record.render.mimeType !== "image/png" || record.render.background !== "white" || (record.render.storageKey && record.render.storageKey !== `resource:${id}`)) throw new Error("画板渲染信息不完整，导出已停止");
    }
    return record;
}

async function assertDrawingCachesClean(session: TeamCanvasSession, drawings: DrawingSource[], guard: ExportGuard) {
    const scopes = [guard.scope];
    if (session.auth.member.role === "viewer") scopes.push(guard.scope.replace(/:viewer$/, ":editor"));
    const store = localForageInstance(DRAWING_DOCUMENTS_STORE_NAME);
    for (const { reference, record } of drawings) {
        for (const scope of scopes) {
            const raw = await store.getItem<unknown>(`${scope}:${reference.canvasId}:${reference.drawingId}`);
            guard.check();
            if (raw == null) continue;
            if (typeof raw !== "object" || Array.isArray(raw)) throw new Error("画板本地记录损坏，请先核对绘图");
            const cached = raw as { version?: unknown; draft?: unknown; removedGeneration?: unknown; committed?: { version?: unknown; engine?: unknown; revision?: unknown; snapshot?: unknown } };
            if (cached.version !== 3 || cached.draft != null || cached.removedGeneration) throw new Error("画板存在未保存的本地草稿或待处理操作，请先处理后重试");
            if (cached.committed) {
                const committed = cached.committed;
                if (committed.version !== 2 || committed.engine !== "excalidraw" || !Number.isSafeInteger(committed.revision) || Number(committed.revision) > record.revision || (committed.revision === record.revision && canonicalize(committed.snapshot) !== canonicalize(record.snapshot))) throw new Error("画板本地记录与团队版本不一致，请先核对绘图");
            }
        }
    }
}

async function assertTeamMember(session: TeamCanvasSession, guard: ExportGuard) {
    const member = await teamMemberMe(session.auth.session, guard.signal);
    guard.check();
    if (!member || !member.active || member.id !== session.auth.member.id || member.teamId !== session.auth.member.teamId || member.role !== session.auth.member.role) throw new Error("团队成员身份已变化，请重新打开画布");
}

function assertLive(session: TeamCanvasSession, access: TeamCanvasExportAccess, projects: CanvasProject[]) {
    access.assertTransactionIdle();
    const remote = projects.find((item) => item.id === session.canvasId);
    const local = useCanvasStore.getState().openProject(session.canvasId);
    if (!remote || !local || hasUnconfirmedCanvasEdits(session.canvasId)) throw new Error("当前画布有未保存内容或切换事务，请先处理后重试");
    const saved = normalizeTeamCanvasProject(remote, true);
    const normalized = normalizeTeamCanvasProject(local, true);
    const live = normalizeTeamCanvasProject({ ...local, ...access.readLive() }, true);
    if (!sameCanvasDocument(saved, normalized) || !(sameCanvasDocument(normalized, live) || teamCanvasLiveMatchesSaved(normalized, live, session.auth.member.role === "viewer"))) throw new Error("当前画布有未保存内容或已变化，请先处理后重试");
}

async function acquireDraftLocks(session: TeamCanvasSession, projects: CanvasProject[], guard: ExportGuard) {
    if (typeof navigator === "undefined" || !navigator.locks) throw new Error("当前浏览器不支持安全草稿锁，无法导出团队画布");
    const releases: (() => void)[] = [];
    try {
        for (const project of projects) {
            if (project.id === session.canvasId && session.auth.member.role !== "viewer") continue;
            guard.check();
            const key = `team-canvas-draft:${session.auth.member.teamId}:${session.auth.member.id}:${project.id}`;
            const release = await new Promise<() => void>((resolve, reject) => {
                void navigator.locks.request(key, { ifAvailable: true }, async (lock) => {
                    if (!lock) { reject(new Error("团队画布正在其他标签页编辑，请先关闭后重试")); return; }
                    await new Promise<void>((unlock) => resolve(unlock));
                }).catch(reject);
            });
            releases.push(release);
            guard.check();
        }
        return () => releases.reverse().forEach((release) => release());
    } catch (error) {
        releases.reverse().forEach((release) => release());
        throw error;
    }
}

async function assertNoDrafts(session: TeamCanvasSession, projects: CanvasProject[], access: TeamCanvasExportAccess, guard: ExportGuard, singleCanvasOnly: boolean) {
    guard.check();
    assertLive(session, access, projects);
    const scopes = [guard.scope];
    if (session.auth.member.role === "viewer") scopes.push(guard.scope.replace(/:viewer$/, ":editor"));
    const savedById = new Map(projects.map((project) => [project.id, project]));
    const legacy = localForageInstance(APP_STATE_STORE_NAME);
    for (const scope of scopes) {
        const storage = localForageStorageForScope(scope);
        const rawStore = await storage.getItem(CANVAS_STORE_KEY);
        guard.check();
        const localProjects = rawStore ? parseCanvasStorageDocument(rawStore).state.projects : [];
        if (!singleCanvasOnly) {
            for (const local of localProjects) {
                if (!savedById.has(local.id)) throw new Error("团队工作区存在尚未确认的本地画布，请先处理后重试");
            }
        }
        for (const project of projects) {
            const rawJournal = await storage.getItem(`canvas-document-journal:${project.id}`);
            guard.check();
            let base: CanvasProject | null = null;
            if (rawJournal) {
                let journal: { userScope?: unknown; canvasId?: unknown; confirmedSnapshot?: CanvasProject | null; inFlight?: unknown; pendingProjection?: unknown };
                try { journal = JSON.parse(rawJournal); } catch { throw new Error("团队画布提交记录损坏，请先处理后重试"); }
                if (!journal || journal.userScope !== scope || journal.canvasId !== project.id || journal.inFlight || journal.pendingProjection || (journal.confirmedSnapshot && journal.confirmedSnapshot.id !== project.id)) throw new Error("团队画布存在未决提交或冲突，请先处理后重试");
                base = journal.confirmedSnapshot || null;
            }
            if (scope === guard.scope) {
                const journal = await loadCanvasOperationJournal(project.id, scope);
                guard.check();
                if (journal.inFlight || journal.pendingProjection) throw new Error("团队画布存在未决提交或冲突，请先处理后重试");
                base ||= journal.confirmedSnapshot;
            }
            const local = localProjects.find((item) => item.id === project.id);
            if (local && !sameCanvasDocument(normalizeTeamCanvasProject(local, true), normalizeTeamCanvasProject(base || project, true))) throw new Error("团队画布存在未保存的本地草稿，请先处理后重试");
            if (scope === guard.scope) {
                const loaded = useCanvasStore.getState().openProject(project.id);
                if (loaded && hasUnconfirmedCanvasEdits(project.id)) throw new Error("团队画布存在未保存的本地草稿，请先处理后重试");
            }
        }
    }
    for (const project of projects) {
        const suffix = `${session.auth.member.teamId}:${session.auth.member.id}:${project.id}`;
        for (const prefix of ["team-canvas-draft", "team-generation-intent", "team-text-generation-intent"]) {
            if (await legacy.getItem(`${prefix}:${suffix}`) !== null) throw new Error("团队画布存在未处理的旧版草稿或事务，请先处理后重试");
            guard.check();
        }
    }
    assertLive(session, access, projects);
}

async function saveTeamArchive(name: string, blob: Blob, check: () => void): Promise<"saved" | "cancelled"> {
    if (!isWailsNativeShell()) {
        check();
        return saveOwnedOrBrowserBlob(name, blob);
    }
    if (blob.size > MAX_OWNED_ARTIFACT_BYTES) throw new Error("导出包太大，请减少所选内容后再导出");
    const save = window.go?.main?.DesktopApp?.SaveOwnedArtifact;
    if (!save) throw new Error("当前应用还不能把文件存到所选位置");
    const bytes = new Uint8Array(await blob.arrayBuffer());
    let binary = "";
    for (let offset = 0; offset < bytes.length; offset += 0x8000) binary += String.fromCharCode(...bytes.subarray(offset, offset + 0x8000));
    const data = btoa(binary);
    check();
    return await save(sanitizeDownloadFileName(name, "未命名导出"), data) ? "saved" : "cancelled";
}

export async function exportTeamCanvasArchive(session: TeamCanvasSession, access: TeamCanvasExportAccess, options: TeamCanvasExportOptions = {}): Promise<"saved" | "cancelled"> {
    if (options.scope !== undefined && options.scope !== "all" && options.scope !== "current") throw new Error("画布导出范围无效");
    const singleCanvasOnly = options.scope === "current";
    const guard = guardTeamSession(session, options.signal);
    let release: (() => void) | undefined;
    try {
        guard.check();
        access.assertTransactionIdle();
        options.onProgress?.({ phase: "loading" });
        const projects = await readSelectedProjects(session, singleCanvasOnly, guard.signal);
        guard.check();
        release = await acquireDraftLocks(session, projects, guard);
        await assertNoDrafts(session, projects, access, guard, singleCanvasOnly);
        const projectRefs = projects.map((project) => {
            const keys = new Set<string>();
            const assets = new Set<string>();
            const allowed = new WeakSet<object>();
            const drawings = collectProjectDrawings(project, allowed);
            collectReferences(project, keys, assets, allowed);
            return { project, keys, assets, drawings };
        });
        const drawingRefs = projectRefs.flatMap((item) => item.drawings);
        const drawings: DrawingSource[] = [];
        if (drawingRefs.length) {
            if (drawingRefs.some((reference) => reference.canvasId !== session.canvasId)) throw new Error("其他画布的绘图状态无法确认，请打开该画布后单独导出");
            const drawingCanvases = [...new Set(drawingRefs.map((reference) => reference.canvasId))];
            const checkSession = guard.check;
            guard.check = () => { checkSession(); drawingCanvases.forEach((canvasId) => requireDrawingIdle(session, access, canvasId)); };
            guard.check();
            await assertTeamMember(session, guard);
            for (const reference of drawingRefs) drawings.push({ reference, record: await readTeamDrawing(session, reference, guard) });
            await assertDrawingCachesClean(session, drawings, guard);
            guard.check();
        }
        const assetIds = new Set(projectRefs.flatMap((item) => [...item.assets]));
        const assets = new Map<string, TeamAsset>();
        const assetKeys = new Map<string, Set<string>>();
        for (const id of assetIds) {
            const item = await readTeamExportAsset(session, id, guard.signal);
            guard.check();
            if (!item || item.id !== id || typeof item.teamRevision !== "string" || !/^[a-f0-9]{64}$/.test(item.teamRevision)) throw new Error("团队素材回执无效，导出已停止");
            assertSafeDocument(item, session.auth.session);
            const keys = new Set<string>();
            collectReferences(item, keys, assetIds);
            if (["image", "video", "audio", "model"].includes(item.kind)) {
                const data = item.data as Record<string, unknown> | undefined;
                const source = data?.dataUrl || data?.url || data?.content;
                if (!keys.size && !(typeof source === "string" && source.startsWith("data:"))) throw new Error("团队素材文件尚未保存，导出已停止");
            }
            assets.set(id, item);
            assetKeys.set(id, keys);
        }
        const drawingKeys = drawings.flatMap(({ record }) => [drawingResourceId(record.previewResourceId), drawingResourceId(record.render?.resourceId)].filter(Boolean).map((id) => `resource:${id}`));
        const keys = new Set([...projectRefs.flatMap((item) => [...item.keys]), ...[...assetKeys.values()].flatMap((items) => [...items]), ...drawingKeys]);
        const media = new Map<string, Media>();
        let completed = 0;
        for (const key of keys) {
            options.onProgress?.({ phase: "media", completed, total: keys.size });
            const id = key.slice("resource:".length);
            const resource = await lookupTeamResource(session, id, { signal: guard.signal });
            guard.check();
            assertSafeDocument(resource, session.auth.session);
            if (resource.id !== id || resource.status !== "ready" || resource.size <= 0 || resource.size > ARCHIVE_MAX_ENTRY_BYTES) throw new Error("团队素材尚未就绪，导出已停止");
            const blob = await readTeamResource(session, id, { signal: guard.signal });
            guard.check();
            if (!(blob instanceof Blob) || blob.size !== resource.size) throw new Error("团队素材读取不完整，导出已停止");
            media.set(key, { blob, mimeType: resource.mimeType || blob.type || "application/octet-stream" });
            completed++;
        }
        const files: { name: string; data: BlobPart }[] = [];
        const refs = (owner: string, prefix: string, selected: Set<string>): CanvasExportAsset[] => [...selected].map((key) => {
            const item = media.get(key)!;
            const path = `${prefix}/id-${encodeURIComponent(owner)}/files/${encodeURIComponent(key)}.${archiveFileExtension(item.mimeType, "bin")}`;
            files.push({ name: path, data: item.blob });
            return { storageKey: key, path, mimeType: item.mimeType, bytes: item.blob.size };
        });
        const drawingById = new Map(drawings.map((item) => [JSON.stringify([item.reference.canvasId, item.reference.drawingId]), item.record]));
        const exportProjects = projectRefs.map((item) => {
            const drawingDocuments = item.drawings.map((reference): CanvasDrawingExport => {
                const record = drawingById.get(JSON.stringify([reference.canvasId, reference.drawingId]))!;
                const base = `projects/id-${encodeURIComponent(reference.canvasId)}/drawings/id-${encodeURIComponent(reference.drawingId)}`;
                const previewId = drawingResourceId(record.previewResourceId);
                const preview = previewId ? media.get(`resource:${previewId}`) : undefined;
                if (previewId && (!preview || preview.mimeType !== "image/png")) throw new Error("画板预览格式无法恢复，导出已停止");
                const previewPath = preview ? `${base}.png` : undefined;
                if (preview && previewPath) files.push({ name: previewPath, data: preview.blob });
                const renderId = drawingResourceId(record.render?.resourceId);
                const render = renderId ? media.get(`resource:${renderId}`) : undefined;
                if (renderId && (!render || render.mimeType !== record.render?.mimeType)) throw new Error("画板渲染格式不一致，导出已停止");
                const renderPath = render ? `${base}.generation.png` : undefined;
                if (render && renderPath) files.push({ name: renderPath, data: render.blob });
                const document: CanvasDrawingExport = {
                    version: 2, engine: "excalidraw", drawingId: reference.drawingId, snapshot: record.snapshot,
                    revision: record.revision, updatedAt: record.updatedAt, shapeCount: record.shapeCount, pageCount: record.pageCount,
                    ...(previewPath ? { previewPath } : {}),
                    ...(render && renderPath && record.render ? { generationRender: { path: renderPath, pageId: record.render.pageId!, width: record.render.width!, height: record.render.height!, mimeType: record.render.mimeType!, background: "white" as const } } : {}),
                };
                files.push({ name: `${base}.json`, data: JSON.stringify(document) });
                return document;
            });
            return { project: item.project, files: refs(item.project.id, "projects", item.keys), ...(drawingDocuments.length ? { drawingDocuments } : {}) };
        });
        const exportAssets: AssetItem[] = [...assets].map(([id, document]) => ({ document, files: refs(id, "team-assets", assetKeys.get(id)!) }));
        const manifest: CanvasExportFile = { app: "infinite-canvas", version: 4, exportedAt: new Date().toISOString(), projects: exportProjects };
        const manifestBlob = new Blob([JSON.stringify(manifest, null, 2)], { type: "application/json" });
        files.push({ name: "projects.json", data: manifestBlob });
        if (exportAssets.length) files.push({ name: "team-assets.json", data: JSON.stringify({ version: 1, assets: exportAssets }, null, 2) });
        if (files.length > ARCHIVE_MAX_FILES || files.reduce((sum, file) => sum + new Blob([file.data]).size, 0) > ARCHIVE_MAX_TOTAL_BYTES) throw new Error("团队画布备份超过导入限制");
        preflightCanvasArchive(manifest, new Map(files.map((file) => [file.name, new Blob([file.data])])));
        options.onProgress?.({ phase: "packing" });
        const zip = await createZip(files);
        guard.check();
        for (const [id, item] of assets) {
            const latest = await readTeamExportAsset(session, id, guard.signal);
            guard.check();
            if (!latest || latest.id !== id || latest.teamRevision !== item.teamRevision || canonicalize(latest) !== canonicalize(item)) throw new Error("团队素材已变化，请重新导出");
        }
        await assertNoDrafts(session, projects, access, guard, singleCanvasOnly);
        const latest = await readSelectedProjects(session, singleCanvasOnly, guard.signal);
        guard.check();
        const first = new Map(projects.map((item) => [item.id, canonicalize(item)]));
        if (latest.length !== projects.length || latest.some((item) => first.get(item.id) !== canonicalize(item))) throw new Error("团队画布已变化，请重新导出");
        if (drawings.length) {
            for (const drawing of drawings) {
                guard.check();
                const current = await readTeamDrawing(session, drawing.reference, guard);
                if (canonicalize(current) !== canonicalize(drawing.record)) throw new Error("团队画板已变化，请重新导出");
            }
            await assertDrawingCachesClean(session, drawings, guard);
            guard.check();
            await assertTeamMember(session, guard);
        }
        assertLive(session, access, projects);
        guard.check();
        options.onProgress?.({ phase: "saving" });
        const checkBeforeSave = () => { guard.check(); assertLive(session, access, projects); };
        checkBeforeSave();
        return await (options.saveNewFile ?? saveTeamArchive)(`团队画布-${new Date().toISOString().replace(/[:.]/g, "-")}.zip`, zip, checkBeforeSave);
    } finally {
        release?.();
        guard.close();
    }
}
