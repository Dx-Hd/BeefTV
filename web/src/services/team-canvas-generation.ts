import { APP_STATE_STORE_NAME, localForageInstance } from "@/lib/localforage-storage";
import { createClientId } from "@/lib/client-id";
import { ApiError, http } from "@/services/api/request";
import { notifyTeamTaskChanges } from "@/services/api/team-task-status";
import {
    quoteTeamGeneration, quoteTeamGenerationBatch, submitTeamGeneration, submitTeamGenerationBatch, teamCanvas,
    type TeamCanvas, type TeamGenerationBatchQuote, type TeamGenerationBatchRequest, type TeamGenerationCharge, type TeamGenerationQuote, type TeamGenerationRequest,
} from "@/services/api/team-member";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import { readTeamUpscaleIntent, teamUpscaleIntentKey, type UpscaleSharedCoordinator } from "@/services/team-canvas-upscale";
import { assertCanvasSaveOwner, captureCanvasSaveOwner } from "@/services/canvas-backend-save-owner";

export type TeamCanvasGenerationIntent =
    | { kind?: undefined; request: TeamGenerationRequest; points: number }
    | { kind: "batch"; request: TeamGenerationBatchRequest; points: number; expectedItems?: Array<{ nodeId: string; points: number; modelKey: string; kind: "image" | "video" }> };

export type TeamTextGenerationQuote = { canvasId: string; nodeId: string; canvasRevision: number; configRevision: number; referenceFingerprint?: string; effectivePrompt?: string; pricing: { rateRevision: number; modelKey: string; kind: "text"; points: number; maxOutputTokens: number } };
export type TeamTextGenerationRequest = TeamGenerationRequest & { maxOutputTokens: number; referenceFingerprint?: string };
export type TeamTextCanvasGenerationIntent = { kind: "text"; request: TeamTextGenerationRequest; points: number; modelKey: string };
type TeamTextGenerationCharge = TeamGenerationCharge & { teamId: string; kind: "text"; modelKey: string; canvasRevision: number; configRevision: number; rateRevision: number };

export type TeamCanvasGenerationPorts = {
    read(key: string): Promise<unknown>;
    write(key: string, value: TeamCanvasGenerationIntent | TeamTextCanvasGenerationIntent): Promise<unknown>;
    remove(key: string): Promise<void>;
    quote(session: string, canvasId: string, nodeId: string): ReturnType<typeof quoteTeamGeneration>;
    quoteBatch(session: string, canvasId: string, items: Array<{ nodeId: string; count: number }>): ReturnType<typeof quoteTeamGenerationBatch>;
    submit(session: string, request: TeamGenerationRequest): ReturnType<typeof submitTeamGeneration>;
    submitBatch(session: string, request: TeamGenerationBatchRequest): ReturnType<typeof submitTeamGenerationBatch>;
    quoteText?(session: string, canvasId: string, nodeId: string, maxOutputTokens: number): Promise<TeamTextGenerationQuote>;
    submitText?(session: string, request: TeamTextGenerationRequest): Promise<{ charge: TeamTextGenerationCharge; replayed: boolean }>;
    readUpscale?(session: TeamCanvasSession): Promise<unknown>;
    captureOwner?(session: TeamCanvasSession): () => void;
    canvas(session: string, canvasId: string): Promise<TeamCanvas>;
    check(session: TeamCanvasSession): void;
    createId(): string;
};

const store = localForageInstance(APP_STATE_STORE_NAME);
const ports: TeamCanvasGenerationPorts = {
    read: (key) => store.getItem(key),
    write: (key, value) => store.setItem(key, value),
    remove: (key) => store.removeItem(key),
    quote: quoteTeamGeneration,
    quoteBatch: quoteTeamGenerationBatch,
    submit: submitTeamGeneration,
    submitBatch: submitTeamGenerationBatch,
    quoteText: (session, canvasId, nodeId, maxOutputTokens) => http.post<TeamTextGenerationQuote>("/team/text-generation/quote", { canvasId, nodeId, maxOutputTokens }, { headers: { Authorization: `Bearer ${session}` } }),
    submitText: (session, request) => http.post<{ charge: TeamTextGenerationCharge; replayed: boolean }>("/team/text-generation/submit", request, { headers: { Authorization: `Bearer ${session}` } }),
    readUpscale: readTeamUpscaleIntent,
    captureOwner: (session) => {
        const owner = captureCanvasSaveOwner();
        return () => {
            if (owner.team !== session) throw new DOMException("Aborted", "AbortError");
            assertCanvasSaveOwner(owner, session.canvasId);
        };
    },
    canvas: teamCanvas,
    check: requireCurrentTeamCanvasSession,
    createId: createClientId,
};

