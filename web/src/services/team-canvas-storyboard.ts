import { createClientId } from "@/lib/client-id";
import { APP_STATE_STORE_NAME, localForageInstance } from "@/lib/localforage-storage";
import { ApiError, http } from "@/services/api/request";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";

export type TeamStoryboardQuote = {
    canvasId: string;
    nodeId: string;
    canvasRevision: number;
    contextHash: string;
    rowsHash: string;
    configRevision: number;
    pricing: { modelKey: string; kind: "text"; rateRevision: number; points: number; maxOutputTokens: number };
    confirmation: string;
};

type TeamStoryboardRequest = {
    operationId: string;
    canvasId: string;
    nodeId: string;
    modelKey: string;
    canvasRevision: number;
    contextHash: string;
    rowsHash: string;
    configRevision: number;
    rateRevision: number;
    maxOutputTokens: number;
    confirmedPoints: number;
    confirmation: string;
    confirmed: true;
};

export type TeamStoryboardReceipt = {
    operationId: string;
    canvasId: string;
    nodeId: string;
    taskId: string;
    points: number;
    status: "reserved" | "settled" | "refunded";
    appliedRevision: number;
};

export type TeamStoryboardStatus = {
    receipt: TeamStoryboardReceipt;
    taskStatus: "queued" | "running" | "succeeded" | "failed" | "cancelled";
    progress: number;
    recoveryState: "ready" | "sending" | "not_sent" | "unknown" | "received";
    resultAvailable: boolean;
    resultText?: string;
};

type TeamStoryboardJournal = { request: TeamStoryboardRequest };
export type TeamStoryboardTarget = { nodeId: string; revision: number; modelKey: string; maxOutputTokens: number };
export type TeamStoryboardControls = {
    signal: AbortSignal;
    prepare(): Promise<TeamStoryboardTarget>;
    unchanged(): boolean;
    confirm(quote: TeamStoryboardQuote): Promise<boolean>;
    prepareApply(receipt: TeamStoryboardReceipt): Promise<{ revision: number; unchanged(): boolean }>;
    sync(receipt: TeamStoryboardReceipt, unchanged: () => boolean): Promise<boolean>;
    onProgress?(status: TeamStoryboardStatus): void;
};

export type TeamStoryboardPorts = {
    read(key: string): Promise<unknown>;
    write(key: string, value: TeamStoryboardJournal): Promise<unknown>;
    remove(key: string): Promise<void>;
    quote(session: TeamCanvasSession, target: TeamStoryboardTarget, signal: AbortSignal): Promise<TeamStoryboardQuote>;
    submit(session: TeamCanvasSession, request: TeamStoryboardRequest, signal: AbortSignal): Promise<{ receipt: TeamStoryboardReceipt; replayed: boolean }>;
    status(session: TeamCanvasSession, operationId: string, signal: AbortSignal): Promise<TeamStoryboardStatus>;
    apply(session: TeamCanvasSession, operationId: string, revision: number, signal: AbortSignal): Promise<{ receipt: TeamStoryboardReceipt; replayed: boolean }>;
    check(session: TeamCanvasSession): void;
    lock<T>(key: string, action: () => Promise<T>): Promise<T>;
    wait(signal: AbortSignal): Promise<void>;
    createId(): string;
};

const store = localForageInstance(APP_STATE_STORE_NAME);
const headers = (session: TeamCanvasSession) => ({ Authorization: `Bearer ${session.auth.session}` });
const ports: TeamStoryboardPorts = {
    read: (key) => store.getItem(key),
    write: (key, value) => store.setItem(key, value),
    remove: (key) => store.removeItem(key),
    quote: (session, target, signal) => http.post("/team/storyboard-generation/quote", { canvasId: session.canvasId, nodeId: target.nodeId, modelKey: target.modelKey, maxOutputTokens: target.maxOutputTokens }, { headers: headers(session), signal }),
    submit: (session, request, signal) => http.post("/team/storyboard-generation/submit", request, { headers: headers(session), signal }),
    status: (session, operationId, signal) => http.get(`/team/storyboard-generation/by-operation/${encodeURIComponent(operationId)}`, { headers: headers(session), signal }),
    apply: (session, operationId, revision, signal) => http.post(`/team/storyboard-generation/by-operation/${encodeURIComponent(operationId)}/apply`, { canvasRevision: revision }, { headers: headers(session), signal }),
    check: requireCurrentTeamCanvasSession,
    lock: async (key, action) => {
        if (!globalThis.navigator?.locks) throw new Error("当前浏览器无法安全协调分镜操作");
        return navigator.locks.request(key, { ifAvailable: true }, async (lock) => {
            if (!lock) throw new Error("其他页面正在核对分镜，请稍后重试");
            return action();
        });
    },
    wait: (signal) => new Promise((resolve, reject) => {
        if (signal.aborted) { reject(new DOMException("Aborted", "AbortError")); return; }
        const timer = globalThis.setTimeout(() => { signal.removeEventListener("abort", abort); resolve(); }, 1000);
        const abort = () => { globalThis.clearTimeout(timer); reject(new DOMException("Aborted", "AbortError")); };
        signal.addEventListener("abort", abort, { once: true });
    }),
    createId: createClientId,
};

