import { createClientId } from "@/lib/client-id";
import { isEmbeddedRuntime } from "@/lib/embedded-runtime";
import { APP_STATE_STORE_NAME, localForageInstance } from "@/lib/localforage-storage";
import { getActiveUserScope } from "@/lib/user-scope";
import { teamCanvas, type TeamCanvas } from "@/services/api/team-member";
import { ApiError } from "@/services/api/request";
import { findTeamUpscaleByOperation, quoteTeamUpscale, submitTeamUpscale, type TeamUpscaleBatchItem, type TeamUpscaleBatchRequest, type TeamUpscaleCharge, type TeamUpscaleQuote, type TeamUpscaleRequest, type TeamUpscaleTarget } from "@/services/api/team-upscale";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import { removeCurrentTeamUpscaleIntent } from "@/services/team-upscale-intent-store";

export type TeamUpscaleIntent = { kind?: undefined; teamId: string; memberId: string; request: TeamUpscaleRequest; points: number; modelKey: string };
export type TeamUpscaleBatchIntent = { kind: "batch"; teamId: string; memberId: string; request: TeamUpscaleBatchRequest; points: number; expectedItems: Array<{ outputNodeId: string; points: number; modelKey: string }> };
export type TeamUpscaleOperation = TeamUpscaleIntent | TeamUpscaleBatchIntent;
export type TeamUpscaleControls = { signal?: AbortSignal; assertCurrent?(): void };
export type UpscaleSharedCoordinator = {
    exclusive<T>(session: TeamCanvasSession, action: () => Promise<T>): Promise<T>;
    assertNoOtherPending(session: TeamCanvasSession): Promise<void>;
};
export type UpscalePorts = {
    read(key: string): Promise<unknown>;
    write(key: string, value: TeamUpscaleOperation): Promise<unknown>;
    remove(key: string, expected: TeamUpscaleOperation, assertCurrent: () => void, signal?: AbortSignal): Promise<void>;
    quote: typeof quoteTeamUpscale;
    submit: typeof submitTeamUpscale;
    find: typeof findTeamUpscaleByOperation;
    canvas: typeof teamCanvas;
    check(session: TeamCanvasSession): void;
    createId(): string;
};

const store = localForageInstance(APP_STATE_STORE_NAME);
export const teamUpscalePorts: UpscalePorts = {
    read: key => store.getItem(key),
    write: (key, value) => store.setItem(key, value),
    remove: removeCurrentTeamUpscaleIntent,
    quote: quoteTeamUpscale,
    submit: submitTeamUpscale,
    find: findTeamUpscaleByOperation,
    canvas: teamCanvas,
    check: session => {
        requireCurrentTeamCanvasSession(session);
        const scope = isEmbeddedRuntime() ? `embedded-workspace-v1:${session.scope}` : session.scope;
        if (getActiveUserScope() !== scope) throw new Error("团队已切换，请重新打开画布");
    },
    createId: createClientId,
};
const integer = (value: unknown, min: number) => typeof value === "number" && Number.isSafeInteger(value) && value >= min;
const identifier = (value: unknown, max = 80) => typeof value === "string" && value.length > 0 && value.length <= max && value === value.trim() && !/[\u0000-\u001f\u007f]/u.test(value);

export function teamUpscaleIntentKey(session: TeamCanvasSession) {
    return `team-upscale-intent:${session.auth.member.teamId}:${session.auth.member.id}:${session.canvasId}`;
}

export function validTeamUpscaleIntent(value: unknown, session: TeamCanvasSession): value is TeamUpscaleIntent {
    if (!value || typeof value !== "object") return false;
    const intent = value as TeamUpscaleIntent;
    const request = intent.request;
    return intent.kind === undefined && intent.teamId === session.auth.member.teamId && intent.memberId === session.auth.member.id && Boolean(request) && request.canvasId === session.canvasId && identifier(request.processorNodeId) && identifier(request.sourceNodeId) && identifier(request.outputNodeId) && identifier(request.operationId, 128) && integer(request.canvasRevision, 1) && integer(request.rateRevision, 1) && /^[0-9a-f]{64}$/u.test(request.quoteHash) && integer(intent.points, 0) && identifier(intent.modelKey, 240);
}

export function validTeamUpscaleBatchItems(items: unknown): items is TeamUpscaleBatchItem[] {
    if (!Array.isArray(items) || items.length < 1 || items.length > 24) return false;
    const sources = new Set<string>(), outputs = new Set<string>();
    const processor = items[0]?.processorNodeId;
    for (const item of items) {
        if (!item || !identifier(item.processorNodeId) || !identifier(item.sourceNodeId) || !identifier(item.outputNodeId) || item.processorNodeId !== processor || item.sourceNodeId === processor || item.outputNodeId === processor || sources.has(item.sourceNodeId) || outputs.has(item.outputNodeId)) return false;
        sources.add(item.sourceNodeId);
        outputs.add(item.outputNodeId);
    }
    return ![...sources].some(source => outputs.has(source));
}