export function teamCanvasIntentKey(session: TeamCanvasSession) {
    return `team-generation-intent:${session.auth.member.teamId}:${session.auth.member.id}:${session.canvasId}`;
}

export function teamTextCanvasIntentKey(session: TeamCanvasSession) {
    return `team-text-generation-intent:${session.auth.member.teamId}:${session.auth.member.id}:${session.canvasId}`;
}

const safeInteger = (value: unknown, minimum: number) => typeof value === "number" && Number.isSafeInteger(value) && value >= minimum;
const validPromptFingerprint = (value: unknown) => value === undefined || (typeof value === "string" && /^[a-f0-9]{64}$/u.test(value));

export function validTeamCanvasIntent(value: unknown, canvasId: string): value is TeamCanvasGenerationIntent {
    if (!value || typeof value !== "object") return false;
    const intent = value as TeamCanvasGenerationIntent;
    const request = intent.request;
    if (!request || request.canvasId !== canvasId || typeof request.operationId !== "string" || !request.operationId.trim() || request.operationId.length > 128 || /[\u0000-\u001f\u007f]/u.test(request.operationId) || !safeInteger(request.canvasRevision, 1) || !safeInteger(intent.points, 0)) return false;
    if (intent.kind === "batch") {
        if (!Array.isArray(intent.request.items) || !intent.request.items.length || intent.request.items.length > 24) return false;
        const seen = new Set<string>();
        let total = 0;
        for (const item of intent.request.items) {
            if (!item || typeof item.nodeId !== "string" || !item.nodeId.trim() || seen.has(item.nodeId) || !safeInteger(item.count, 1) || item.count > 24 || !safeInteger(item.configRevision, 0) || !safeInteger(item.rateRevision, 0) || !validPromptFingerprint(item.promptFingerprint)) return false;
            seen.add(item.nodeId);
            total += item.count;
        }
        if (intent.expectedItems !== undefined) {
            if (!Array.isArray(intent.expectedItems) || intent.expectedItems.length !== intent.request.items.length || intent.request.items.some((item) => item.count !== 1)) return false;
            const ids = new Set<string>();
            let points = 0;
            for (const item of intent.expectedItems) {
                if (!item || !seen.has(item.nodeId) || ids.has(item.nodeId) || !safeInteger(item.points, 0) || typeof item.modelKey !== "string" || !item.modelKey.trim() || !["image", "video"].includes(item.kind)) return false;
                ids.add(item.nodeId);
                points += item.points;
            }
            if (!Number.isSafeInteger(points) || points !== intent.points) return false;
        }
        return total <= 24;
    }
    return intent.kind === undefined && typeof intent.request.nodeId === "string" && Boolean(intent.request.nodeId.trim()) && safeInteger(intent.request.configRevision, 0) && safeInteger(intent.request.rateRevision, 0) && (intent.request.emotionSourceSha256 === undefined || /^[a-f0-9]{64}$/u.test(intent.request.emotionSourceSha256)) && validPromptFingerprint(intent.request.promptFingerprint);
}

export function validTeamTextCanvasIntent(value: unknown, canvasId: string): value is TeamTextCanvasGenerationIntent {
    if (!value || typeof value !== "object") return false;
    const intent = value as TeamTextCanvasGenerationIntent;
    const request = intent.request;
    return intent.kind === "text" && Boolean(request) && request.canvasId === canvasId && typeof request.nodeId === "string" && Boolean(request.nodeId.trim()) && typeof request.operationId === "string" && Boolean(request.operationId.trim()) && request.operationId.length <= 128 && !/[\u0000-\u001f\u007f]/u.test(request.operationId) && safeInteger(request.canvasRevision, 1) && safeInteger(request.configRevision, 0) && safeInteger(request.rateRevision, 0) && safeInteger(request.maxOutputTokens, 1) && request.maxOutputTokens <= 1000000 && (request.referenceFingerprint === undefined || /^[a-f0-9]{64}$/u.test(request.referenceFingerprint)) && safeInteger(intent.points, 0) && typeof intent.modelKey === "string" && Boolean(intent.modelKey.trim());
}

