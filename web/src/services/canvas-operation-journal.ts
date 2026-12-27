import { nanoid } from "nanoid";
import type { CanvasDocumentDelta } from "@/services/canvas-document-delta";

import { sameCanvasDocument } from "@/lib/canvas/canvas-content";
import { localForageStorageForScope } from "@/lib/localforage-storage";
import { getActiveUserScope } from "@/lib/user-scope";
import { recordCanvasDocumentBase, type CanvasProject } from "@/stores/canvas/use-canvas-store";
import { CanvasBackendSubmitPausedError, pauseCanvasBackendSubmit } from "@/services/canvas-revision-conflict";

const JOURNAL_PREFIX = "canvas-document-journal";

export type CanvasCommitPayload = {
    canvasId: string;
    expectedRevision: number;
    document: CanvasProject;
    delta?: CanvasDocumentDelta;
};

export type CanvasInFlightCommit = {
    operationId: string;
    expectedRevision: number;
    payload: CanvasCommitPayload;
};

/**
 * 服务端已确认、本地编辑器投影尚未落盘时的恢复状态。
 * confirmedSnapshot 是服务端已提交真相；base 是投影前的旧确认基线。
 */
export type CanvasPendingProjection = {
    identity: string;
    revision: number;
    base: CanvasProject;
    remote: CanvasProject;
};

export type CanvasOperationJournal = {
    userScope: string;
    canvasId: string;
    confirmedRevision: number;
    confirmedSnapshot: CanvasProject | null;
    inFlight: CanvasInFlightCommit | null;
    pendingProjection: CanvasPendingProjection | null;
};

export class CanvasJournalError extends Error {
    override cause?: unknown;

    constructor(message: string, options?: { cause?: unknown }) {
        super(message);
        this.name = "CanvasJournalError";
        this.cause = options?.cause;
    }
}

type JournalRead = { raw: string | null; journal: CanvasOperationJournal; foreignFlight?: boolean };
const memory = new Map<string, JournalRead>();
const journalLocks = new Map<string, Promise<void>>();

type JournalStorageDelay = {
    beforeGet?: () => Promise<void>;
    beforeSet?: () => Promise<void>;
};

let journalStorageDelay: JournalStorageDelay | null = null;

export function setCanvasJournalStorageDelay(delay: JournalStorageDelay | null) {
    journalStorageDelay = delay;
}

function journalName(canvasId: string) {
    return `${JOURNAL_PREFIX}:${canvasId}`;
}

function cacheKey(scope: string, canvasId: string) {
    return `${scope}\0${canvasId}`;
}

function emptyJournal(scope: string, canvasId: string): CanvasOperationJournal {
    return { userScope: scope, canvasId, confirmedRevision: 0, confirmedSnapshot: null, inFlight: null, pendingProjection: null };
}

function cloneJournal(journal: CanvasOperationJournal): CanvasOperationJournal {
    return structuredClone(journal);
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
    return Boolean(value) && typeof value === "object" && !Array.isArray(value);
}

function asNonNegativeInteger(value: unknown, label: string): number {
    if (typeof value !== "number" || !Number.isInteger(value) || value < 0) {
        throw new CanvasJournalError(`画布提交日记 ${label} 无效`);
    }
    return value;
}

function parseConfirmedSnapshot(value: unknown, canvasId: string): CanvasProject | null {
    if (value == null) return null;
    if (!isPlainObject(value) || typeof value.id !== "string" || value.id !== canvasId) {
        throw new CanvasJournalError("画布提交日记快照无效");
    }
    return value as unknown as CanvasProject;
}