const integer = (value: unknown, minimum: number) => typeof value === "number" && Number.isSafeInteger(value) && value >= minimum;
const digest = (value: unknown) => typeof value === "string" && /^[a-f0-9]{64}$/u.test(value);
const keyFor = (session: TeamCanvasSession) => `team-storyboard-intent:${JSON.stringify([session.auth.member.teamId, session.auth.member.id, session.canvasId])}`;

function validRequest(value: unknown, session: TeamCanvasSession): value is TeamStoryboardRequest {
    if (!value || typeof value !== "object") return false;
    const request = value as TeamStoryboardRequest;
    return request.canvasId === session.canvasId && typeof request.nodeId === "string" && Boolean(request.nodeId.trim()) && typeof request.modelKey === "string" && Boolean(request.modelKey.trim()) && typeof request.operationId === "string" && Boolean(request.operationId.trim()) && request.operationId.length <= 128 && !/[\u0000-\u001f\u007f]/u.test(request.operationId) && integer(request.canvasRevision, 1) && integer(request.configRevision, 0) && integer(request.rateRevision, 0) && integer(request.maxOutputTokens, 1) && request.maxOutputTokens <= 1_000_000 && integer(request.confirmedPoints, 0) && digest(request.contextHash) && digest(request.rowsHash) && digest(request.confirmation) && request.confirmed === true;
}

function validateQuote(quote: TeamStoryboardQuote, session: TeamCanvasSession, target: TeamStoryboardTarget) {
    if (!quote || quote.canvasId !== session.canvasId || quote.nodeId !== target.nodeId || quote.canvasRevision !== target.revision || !integer(quote.configRevision, 0) || !digest(quote.contextHash) || !digest(quote.rowsHash) || !digest(quote.confirmation) || quote.pricing?.kind !== "text" || quote.pricing.modelKey !== target.modelKey || quote.pricing.maxOutputTokens !== target.maxOutputTokens || !integer(quote.pricing.rateRevision, 0) || !integer(quote.pricing.points, 0)) throw new Error("团队分镜报价与已保存画布不一致，请重新报价");
}

function validateReceipt(receipt: TeamStoryboardReceipt, request: TeamStoryboardRequest) {
    if (!receipt || receipt.operationId !== request.operationId || receipt.canvasId !== request.canvasId || receipt.nodeId !== request.nodeId || typeof receipt.taskId !== "string" || !receipt.taskId || receipt.points !== request.confirmedPoints || !["reserved", "settled", "refunded"].includes(receipt.status) || !integer(receipt.appliedRevision, 0)) throw new Error("分镜回执不一致，请继续核对原操作");
}

export class TeamStoryboardPendingError extends Error {
    constructor(message = "分镜操作尚未确认，请继续核对原操作，暂勿重新生成", cause?: unknown) { super(message, { cause }); this.name = "TeamStoryboardPendingError"; }
}

export class TeamStoryboardResultError extends Error {
    constructor(readonly resultText: string, cause: unknown) { super("原分镜结果已保留，画布变化或结果格式不符，请核对后处理", { cause }); this.name = "TeamStoryboardResultError"; }
}