function validTextQuote(quote: TeamTextGenerationQuote, canvasId: string, target: { nodeId: string; revision: number; modelKey: string; maxOutputTokens: number; hasReferences?: boolean }) {
    const references = target.hasReferences
        ? typeof quote?.referenceFingerprint === "string" && /^[a-f0-9]{64}$/u.test(quote.referenceFingerprint) && typeof quote.effectivePrompt === "string" && Boolean(quote.effectivePrompt.trim()) && new TextEncoder().encode(quote.effectivePrompt).length <= 1 << 20
        : quote?.referenceFingerprint === undefined && quote?.effectivePrompt === undefined;
    return references && quote?.canvasId === canvasId && quote.nodeId === target.nodeId && quote.canvasRevision === target.revision && safeInteger(quote.configRevision, 0) && quote.pricing?.kind === "text" && quote.pricing.modelKey === target.modelKey && quote.pricing.maxOutputTokens === target.maxOutputTokens && safeInteger(quote.pricing.rateRevision, 0) && safeInteger(quote.pricing.points, 0);
}

function validQuote(quote: TeamGenerationQuote, canvasId: string, nodeId: string, revision: number) {
    const prompt = quote?.promptFingerprint === undefined ? quote?.effectivePrompt === undefined : validPromptFingerprint(quote.promptFingerprint) && typeof quote.effectivePrompt === "string" && Boolean(quote.effectivePrompt.trim()) && new TextEncoder().encode(quote.effectivePrompt).length <= 1 << 20;
    return prompt && quote?.canvasId === canvasId && quote.nodeId === nodeId && quote.canvasRevision === revision && safeInteger(quote.configRevision, 0) && safeInteger(quote.pricing?.rateRevision, 0) && safeInteger(quote.pricing?.points, 0) && ["image", "video", "audio"].includes(quote.pricing.kind) && (quote.emotionSourceSha256 === undefined || /^[a-f0-9]{64}$/u.test(quote.emotionSourceSha256));
}

function validateCharges(session: TeamCanvasSession, intent: TeamCanvasGenerationIntent, charges: TeamGenerationCharge[]) {
    const count = intent.kind === "batch" ? intent.request.items.reduce((sum, item) => sum + item.count, 0) : 1;
    if (charges.length !== count || charges.some((charge) => !charge || !charge.id || !charge.taskId || !charge.nodeId || charge.canvasId !== session.canvasId || charge.memberId !== session.auth.member.id || !safeInteger(charge.points, 0))) throw new Error("生成回执不完整，请核对原操作");
    if (intent.kind !== "batch" && (charges[0].nodeId !== intent.request.nodeId || charges[0].points !== intent.points)) throw new Error("生成回执不一致，请核对原操作");
    if (intent.kind === "batch" && intent.request.items.some((item) => !charges.some((charge) => charge.nodeId === item.nodeId))) throw new Error("生成回执不一致，请核对原操作");
    if (intent.kind === "batch" && intent.expectedItems?.some((item) => {
        const charge = charges.find((candidate) => candidate.nodeId === item.nodeId) as (TeamGenerationCharge & { kind?: string; modelKey?: string }) | undefined;
        return !charge || charge.points !== item.points || charge.kind !== item.kind || charge.modelKey !== item.modelKey;
    })) throw new Error("批量生成回执与报价不一致，请核对原操作");
    if (new Set(charges.map((charge) => charge.taskId)).size !== count || new Set(charges.map((charge) => charge.nodeId)).size !== count || charges.reduce((sum, charge) => sum + charge.points, 0) !== intent.points) throw new Error("生成回执不一致，请核对原操作");
}

class TeamSubmitRejected extends Error {
    constructor(readonly rejection: ApiError) { super(rejection.message, { cause: rejection }); }
}

export class TeamGenerationUncertainError extends Error {
    constructor(message: string, cause: unknown) { super(message, { cause }); this.name = "TeamGenerationUncertainError"; }
}

export class TeamGenerationQuoteError extends Error {
    constructor(cause: unknown, message = "团队积分报价失败，本次尚未提交生成，请稍后重试。") {
        const reason = cause instanceof ApiError ? cause.message.trim() : "";
        super(reason ? `${reason}。本次尚未提交生成。` : message, { cause });
        this.name = "TeamGenerationQuoteError";
    }
}

async function requestTeamQuote<T>(request: () => Promise<T>) {
    try { return await request(); }
    catch (error) { throw new TeamGenerationQuoteError(error); }
}

const locks = new Map<string, Promise<unknown>>();