export function validTeamUpscaleBatchIntent(value: unknown, session: TeamCanvasSession): value is TeamUpscaleBatchIntent {
    if (!value || typeof value !== "object") return false;
    const intent = value as TeamUpscaleBatchIntent;
    const request = intent.request;
    if (intent.kind !== "batch" || intent.teamId !== session.auth.member.teamId || intent.memberId !== session.auth.member.id || !request || request.canvasId !== session.canvasId || !identifier(request.operationId, 128) || !integer(request.canvasRevision, 1) || !validTeamUpscaleBatchItems(request.items) || !integer(intent.points, 0) || !Array.isArray(intent.expectedItems) || intent.expectedItems.length !== request.items.length) return false;
    let total = 0;
    for (let index = 0; index < request.items.length; index++) {
        const item = request.items[index], expected = intent.expectedItems[index];
        if (!integer(item.rateRevision, 1) || !/^[0-9a-f]{64}$/u.test(item.quoteHash) || !expected || expected.outputNodeId !== item.outputNodeId || !integer(expected.points, 0) || !identifier(expected.modelKey, 240)) return false;
        total += expected.points;
        if (!Number.isSafeInteger(total)) return false;
    }
    return total === intent.points;
}

export async function readTeamUpscaleIntentUsing(session: TeamCanvasSession, deps: Pick<UpscalePorts, "read" | "check">, assertCurrent?: () => void) {
    assertCurrent?.();
    deps.check(session);
    const value = await deps.read(teamUpscaleIntentKey(session));
    assertCurrent?.();
    deps.check(session);
    if (value == null) return undefined;
    if (!validTeamUpscaleIntent(value, session) && !validTeamUpscaleBatchIntent(value, session)) throw new Error("原超分操作记录异常，请核对原操作，暂勿重复提交");
    return value;
}

export function readTeamUpscaleIntent(session: TeamCanvasSession) {
    return readTeamUpscaleIntentUsing(session, teamUpscalePorts);
}

export function validTeamUpscalePricing(pricing: TeamUpscaleQuote["pricing"], mediaType: "image" | "video") {
    return pricing?.mediaType === mediaType && integer(pricing.rateRevision, 1) && integer(pricing.points, 0) && (mediaType !== "video" || (integer(pricing.durationMs, 1) && pricing.durationMs! <= 300_000));
}

function validQuote(quote: TeamUpscaleQuote, target: TeamUpscaleTarget & { revision: number; mediaType?: "image" | "video" }) {
    return quote?.canvasId === target.canvasId && quote.processorNodeId === target.processorNodeId && quote.sourceNodeId === target.sourceNodeId && quote.outputNodeId === target.outputNodeId && quote.canvasRevision === target.revision && identifier(quote.modelKey, 240) && /^[0-9a-f]{64}$/u.test(quote.quoteHash) && validTeamUpscalePricing(quote.pricing, target.mediaType || "image");
}

function validateCharge(session: TeamCanvasSession, intent: TeamUpscaleIntent, charge: TeamUpscaleCharge) {
    const request = intent.request;
    if (!charge?.id || !charge.taskId || charge.teamId !== intent.teamId || charge.memberId !== intent.memberId || charge.canvasId !== session.canvasId || charge.nodeId !== request.outputNodeId || charge.kind !== "upscale" || charge.modelKey !== intent.modelKey || charge.points !== intent.points || charge.canvasRevision !== request.canvasRevision || charge.rateRevision !== request.rateRevision || !["reserved", "settled", "refunded"].includes(charge.status)) throw new Error("超分回执不完整或不一致，请核对原操作");
}