export function createTeamStoryboardCoordinator(deps: TeamStoryboardPorts = ports) {
    const guard = (session: TeamCanvasSession, signal: AbortSignal) => {
        signal.throwIfAborted();
        deps.check(session);
        if (!session.auth.member.active || !["admin", "editor"].includes(session.auth.member.role)) throw new Error("当前成员没有分镜生成权限");
    };
    const read = async (session: TeamCanvasSession, signal: AbortSignal) => {
        guard(session, signal);
        const journal = await deps.read(keyFor(session)) as TeamStoryboardJournal | null;
        guard(session, signal);
        if (journal == null) return undefined;
        if (!validRequest(journal.request, session)) throw new TeamStoryboardPendingError("原分镜操作记录无效，请先核对原操作");
        return journal;
    };
    const remove = async (session: TeamCanvasSession, journal: TeamStoryboardJournal, signal: AbortSignal) => {
        const current = await read(session, signal);
        if (JSON.stringify(current) !== JSON.stringify(journal)) throw new TeamStoryboardPendingError("原分镜操作记录已变化，请先核对");
        await deps.remove(keyFor(session));
        guard(session, signal);
    };
    const recover = async (session: TeamCanvasSession, journal: TeamStoryboardJournal, controls: TeamStoryboardControls) => {
        const { signal } = controls;
        let status: TeamStoryboardStatus;
        const deadline = Date.now() + 90_000;
        for (;;) {
            guard(session, signal);
            try { status = await deps.status(session, journal.request.operationId, signal); }
            catch (error) { throw new TeamStoryboardPendingError(undefined, error); }
            guard(session, signal);
            validateReceipt(status.receipt, journal.request);
            if (!["queued", "running", "succeeded", "failed", "cancelled"].includes(status.taskStatus) || !["ready", "sending", "not_sent", "unknown", "received"].includes(status.recoveryState) || typeof status.resultAvailable !== "boolean") throw new TeamStoryboardPendingError("原分镜任务状态无效，请继续核对");
            controls.onProgress?.(status);
            if (status.receipt.appliedRevision > 0 || !["queued", "running"].includes(status.taskStatus)) break;
            if (Date.now() >= deadline) throw new TeamStoryboardPendingError();
            await deps.wait(signal);
        }
        if (status.receipt.status === "refunded" && !status.resultAvailable && status.receipt.appliedRevision === 0) {
            await remove(session, journal, signal);
            return { state: "refunded" as const, receipt: status.receipt };
        }
        let receipt = status.receipt;
        if (!receipt.appliedRevision && (!status.resultAvailable || typeof status.resultText !== "string" || !status.resultText.trim())) throw new TeamStoryboardPendingError();
        const applyGuard = await controls.prepareApply(receipt);
        guard(session, signal);
        if (!integer(applyGuard.revision, 1) || !applyGuard.unchanged()) throw new TeamStoryboardPendingError("画布仍有未确认的修改，请先保存再核对结果");
        if (!receipt.appliedRevision) {
            let result: { receipt: TeamStoryboardReceipt; replayed: boolean };
            try { result = await deps.apply(session, journal.request.operationId, applyGuard.revision, signal); }
            catch (error) { guard(session, signal); throw new TeamStoryboardResultError(status.resultText || "", error); }
            guard(session, signal);
            validateReceipt(result.receipt, journal.request);
            if (typeof result.replayed !== "boolean" || result.receipt.appliedRevision <= 0) throw new TeamStoryboardPendingError("分镜应用回执无效，请继续核对");
            receipt = result.receipt;
        }
        if (!applyGuard.unchanged()) throw new TeamStoryboardPendingError("画布在同步期间发生变化，原结果已保存，请先核对草稿");
        const synced = await controls.sync(receipt, applyGuard.unchanged);
        guard(session, signal);
        if (!synced) throw new TeamStoryboardPendingError("画布在同步期间发生变化，原结果已保存，请先核对草稿");
        await remove(session, journal, signal);
        return { state: "applied" as const, receipt };
    };
    return {
        restore(session: TeamCanvasSession, controls: TeamStoryboardControls) {
            return deps.lock(keyFor(session), async () => {
                const pending = await read(session, controls.signal);
                return pending ? recover(session, pending, controls) : { state: "none" as const };
            });
        },
        generate(session: TeamCanvasSession, controls: TeamStoryboardControls) {
            return deps.lock(keyFor(session), async () => {
                const { signal } = controls;
                guard(session, signal);
                const pending = await read(session, signal);
                if (pending) return { ...await recover(session, pending, controls), recovered: true };
                const target = await controls.prepare();
                guard(session, signal);
                if (!target.nodeId || !target.modelKey || !integer(target.revision, 1) || !integer(target.maxOutputTokens, 1) || target.maxOutputTokens > 1_000_000) throw new Error("分镜目标无效，请先保存画布");
                const quote = await deps.quote(session, target, signal);
                guard(session, signal);
                validateQuote(quote, session, target);
                if (!await controls.confirm(quote)) return { state: "cancelled" as const, recovered: false };
                guard(session, signal);
                if (!controls.unchanged() || await read(session, signal)) throw new Error("画布或原操作已变化，请重新报价");
                const request: TeamStoryboardRequest = { operationId: deps.createId(), canvasId: session.canvasId, nodeId: target.nodeId, modelKey: target.modelKey, canvasRevision: quote.canvasRevision, contextHash: quote.contextHash, rowsHash: quote.rowsHash, configRevision: quote.configRevision, rateRevision: quote.pricing.rateRevision, maxOutputTokens: quote.pricing.maxOutputTokens, confirmedPoints: quote.pricing.points, confirmation: quote.confirmation, confirmed: true };
                if (!validRequest(request, session)) throw new Error("分镜操作编号无效，未提交生成");
                const journal = { request };
                await deps.write(keyFor(session), journal);
                guard(session, signal);
                if (JSON.stringify(await read(session, signal)) !== JSON.stringify(journal)) throw new TeamStoryboardPendingError("分镜操作记录已变化，请先核对");
                if (!controls.unchanged()) { await remove(session, journal, signal); throw new Error("画布已变化，尚未提交分镜生成"); }
                let result: { receipt: TeamStoryboardReceipt; replayed: boolean };
                try { result = await deps.submit(session, request, signal); }
                catch (error) {
                    guard(session, signal);
                    if (error instanceof ApiError && (error.status === 400 || (error.status === 409 && error.reason === "team_generation_changed"))) { await remove(session, journal, signal); throw error; }
                    throw new TeamStoryboardPendingError(undefined, error);
                }
                guard(session, signal);
                validateReceipt(result.receipt, request);
                if (typeof result.replayed !== "boolean") throw new TeamStoryboardPendingError("分镜提交回执无效，请继续核对");
                return { ...await recover(session, journal, controls), recovered: false };
            });
        },
    };
}

export const teamCanvasStoryboard = createTeamStoryboardCoordinator();