function parseInFlight(value: unknown, canvasId: string): CanvasInFlightCommit | null {
    if (value == null) return null;
    if (!isPlainObject(value)) throw new CanvasJournalError("画布提交日记在途操作无效");
    const operationId = value.operationId;
    if (typeof operationId !== "string" || !operationId) {
        throw new CanvasJournalError("画布提交日记 operationId 无效");
    }
    const expectedRevision = asNonNegativeInteger(value.expectedRevision, "expectedRevision");
    if (!isPlainObject(value.payload)) throw new CanvasJournalError("画布提交日记 payload 无效");
    const payload = value.payload;
    if (payload.canvasId !== canvasId) throw new CanvasJournalError("画布提交日记 payload 作用域不匹配");
    const payloadExpected = asNonNegativeInteger(payload.expectedRevision, "payload.expectedRevision");
    if (payloadExpected !== expectedRevision) {
        throw new CanvasJournalError("画布提交日记 payload revision 不一致");
    }
    if (!isPlainObject(payload.document)) throw new CanvasJournalError("画布提交日记 payload 文档无效");
    if (payload.delta !== undefined && (!isPlainObject(payload.delta) || !Object.keys(payload.delta).length ||
        payload.document.id !== canvasId || expectedRevision < 1)) throw new CanvasJournalError("画布增量提交日记无效");
    return {
        operationId,
        expectedRevision,
        payload: {
            canvasId,
            expectedRevision: payloadExpected,
            document: payload.document as unknown as CanvasProject,
            ...(payload.delta ? { delta: payload.delta as CanvasDocumentDelta } : {}),
        },
    };
}

function parsePendingProjection(value: unknown, canvasId: string): CanvasPendingProjection | null {
    if (value == null) return null;
    if (!isPlainObject(value)) throw new CanvasJournalError("画布投影恢复状态无效");
    if (typeof value.identity !== "string" || !value.identity) {
        throw new CanvasJournalError("画布投影 identity 无效");
    }
    const revision = asNonNegativeInteger(value.revision, "pendingProjection.revision");
    const base = parseConfirmedSnapshot(value.base, canvasId);
    const remote = parseConfirmedSnapshot(value.remote, canvasId);
    if (!base || !remote) throw new CanvasJournalError("画布投影恢复快照无效");
    return { identity: value.identity, revision, base, remote };
}

function parseCanvasOperationJournal(raw: unknown, scope: string, canvasId: string): CanvasOperationJournal {
    if (!isPlainObject(raw)) throw new CanvasJournalError("画布提交日记损坏");
    if (raw.userScope !== scope || raw.canvasId !== canvasId) {
        throw new CanvasJournalError("画布提交日记作用域不匹配");
    }
    return {
        userScope: scope,
        canvasId,
        confirmedRevision: asNonNegativeInteger(raw.confirmedRevision, "confirmedRevision"),
        confirmedSnapshot: parseConfirmedSnapshot(raw.confirmedSnapshot, canvasId),
        inFlight: parseInFlight(raw.inFlight, canvasId),
        pendingProjection: parsePendingProjection(raw.pendingProjection, canvasId),
    };
}

function withJournal<T>(scope: string, canvasId: string, fn: () => Promise<T>): Promise<T> {
    const key = cacheKey(scope, canvasId);
    const locked = () => typeof window !== "undefined" && window.navigator?.locks
        ? window.navigator.locks.request(`infinite-canvas:journal:${key}`, fn) : fn();
    const run = (journalLocks.get(key) ?? Promise.resolve()).then(locked, locked);
    const tail = run.then(() => undefined, () => undefined);
    journalLocks.set(key, tail);
    void tail.then(() => { if (journalLocks.get(key) === tail) journalLocks.delete(key); });
    return run;
}

async function readJournalUnlocked(canvasId: string, scope: string): Promise<JournalRead> {
    const key = cacheKey(scope, canvasId);
    const cached = memory.get(key);
    await journalStorageDelay?.beforeGet?.();
    let raw: string | null = null;
    try {
        raw = await localForageStorageForScope(scope).getItem(journalName(canvasId));
    } catch (error) {
        throw new CanvasJournalError("画布提交日记读取失败", { cause: error });
    }
    // Outside a browser localForage is a no-op and the journal is process-local.
    if (cached && (cached.raw === raw || (typeof window === "undefined" && raw === null))) return cached;
    if (raw == null || raw === "") return { raw, journal: emptyJournal(scope, canvasId) };
    let parsed: unknown;
    try {
        parsed = JSON.parse(raw);
    } catch (error) {
        throw new CanvasJournalError("画布提交日记无法解析", { cause: error });
    }
    const journal = parseCanvasOperationJournal(parsed, scope, canvasId);
    // A passive read (for example export) must not grant an already active
    // editor ownership of a submission it saw appear in a different tab.
    const foreignFlight = Boolean(cached && journal.inFlight &&
        (cached.foreignFlight || journal.inFlight.operationId !== cached.journal.inFlight?.operationId));
    return { raw, journal, foreignFlight };
}