export function createTeamUpscaleCoordinator(shared: UpscaleSharedCoordinator, deps: UpscalePorts = teamUpscalePorts) {
    const makeGuard = (session: TeamCanvasSession, controls: TeamUpscaleControls) => () => {
        controls.signal?.throwIfAborted();
        controls.assertCurrent?.();
        deps.check(session);
        if (!session.auth.member.active || session.auth.member.role === "viewer") throw new Error("当前成员没有超分权限");
    };
    const clear = async (session: TeamCanvasSession, intent: TeamUpscaleIntent, check: () => void, signal?: AbortSignal) => {
        check();
        const current = await readTeamUpscaleIntentUsing(session, deps, check);
        if (JSON.stringify(current) !== JSON.stringify(intent)) throw new Error("原超分操作记录已变化，请核对原操作");
        check();
        await deps.remove(teamUpscaleIntentKey(session), intent, check, signal);
        check();
    };
    const adopt = async (session: TeamCanvasSession, intent: TeamUpscaleIntent, charge: TeamUpscaleCharge, sync: (document: TeamCanvas, charge: TeamUpscaleCharge) => Promise<void>, check: () => void, signal?: AbortSignal) => {
        check();
        validateCharge(session, intent, charge);
        const document = await deps.canvas(session.auth.session, session.canvasId, signal);
        check();
        if (document.id !== session.canvasId || !document.nodes?.some(node => node.id === intent.request.outputNodeId && node.metadata?.taskId === charge.taskId)) throw new Error("超分回执尚未同步到画布，请核对原操作");
        await sync(document, charge);
        check();
        await clear(session, intent, check, signal);
    };
    const recover = async (session: TeamCanvasSession, intent: TeamUpscaleIntent, sync: (document: TeamCanvas, charge: TeamUpscaleCharge) => Promise<void>, check: () => void, signal?: AbortSignal) => {
        try {
            check();
            const result = await deps.find(session.auth.session, intent.request.operationId, signal);
            check();
            await adopt(session, intent, result.charge, sync, check, signal);
        } catch (cause) {
            throw new Error("原超分操作尚未确认，请继续查询原操作，暂勿重复提交", { cause });
        }
    };
    return {
        restore(session: TeamCanvasSession, sync: (document: TeamCanvas, charge: TeamUpscaleCharge) => Promise<void>, controls: TeamUpscaleControls = {}) {
            return shared.exclusive(session, async () => {
                const check = makeGuard(session, controls);
                check();
                const intent = await readTeamUpscaleIntentUsing(session, deps, check);
                if (!intent || intent.kind === "batch") return false;
                await recover(session, intent, sync, check, controls.signal);
                return true;
            });
        },
        generate(session: TeamCanvasSession, input: TeamUpscaleControls & {
            prepare(): Promise<TeamUpscaleTarget & { revision: number; mediaType?: "image" | "video" }>;
            confirm(quote: TeamUpscaleQuote): Promise<boolean>;
            unchanged(): boolean;
            sync(document: TeamCanvas, charge: TeamUpscaleCharge): Promise<void>;
        }) {
            return shared.exclusive(session, async () => {
                const check = makeGuard(session, input);
                check();
                const pending = await readTeamUpscaleIntentUsing(session, deps, check);
                if (pending?.kind === "batch") throw new Error("原批量超分尚未确认，请先核对原批次");
                if (pending) { await recover(session, pending, input.sync, check, input.signal); return { recovered: true, submitted: false }; }
                await shared.assertNoOtherPending(session);
                check();
                const target = await input.prepare();
                check();
                if (target.canvasId !== session.canvasId || !integer(target.revision, 1) || !identifier(target.processorNodeId) || !identifier(target.sourceNodeId) || !identifier(target.outputNodeId) || (target.mediaType !== undefined && target.mediaType !== "image" && target.mediaType !== "video")) throw new Error("超分目标无效，请重新保存画布");
                const quote = await deps.quote(session.auth.session, { canvasId: target.canvasId, processorNodeId: target.processorNodeId, sourceNodeId: target.sourceNodeId, outputNodeId: target.outputNodeId }, input.signal);
                check();
                if (!validQuote(quote, target)) throw new Error("超分积分报价不完整或画布已变化，请重新报价");
                const quoted = JSON.stringify(quote);
                if (!await input.confirm(quote)) return { recovered: false, submitted: false };
                check();
                if (JSON.stringify(quote) !== quoted || !input.unchanged()) throw new Error("画布或报价已变化，请重新报价");
                await shared.assertNoOtherPending(session);
                check();
                if (await readTeamUpscaleIntentUsing(session, deps, check) || !input.unchanged()) throw new Error("检测到未决操作或画布变化，请重新核对");
                const request: TeamUpscaleRequest = { canvasId: target.canvasId, processorNodeId: target.processorNodeId, sourceNodeId: target.sourceNodeId, outputNodeId: target.outputNodeId, operationId: deps.createId(), canvasRevision: quote.canvasRevision, rateRevision: quote.pricing.rateRevision, quoteHash: quote.quoteHash };
                const intent: TeamUpscaleIntent = { teamId: session.auth.member.teamId, memberId: session.auth.member.id, request, points: quote.pricing.points, modelKey: quote.modelKey };
                if (!validTeamUpscaleIntent(intent, session)) throw new Error("超分操作标识无效，未提交");
                await deps.write(teamUpscaleIntentKey(session), intent);
                check();
                if (!input.unchanged()) { await clear(session, intent, check, input.signal); throw new Error("画布已变化，尚未提交超分任务，请重新报价"); }
                let result: Awaited<ReturnType<typeof submitTeamUpscale>>;
                try {
                    result = await deps.submit(session.auth.session, request, input.signal);
                } catch (cause) {
                    check();
                    if (cause instanceof ApiError && (cause.status === 400 || (cause.status === 409 && cause.reason === "team_generation_changed"))) {
                        await clear(session, intent, check, input.signal);
                        throw cause;
                    }
                    throw new Error("超分提交状态尚未确认，请查询原操作，暂勿重复提交", { cause });
                }
                try {
                    check();
                    if (typeof result?.replayed !== "boolean") throw new Error("超分回执不完整");
                    await adopt(session, intent, result.charge, input.sync, check, input.signal);
                } catch (cause) {
                    throw new Error("超分回执尚未确认，请查询原操作，暂勿重复提交", { cause });
                }
                return { recovered: false, submitted: true };
            });
        },
    };
}