async function exclusive<T>(key: string, action: () => Promise<T>): Promise<T> {
    if (locks.has(key)) throw new Error("正在核对团队生成，请稍后再试");
    const running = (async () => {
        if (!globalThis.navigator?.locks) return action();
        return navigator.locks.request(`beeftv:${key}`, { ifAvailable: true }, (lock) => {
            if (!lock) throw new Error("其他页面正在核对团队生成，请稍后再试");
            return action();
        });
    })();
    locks.set(key, running);
    try { return await running; }
    finally { if (locks.get(key) === running) locks.delete(key); }
}

export function createTeamCanvasGenerationCoordinator(deps: TeamCanvasGenerationPorts = ports) {
    const activeOwners = new Map<string, () => void>();
    const guard = (session: TeamCanvasSession) => {
        deps.check(session);
        activeOwners.get(teamCanvasIntentKey(session))?.();
        if (!session.canvasId || !session.auth.member.active || session.auth.member.role === "viewer") throw new Error("当前成员没有生成权限");
    };
    const runExclusive = <T>(session: TeamCanvasSession, action: () => Promise<T>) => {
        const key = teamCanvasIntentKey(session);
        const owner = deps.captureOwner?.(session);
        return exclusive(key, async () => {
            if (owner) activeOwners.set(key, owner);
            try { guard(session); return await action(); }
            finally { if (owner && activeOwners.get(key) === owner) activeOwners.delete(key); }
        });
    };
    const reconcile = async (session: TeamCanvasSession, intent: TeamCanvasGenerationIntent, sync: (document: TeamCanvas, charges: TeamGenerationCharge[]) => Promise<void>) => {
        guard(session);
        let charges: TeamGenerationCharge[];
        try {
            if (intent.kind === "batch") {
                const result = await deps.submitBatch(session.auth.session, intent.request);
                if (typeof result?.replayed !== "boolean" || result.points !== intent.points || !Array.isArray(result.charges)) throw new Error("生成回执不完整，请核对原操作");
                charges = result.charges;
            } else {
                const result = await deps.submit(session.auth.session, intent.request);
                if (typeof result?.replayed !== "boolean" || !result.charge) throw new Error("生成回执不完整，请核对原操作");
                charges = [result.charge];
            }
        } catch (error) {
            if (error instanceof ApiError && (error.status === 400 || (error.status === 409 && error.reason === "team_generation_changed"))) throw new TeamSubmitRejected(error);
            throw error;
        }
        guard(session);
        validateCharges(session, intent, charges);
        const document = await deps.canvas(session.auth.session, session.canvasId);
        guard(session);
        if (document.id !== session.canvasId || !Array.isArray(document.nodes) || charges.some((charge) => !document.nodes!.some((node) => node.id === charge.nodeId && node.metadata?.taskId === charge.taskId))) throw new Error("生成回执尚未同步到画布，请核对原操作");
        await sync(document, charges);
        guard(session);
        const key = teamCanvasIntentKey(session);
        const current = await deps.read(key);
        guard(session);
        if (!validTeamCanvasIntent(current, session.canvasId) || JSON.stringify(current) !== JSON.stringify(intent)) throw new Error("生成操作记录已变化，请重新核对");
        await deps.remove(key);
        notifyTeamTaskChanges(session, charges.map(charge => charge.taskId));
        return charges;
    };
    const readPending = async (session: TeamCanvasSession) => {
        const value = await deps.read(teamCanvasIntentKey(session));
        guard(session);
        if (value == null) return undefined;
        if (!validTeamCanvasIntent(value, session.canvasId)) throw new Error("原生成操作记录异常，请返回团队核对，暂勿重新生成");
        return value;
    };
    const readPendingText = async (session: TeamCanvasSession) => {
        const value = await deps.read(teamTextCanvasIntentKey(session));
        guard(session);
        if (value == null) return undefined;
        if (!validTeamTextCanvasIntent(value, session.canvasId)) throw new Error("原文本生成记录异常，请返回团队核对，暂勿重新生成");
        return value;
    };
    const readPendingUpscale = async (session: TeamCanvasSession) => {
        const value = deps.readUpscale ? await deps.readUpscale(session) : await deps.read(teamUpscaleIntentKey(session));
        guard(session);
        return value;
    };
    const assertNoUpscalePending = async (session: TeamCanvasSession) => {
        if (await readPendingUpscale(session) != null) throw new Error("原超分操作尚未确认，请先核对原操作");
    };
    const upscaleShared: UpscaleSharedCoordinator = {
        exclusive: (session, action) => runExclusive(session, action),
        assertNoOtherPending: async (session) => {
            guard(session);
            if (await readPending(session) || await readPendingText(session)) throw new Error("检测到未决生成操作，请先核对原操作");
        },
    };
    const reconcileText = async (session: TeamCanvasSession, intent: TeamTextCanvasGenerationIntent, sync: (document: TeamCanvas, charges: TeamGenerationCharge[]) => Promise<void>) => {
        guard(session);
        if (!deps.submitText) throw new Error("团队文本提交暂不可用");
        let result: { charge: TeamTextGenerationCharge; replayed: boolean };
        try {
            result = await deps.submitText(session.auth.session, intent.request);
        } catch (error) {
            if (error instanceof ApiError && (error.status === 400 || (error.status === 409 && error.reason === "team_generation_changed"))) throw new TeamSubmitRejected(error);
            throw error;
        }
        guard(session);
        const charge = result?.charge;
        const request = intent.request;
        if (typeof result?.replayed !== "boolean" || !charge?.id || !charge.taskId || charge.teamId !== session.auth.member.teamId || charge.memberId !== session.auth.member.id || charge.canvasId !== session.canvasId || charge.nodeId !== request.nodeId || charge.kind !== "text" || charge.modelKey !== intent.modelKey || charge.points !== intent.points || charge.canvasRevision !== request.canvasRevision || charge.configRevision !== request.configRevision || charge.rateRevision !== request.rateRevision) throw new Error("文本生成回执不完整或不一致，请核对原操作");
        const document = await deps.canvas(session.auth.session, session.canvasId);
        guard(session);
        if (document.id !== session.canvasId || !Array.isArray(document.nodes) || !document.nodes.some((node) => node.id === charge.nodeId && node.type === "text" && node.metadata?.taskId === charge.taskId)) throw new Error("文本生成回执尚未同步到画布，请核对原操作");
        await sync(document, [charge]);
        guard(session);
        const key = teamTextCanvasIntentKey(session);
        const current = await deps.read(key);
        guard(session);
        if (!validTeamTextCanvasIntent(current, session.canvasId) || JSON.stringify(current) !== JSON.stringify(intent)) throw new Error("文本生成操作记录已变化，请重新核对");
        await deps.remove(key);
        notifyTeamTaskChanges(session, [charge.taskId]);
        return [charge];
    };
    const reconcilePending = async (session: TeamCanvasSession, intent: TeamCanvasGenerationIntent, sync: (document: TeamCanvas, charges: TeamGenerationCharge[]) => Promise<void>) => {
        try { return await reconcile(session, intent, sync); }
        catch (error) { throw new TeamGenerationUncertainError(intent.kind === "batch" ? "团队批量结果尚未确认，请核对原操作，暂勿重新生成" : "生成结果尚未确认，请核对原操作，暂勿重新生成", error); }
    };
    const reconcilePendingText = async (session: TeamCanvasSession, intent: TeamTextCanvasGenerationIntent, sync: (document: TeamCanvas, charges: TeamGenerationCharge[]) => Promise<void>) => {
        try { return await reconcileText(session, intent, sync); }
        catch (error) { throw new TeamGenerationUncertainError("文本生成结果尚未确认，请核对原操作，暂勿重新生成", error); }
    };
    return {
        upscaleShared,
        restore(session: TeamCanvasSession, sync: (document: TeamCanvas, charges: TeamGenerationCharge[]) => Promise<void>) {
            return runExclusive(session, async () => {
                guard(session);
                await assertNoUpscalePending(session);
                const pending = await readPending(session);
                const charges = pending ? await reconcilePending(session, pending, sync) : [];
                const text = await readPendingText(session);
                return text ? [...charges, ...await reconcilePendingText(session, text, sync)] : charges;
            });
        },
        generate(session: TeamCanvasSession, input: {
            prepare(): Promise<{ nodeId: string; revision: number; count: number }>;
            confirm(quote: TeamGenerationQuote, count: number, points: number): Promise<boolean>;
            unchanged(): boolean;
            sync(document: TeamCanvas, charges: TeamGenerationCharge[]): Promise<void>;
        }) {
            return runExclusive(session, async () => {
                guard(session);
                await assertNoUpscalePending(session);
                const pending = await readPending(session);
                if (pending) {
                    await reconcilePending(session, pending, input.sync);
                    return { recovered: true, submitted: false };
                }
                const pendingText = await readPendingText(session);
                if (pendingText) {
                    await reconcilePendingText(session, pendingText, input.sync);
                    return { recovered: true, submitted: false, textPending: true };
                }
                const target = await input.prepare();
                guard(session);
                if (!target.nodeId || !safeInteger(target.revision, 1) || !safeInteger(target.count, 1) || target.count > 24) throw new Error("生成目标无效，请重新保存画布");
                let quote: TeamGenerationQuote;
                let points: number;
                if (target.count === 1) {
                    quote = await requestTeamQuote(() => deps.quote(session.auth.session, session.canvasId, target.nodeId));
                    if (!validQuote(quote, session.canvasId, target.nodeId, target.revision)) throw new Error("积分报价不完整或画布已变化，请重新报价");
                    points = quote.pricing.points;
                } else {
                    const batch = await requestTeamQuote(() => deps.quoteBatch(session.auth.session, session.canvasId, [{ nodeId: target.nodeId, count: target.count }]));
                    const item = batch?.items?.[0];
                    if (batch?.canvasId !== session.canvasId || batch.canvasRevision !== target.revision || batch.totalTasks !== target.count || batch.items?.length !== 1 || item?.count !== target.count || !validQuote(item.quote as TeamGenerationQuote, session.canvasId, target.nodeId, target.revision) || !safeInteger(batch.totalPoints, 0) || batch.totalPoints !== item.quote.pricing.points * target.count) throw new Error("批量积分报价不完整或画布已变化，请重新报价");
                    quote = item.quote as TeamGenerationQuote;
                    points = batch.totalPoints;
                }
                guard(session);
                const confirmedQuote = JSON.stringify(quote);
                if (!(await input.confirm(quote, target.count, points))) return { recovered: false, submitted: false };
                guard(session);
                if (JSON.stringify(quote) !== confirmedQuote) throw new Error("积分报价已变化，请重新报价");
                if (!input.unchanged()) throw new Error("画布已变化，请重新报价");
                if (await readPending(session) || await readPendingText(session)) throw new Error("检测到未决生成操作，请先核对原操作");
                await assertNoUpscalePending(session);
                if (!input.unchanged()) throw new Error("画布已变化，请重新报价");
                const operationId = deps.createId();
                const intent: TeamCanvasGenerationIntent = target.count === 1
                    ? { request: { operationId, canvasId: session.canvasId, nodeId: target.nodeId, canvasRevision: target.revision, configRevision: quote.configRevision, rateRevision: quote.pricing.rateRevision, ...(quote.emotionSourceSha256 ? { emotionSourceSha256: quote.emotionSourceSha256 } : {}), ...(quote.promptFingerprint ? { promptFingerprint: quote.promptFingerprint } : {}) }, points }
                    : { kind: "batch", request: { operationId, canvasId: session.canvasId, canvasRevision: target.revision, items: [{ nodeId: target.nodeId, count: target.count, configRevision: quote.configRevision, rateRevision: quote.pricing.rateRevision, ...(quote.promptFingerprint ? { promptFingerprint: quote.promptFingerprint } : {}) }] }, points };
                if (!validTeamCanvasIntent(intent, session.canvasId)) throw new Error("生成操作标识无效，未提交");
                const key = teamCanvasIntentKey(session);
                await deps.write(key, intent);
                guard(session);
                if (!input.unchanged()) {
                    const current = await deps.read(key);
                    guard(session);
                    if (JSON.stringify(current) === JSON.stringify(intent)) await deps.remove(key);
                    throw new Error("画布已变化，尚未提交生成任务，请重新报价");
                }
                try {
                    await reconcile(session, intent, input.sync);
                } catch (error) {
                    if (error instanceof TeamSubmitRejected) {
                        const current = await deps.read(key);
                        if (JSON.stringify(current) === JSON.stringify(intent)) await deps.remove(key);
                        throw error.rejection;
                    }
                    throw new TeamGenerationUncertainError("生成结果尚未确认，请核对原操作，暂勿重新生成", error);
                }
                return { recovered: false, submitted: true };
            });
        },
        generateBatch(session: TeamCanvasSession, input: {
            prepare(): Promise<{ revision: number; items: Array<{ nodeId: string; modelKey: string; kind: "image" | "video" }> }>;
            confirm(quote: TeamGenerationBatchQuote): Promise<boolean>;
            unchanged(): boolean;
            sync(document: TeamCanvas, charges: TeamGenerationCharge[]): Promise<void>;
        }) {
            return runExclusive(session, async () => {
                guard(session);
                await assertNoUpscalePending(session);
                const pending = await readPending(session);
                if (pending) {
                    await reconcilePending(session, pending, input.sync);
                    return { recovered: true, submitted: false };
                }
                const pendingText = await readPendingText(session);
                if (pendingText) {
                    await reconcilePendingText(session, pendingText, input.sync);
                    return { recovered: true, submitted: false, textPending: true };
                }
                const target = await input.prepare();
                guard(session);
                if (!safeInteger(target.revision, 1) || !target.items.length || target.items.length > 24 || new Set(target.items.map((item) => item.nodeId)).size !== target.items.length || target.items.some((item) => !item.nodeId || !item.modelKey || !["image", "video"].includes(item.kind))) throw new Error("批量生成目标无效，请重新保存画布");
                const batch = await requestTeamQuote(() => deps.quoteBatch(session.auth.session, session.canvasId, target.items.map((item) => ({ nodeId: item.nodeId, count: 1 }))));
                guard(session);
                if (batch?.canvasId !== session.canvasId || batch.canvasRevision !== target.revision || batch.totalTasks !== target.items.length || !Array.isArray(batch.items) || batch.items.length !== target.items.length || !safeInteger(batch.totalPoints, 0)) throw new Error("团队批量积分报价不完整或画布已变化，请重新报价");
                const quoted = new Map(batch.items.map((item) => [item.quote?.nodeId, item]));
                if (quoted.size !== target.items.length || target.items.some((targetItem) => {
                    const item = quoted.get(targetItem.nodeId);
                    const quote = item?.quote as TeamGenerationQuote | undefined;
                    return !item || item.count !== 1 || !quote || !validQuote(quote, session.canvasId, targetItem.nodeId, target.revision) || quote.pricing.modelKey !== targetItem.modelKey || quote.pricing.kind !== targetItem.kind;
                })) throw new Error("团队批量报价与生成目标不一致，请重新报价");
                const total = batch.items.reduce((sum, item) => sum + item.quote.pricing.points, 0);
                if (!Number.isSafeInteger(total) || total !== batch.totalPoints) throw new Error("团队批量积分总额不一致，请重新报价");
                const confirmedBatch = JSON.stringify(batch);
                if (!(await input.confirm(batch))) return { recovered: false, submitted: false };
                guard(session);
                if (JSON.stringify(batch) !== confirmedBatch) throw new Error("积分报价已变化，请重新报价");
                if (!input.unchanged()) throw new Error("画布已变化，请重新报价");
                if (await readPending(session) || await readPendingText(session)) throw new Error("检测到未决生成操作，请先核对原操作");
                await assertNoUpscalePending(session);
                if (!input.unchanged()) throw new Error("画布已变化，请重新报价");
                const intent: TeamCanvasGenerationIntent = {
                    kind: "batch", points: batch.totalPoints,
                    request: { operationId: deps.createId(), canvasId: session.canvasId, canvasRevision: target.revision, items: target.items.map((item) => ({ nodeId: item.nodeId, count: 1, configRevision: quoted.get(item.nodeId)!.quote.configRevision, rateRevision: quoted.get(item.nodeId)!.quote.pricing.rateRevision, ...(quoted.get(item.nodeId)!.quote.promptFingerprint ? { promptFingerprint: quoted.get(item.nodeId)!.quote.promptFingerprint } : {}) })) },
                    expectedItems: target.items.map((item) => ({ ...item, points: quoted.get(item.nodeId)!.quote.pricing.points })),
                };
                if (!validTeamCanvasIntent(intent, session.canvasId)) throw new Error("批量生成操作标识无效，未提交");
                const key = teamCanvasIntentKey(session);
                await deps.write(key, intent);
                guard(session);
                const current = await deps.read(key);
                guard(session);
                if (JSON.stringify(current) !== JSON.stringify(intent)) throw new Error("生成操作记录已变化，请重新核对");
                if (!input.unchanged() || await readPendingText(session)) {
                    const latest = await deps.read(key);
                    guard(session);
                    if (JSON.stringify(latest) === JSON.stringify(intent)) await deps.remove(key);
                    throw new Error("画布或原文本操作已变化，尚未提交批量任务，请重新核对");
                }
                try {
                    await reconcile(session, intent, input.sync);
                } catch (error) {
                    if (error instanceof TeamSubmitRejected) {
                        const latest = await deps.read(key);
                        guard(session);
                        if (JSON.stringify(latest) === JSON.stringify(intent)) await deps.remove(key);
                        throw error.rejection;
                    }
                    throw new TeamGenerationUncertainError("团队批量结果尚未确认，请核对原操作，暂勿重新生成", error);
                }
                return { recovered: false, submitted: true };
            });
        },
        generateText(session: TeamCanvasSession, input: {
            prepare(): Promise<{ nodeId: string; revision: number; modelKey: string; maxOutputTokens: number; hasReferences?: boolean }>;
            confirm(quote: TeamTextGenerationQuote, count: number, points: number): Promise<boolean>;
            unchanged(): boolean;
            sync(document: TeamCanvas, charges: TeamGenerationCharge[]): Promise<void>;
        }) {
            return runExclusive(session, async () => {
                guard(session);
                await assertNoUpscalePending(session);
                const pending = await readPending(session);
                if (pending) {
                    await reconcilePending(session, pending, input.sync);
                    return { recovered: true, submitted: false };
                }
                const pendingText = await readPendingText(session);
                if (pendingText) {
                    await reconcilePendingText(session, pendingText, input.sync);
                    return { recovered: true, submitted: false, textPending: true };
                }
                const target = await input.prepare();
                guard(session);
                if (!target.nodeId || !target.modelKey || !safeInteger(target.revision, 1) || !safeInteger(target.maxOutputTokens, 1) || target.maxOutputTokens > 1000000) throw new Error("文本生成目标无效，请重新保存画布");
                if (!deps.quoteText) throw new Error("团队文本报价暂不可用");
                const quoteText = deps.quoteText;
                const quote = await requestTeamQuote(() => quoteText(session.auth.session, session.canvasId, target.nodeId, target.maxOutputTokens));
                guard(session);
                if (!validTextQuote(quote, session.canvasId, target)) throw new Error("文本积分报价不完整或画布已变化，请重新报价");
                if (!(await input.confirm(quote, 1, quote.pricing.points))) return { recovered: false, submitted: false };
                guard(session);
                if (!input.unchanged()) throw new Error("画布已变化，请重新报价");
                if (await readPending(session) || await readPendingText(session)) throw new Error("检测到未决生成操作，请先核对原操作");
                await assertNoUpscalePending(session);
                if (!input.unchanged()) throw new Error("画布已变化，请重新报价");
                const intent: TeamTextCanvasGenerationIntent = {
                    kind: "text", modelKey: target.modelKey, points: quote.pricing.points,
                    request: { operationId: deps.createId(), canvasId: session.canvasId, nodeId: target.nodeId, canvasRevision: target.revision, configRevision: quote.configRevision, rateRevision: quote.pricing.rateRevision, maxOutputTokens: target.maxOutputTokens, ...(quote.referenceFingerprint ? { referenceFingerprint: quote.referenceFingerprint } : {}) },
                };
                if (!validTeamTextCanvasIntent(intent, session.canvasId)) throw new Error("文本生成操作标识无效，未提交");
                const key = teamTextCanvasIntentKey(session);
                await deps.write(key, intent);
                guard(session);
                const current = await deps.read(key);
                guard(session);
                if (JSON.stringify(current) !== JSON.stringify(intent)) throw new Error("文本生成操作记录已变化，请重新核对");
                if (!input.unchanged() || await readPending(session)) {
                    const latest = await deps.read(key);
                    guard(session);
                    if (JSON.stringify(latest) === JSON.stringify(intent)) await deps.remove(key);
                    throw new Error("画布或原生成操作已变化，尚未提交文本任务，请重新核对");
                }
                try {
                    await reconcileText(session, intent, input.sync);
                } catch (error) {
                    if (error instanceof TeamSubmitRejected) {
                        const latest = await deps.read(key);
                        guard(session);
                        if (JSON.stringify(latest) === JSON.stringify(intent)) await deps.remove(key);
                        throw error.rejection;
                    }
                    throw new TeamGenerationUncertainError("文本生成结果尚未确认，请核对原操作，暂勿重新生成", error);
                }
                return { recovered: false, submitted: true, textPending: true };
            });
        },
    };
}

export const teamCanvasGeneration = createTeamCanvasGenerationCoordinator();
export const teamUpscaleSharedCoordinator = teamCanvasGeneration.upscaleShared;