function observe(read: JournalRead) {
    const { journal } = read;
    const key = cacheKey(journal.userScope, journal.canvasId);
    if (memory.get(key) !== read) {
        memory.set(key, read);
        if (journal.confirmedSnapshot) recordCanvasDocumentBase(journal.confirmedSnapshot, journal.userScope);
    }
    return cloneJournal(journal);
}

function changedElsewhere(canvasId: string, scope: string): never {
    const message = "其他窗口正在保存或已经更新这张画布。当前内容未提交，请检查本地草稿和最新版本。";
    pauseCanvasBackendSubmit(canvasId, scope, message);
    throw new CanvasBackendSubmitPausedError(message);
}

async function writeJournalUnlocked(current: JournalRead, next: CanvasOperationJournal | null) {
    const { userScope: scope, canvasId } = current.journal;
    const validated = next && parseCanvasOperationJournal(next, scope, canvasId);
    if (validated && validated.confirmedRevision < current.journal.confirmedRevision) changedElsewhere(canvasId, scope);
    if (validated?.confirmedSnapshot && validated.confirmedSnapshot.revision !== validated.confirmedRevision) {
        validated.confirmedSnapshot = { ...validated.confirmedSnapshot, revision: validated.confirmedRevision };
    }
    const serialized = validated && JSON.stringify(validated);
    await journalStorageDelay?.beforeSet?.();
    const storage = localForageStorageForScope(scope);
    const name = journalName(canvasId);
    const committed = await storage.compareAndWrite?.(name, current.raw, new Map([[name, serialized]]));
    if (committed === false) return;
    if (committed === undefined) {
        const observed = await storage.getItem(name);
        if (observed !== current.raw && !(typeof window === "undefined" && observed === null)) return;
        if (serialized === null) await storage.removeItem(name);
        else await storage.setItem(name, serialized);
    }
    if (serialized === null) {
        memory.delete(cacheKey(scope, canvasId));
        return emptyJournal(scope, canvasId);
    }
    const journal = parseCanvasOperationJournal(JSON.parse(serialized), scope, canvasId);
    return observe({ raw: serialized, journal, foreignFlight: Boolean(journal.inFlight && current.foreignFlight) });
}

export function peekCanvasOperationJournal(canvasId: string, scope = getActiveUserScope()) {
    const cached = memory.get(cacheKey(scope, canvasId));
    return cached ? cloneJournal(cached.journal) : undefined;
}

export async function loadCanvasOperationJournal(canvasId: string, scope = getActiveUserScope(), options: { forSubmission?: boolean } = {}) {
    return withJournal(scope, canvasId, async () => {
        const seen = memory.get(cacheKey(scope, canvasId));
        const current = await readJournalUnlocked(canvasId, scope);
        // A freshly opened page can recover an uncertain operation. An editor
        // already based on a different receipt must not send another tab's op.
        if (options.forSubmission && seen && (current.foreignFlight || current.journal.confirmedRevision !== seen.journal.confirmedRevision ||
            current.journal.inFlight?.operationId !== seen.journal.inFlight?.operationId)) changedElsewhere(canvasId, scope);
        return observe(current);
    });
}

export async function saveCanvasOperationJournal(journal: CanvasOperationJournal) {
    const scope = journal.userScope || getActiveUserScope();
    return updateCanvasOperationJournal(journal.canvasId, scope, () => journal);
}

export async function updateCanvasOperationJournal(
    canvasId: string,
    scope: string,
    updater: (current: CanvasOperationJournal) => CanvasOperationJournal | void | Promise<CanvasOperationJournal | void>,
) {
    return withJournal(scope, canvasId, async () => {
        const seen = memory.get(cacheKey(scope, canvasId));
        const current = await readJournalUnlocked(canvasId, scope);
        if (current.foreignFlight || (seen && seen.raw !== current.raw)) changedElsewhere(canvasId, scope);
        const next = await updater(cloneJournal(current.journal));
        if (next == null) return observe(current);
        const flight = next.inFlight;
        if (flight && !current.journal.inFlight && current.journal.confirmedRevision &&
            (flight.expectedRevision !== current.journal.confirmedRevision || flight.payload.document.revision !== flight.expectedRevision)) {
            changedElsewhere(canvasId, scope);
        }
        return await writeJournalUnlocked(current, next) ?? changedElsewhere(canvasId, scope);
    });
}

// Unlike a new user submission, acknowledgment and projection cleanup are
// identity-checked. They can merge a concurrently persisted receipt safely.
function updateReceipt(canvasId: string, scope: string, merge: (current: CanvasOperationJournal) => CanvasOperationJournal | void) {
    return withJournal(scope, canvasId, async () => {
        for (let attempt = 0; attempt < 4; attempt++) {
            const current = await readJournalUnlocked(canvasId, scope);
            if (!current.raw && memory.get(cacheKey(scope, canvasId))?.raw) changedElsewhere(canvasId, scope);
            const next = merge(current.journal);
            if (!next) return observe(current);
            const committed = await writeJournalUnlocked(current, next);
            if (committed) return committed;
        }
        return changedElsewhere(canvasId, scope);
    });
}

export async function recordConfirmedCanvasCommit(
    project: CanvasProject,
    scope = getActiveUserScope(),
    options: { ackOperationId?: string; unflushedProjection?: boolean } = {},
) {
    return updateReceipt(project.id, scope, (current) => {
        const incomingRevision = typeof project.revision === "number" && Number.isInteger(project.revision) && project.revision >= 0
            ? project.revision
            : current.confirmedRevision;
        const ackMatches = Boolean(options.ackOperationId && current.inFlight?.operationId === options.ackOperationId);
        if (incomingRevision < current.confirmedRevision) {
            if (ackMatches && current.inFlight) return { ...current, inFlight: null };
            return;
        }
        if (
            incomingRevision === current.confirmedRevision
            && current.confirmedSnapshot
            && sameCanvasDocument(current.confirmedSnapshot, project)
        ) {
            if (ackMatches && current.inFlight) return { ...current, inFlight: null };
            return;
        }
        const confirmedSnapshot = structuredClone(project);
        confirmedSnapshot.revision = incomingRevision;
        const recoveryBase = current.pendingProjection?.base ?? current.confirmedSnapshot;
        const pendingProjection = options.unflushedProjection && recoveryBase
            ? {
                identity: newCanvasProjectionIdentity(),
                revision: incomingRevision,
                base: structuredClone(recoveryBase),
                remote: structuredClone(confirmedSnapshot),
            }
            : current.pendingProjection;
        return {
            ...current,
            confirmedRevision: incomingRevision,
            confirmedSnapshot,
            inFlight: ackMatches ? null : current.inFlight,
            pendingProjection,
        };
    });
}

export async function clearCanvasPendingProjection(canvasId: string, scope: string, identity: string) {
    return updateReceipt(canvasId, scope, (current) => {
        if (current.pendingProjection?.identity !== identity) return;
        return { ...current, pendingProjection: null };
    });
}

export function newCanvasProjectionIdentity() {
    return `canvas-projection-${nanoid()}`;
}

export async function abandonCanvasInFlight(canvasId: string, scope = getActiveUserScope()) {
    await updateCanvasOperationJournal(canvasId, scope, (current) => {
        if (!current.inFlight) return;
        return { ...current, inFlight: null };
    });
}

export async function clearCanvasOperationJournal(canvasId: string, scope = getActiveUserScope()) {
    return withJournal(scope, canvasId, async () => {
        const current = await readJournalUnlocked(canvasId, scope);
        const seen = memory.get(cacheKey(scope, canvasId));
        if (current.foreignFlight || (seen && seen.raw !== current.raw) || !await writeJournalUnlocked(current, null)) changedElsewhere(canvasId, scope);
    });
}

export function newCanvasCommitOperationId() {
    return `canvas-commit-${nanoid()}`;
}

export function resetCanvasOperationJournalMemory() {
    memory.clear();
    journalLocks.clear();
    journalStorageDelay = null;
}
