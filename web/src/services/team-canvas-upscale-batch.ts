import { ApiError } from "@/services/api/request";
import { findTeamUpscaleBatchByOperation, quoteTeamUpscaleBatch, submitTeamUpscaleBatch, type TeamUpscaleBatchItem, type TeamUpscaleBatchQuote, type TeamUpscaleBatchRequest, type TeamUpscaleBatchResult, type TeamUpscaleCharge } from "@/services/api/team-upscale";
import type { TeamCanvas } from "@/services/api/team-member";
import type { TeamCanvasSession } from "@/services/team-canvas-session";
import { readTeamUpscaleIntentUsing, teamUpscaleIntentKey, teamUpscalePorts, validTeamUpscaleBatchIntent, validTeamUpscaleBatchItems, validTeamUpscalePricing, type TeamUpscaleBatchIntent, type TeamUpscaleControls, type UpscalePorts, type UpscaleSharedCoordinator } from "@/services/team-canvas-upscale";

export type TeamUpscaleBatchTarget = { canvasId: string; revision: number; items: TeamUpscaleBatchItem[]; mediaTypes?: Array<"image" | "video"> };
export type UpscaleBatchPorts = Pick<UpscalePorts, "read" | "write" | "remove" | "canvas" | "check" | "createId"> & {
    quoteBatch: typeof quoteTeamUpscaleBatch;
    submitBatch: typeof submitTeamUpscaleBatch;
    findBatch: typeof findTeamUpscaleBatchByOperation;
};

const ports: UpscaleBatchPorts = { ...teamUpscalePorts, quoteBatch: quoteTeamUpscaleBatch, submitBatch: submitTeamUpscaleBatch, findBatch: findTeamUpscaleBatchByOperation };
const integer = (value: unknown, min: number) => typeof value === "number" && Number.isSafeInteger(value) && value >= min;
const identifier = (value: unknown, max = 80) => typeof value === "string" && value.length > 0 && value.length <= max && value === value.trim() && !/[\u0000-\u001f\u007f]/u.test(value);

function validQuote(quote: TeamUpscaleBatchQuote, target: TeamUpscaleBatchTarget) {
    if (!quote || quote.canvasId !== target.canvasId || quote.canvasRevision !== target.revision || !integer(quote.totalPoints, 0) || !Array.isArray(quote.items) || quote.items.length !== target.items.length) return false;
    let total = 0;
    for (let index = 0; index < target.items.length; index++) {
        const expected = target.items[index], item = quote.items[index];
        if (!item || item.canvasId !== target.canvasId || item.canvasRevision !== target.revision || item.processorNodeId !== expected.processorNodeId || item.sourceNodeId !== expected.sourceNodeId || item.outputNodeId !== expected.outputNodeId || !identifier(item.modelKey, 240) || !/^[0-9a-f]{64}$/u.test(item.quoteHash) || !validTeamUpscalePricing(item.pricing, target.mediaTypes?.[index] || "image")) return false;
        total += item.pricing.points;
        if (!Number.isSafeInteger(total)) return false;
    }
    return total === quote.totalPoints;
}

function validateResult(session: TeamCanvasSession, intent: TeamUpscaleBatchIntent, result: TeamUpscaleBatchResult) {
    if (!result || typeof result.replayed !== "boolean" || result.points !== intent.points || !Array.isArray(result.charges) || result.charges.length !== intent.request.items.length) throw new Error("批量超分回执不完整，请核对原批次");
    const ids = new Set<string>(), tasks = new Set<string>();
    for (let index = 0; index < result.charges.length; index++) {
        const charge = result.charges[index], item = intent.request.items[index], expected = intent.expectedItems[index];
        if (!charge?.id || !charge.taskId || ids.has(charge.id) || tasks.has(charge.taskId) || charge.teamId !== intent.teamId || charge.memberId !== intent.memberId || charge.canvasId !== session.canvasId || charge.nodeId !== item.outputNodeId || charge.kind !== "upscale" || charge.modelKey !== expected.modelKey || charge.points !== expected.points || charge.rateRevision !== item.rateRevision || charge.canvasRevision !== intent.request.canvasRevision + index || !["reserved", "settled", "refunded"].includes(charge.status)) throw new Error("批量超分回执不一致，请核对原批次");
        ids.add(charge.id);
        tasks.add(charge.taskId);
    }
}

export function createTeamUpscaleBatchCoordinator(shared: UpscaleSharedCoordinator, deps: UpscaleBatchPorts = ports) {
    const makeGuard = (session: TeamCanvasSession, controls: TeamUpscaleControls) => () => {
        controls.signal?.throwIfAborted();
        controls.assertCurrent?.();
        deps.check(session);
        if (!session.auth.member.active || session.auth.member.role === "viewer") throw new Error("当前成员没有超分权限");
    };
    const clear = async (session: TeamCanvasSession, intent: TeamUpscaleBatchIntent, check: () => void, signal?: AbortSignal) => {
        check();
        const current = await readTeamUpscaleIntentUsing(session, deps, check);
        if (JSON.stringify(current) !== JSON.stringify(intent)) throw new Error("原批量超分记录已变化，请核对原批次");
        check();
        await deps.remove(teamUpscaleIntentKey(session), intent, check, signal);
        check();
    };
    const adopt = async (session: TeamCanvasSession, intent: TeamUpscaleBatchIntent, result: TeamUpscaleBatchResult, sync: (document: TeamCanvas, charges: TeamUpscaleCharge[]) => Promise<void>, check: () => void, signal?: AbortSignal) => {
        check();
        validateResult(session, intent, result);
        const document = await deps.canvas(session.auth.session, session.canvasId, signal);
        check();
        const canvasNodes = document.nodes;
        if (document.id !== session.canvasId || !Array.isArray(canvasNodes) || result.charges.some(charge => {
            const nodes = canvasNodes.filter(node => node.id === charge.nodeId);
            return nodes.length !== 1 || nodes[0].metadata?.taskId !== charge.taskId;
        })) throw new Error("批量超分回执尚未同步到画布，请核对原批次");
        await sync(document, result.charges);
        check();
        await clear(session, intent, check, signal);
    };
    const recover = async (session: TeamCanvasSession, intent: TeamUpscaleBatchIntent, sync: (document: TeamCanvas, charges: TeamUpscaleCharge[]) => Promise<void>, check: () => void, signal?: AbortSignal) => {
        try {
            check();
            const result = await deps.findBatch(session.auth.session, intent.request.operationId, signal);
            check();
            if (result?.replayed !== true) throw new Error("原批次回执不完整");
            await adopt(session, intent, result, sync, check, signal);
        } catch (cause) {
            throw new Error("原批量超分尚未确认，请继续查询原批次，暂勿重复提交", { cause });
        }
    };
    return {
        restore(session: TeamCanvasSession, sync: (document: TeamCanvas, charges: TeamUpscaleCharge[]) => Promise<void>, controls: TeamUpscaleControls = {}) {
            return shared.exclusive(session, async () => {
                const check = makeGuard(session, controls);
                check();
                const intent = await readTeamUpscaleIntentUsing(session, deps, check);
                if (!intent || intent.kind !== "batch") return false;
                await recover(session, intent, sync, check, controls.signal);
                return true;
            });
        },
        generate(session: TeamCanvasSession, input: TeamUpscaleControls & {
            prepare(): Promise<TeamUpscaleBatchTarget>;
            confirm(quote: TeamUpscaleBatchQuote): Promise<boolean>;
            unchanged(): boolean;
            sync(document: TeamCanvas, charges: TeamUpscaleCharge[]): Promise<void>;
        }) {
            return shared.exclusive(session, async () => {
                const check = makeGuard(session, input);
                check();
                const pending = await readTeamUpscaleIntentUsing(session, deps, check);
                if (pending?.kind !== "batch" && pending) throw new Error("原单项超分尚未确认，请先核对原操作");
                if (pending) { await recover(session, pending, input.sync, check, input.signal); return { recovered: true, submitted: false }; }
                await shared.assertNoOtherPending(session);
                check();
                const target = await input.prepare();
                check();
                if (!target || target.canvasId !== session.canvasId || !integer(target.revision, 1) || !validTeamUpscaleBatchItems(target.items) || (target.mediaTypes !== undefined && (!Array.isArray(target.mediaTypes) || target.mediaTypes.length !== target.items.length || target.mediaTypes.some(kind => kind !== "image" && kind !== "video")))) throw new Error("批量超分目标无效，请重新选择素材");
                const quote = await deps.quoteBatch(session.auth.session, target.canvasId, target.items, input.signal);
                check();
                if (!validQuote(quote, target)) throw new Error("批量超分积分报价不完整或画布已变化，请重新报价");
                const quoted = JSON.stringify(quote);
                if (!await input.confirm(quote)) return { recovered: false, submitted: false };
                check();
                if (JSON.stringify(quote) !== quoted || !input.unchanged()) throw new Error("画布或报价已变化，请重新报价");
                await shared.assertNoOtherPending(session);
                check();
                if (await readTeamUpscaleIntentUsing(session, deps, check) || !input.unchanged()) throw new Error("检测到未决操作或画布变化，请重新核对");
                const request: TeamUpscaleBatchRequest = { canvasId: target.canvasId, operationId: deps.createId(), canvasRevision: quote.canvasRevision, items: quote.items.map(item => ({ processorNodeId: item.processorNodeId, sourceNodeId: item.sourceNodeId, outputNodeId: item.outputNodeId, rateRevision: item.pricing.rateRevision, quoteHash: item.quoteHash })) };
                const intent: TeamUpscaleBatchIntent = { kind: "batch", teamId: session.auth.member.teamId, memberId: session.auth.member.id, request, points: quote.totalPoints, expectedItems: quote.items.map(item => ({ outputNodeId: item.outputNodeId, points: item.pricing.points, modelKey: item.modelKey })) };
                if (!validTeamUpscaleBatchIntent(intent, session)) throw new Error("批量超分操作标识无效，未提交");
                await deps.write(teamUpscaleIntentKey(session), intent);
                check();
                if (!input.unchanged()) { await clear(session, intent, check, input.signal); throw new Error("画布已变化，尚未提交批量超分，请重新报价"); }
                let result: TeamUpscaleBatchResult;
                try {
                    result = await deps.submitBatch(session.auth.session, request, input.signal);
                } catch (cause) {
                    check();
                    if (cause instanceof ApiError && (cause.status === 400 || (cause.status === 409 && cause.reason === "team_generation_changed"))) {
                        await clear(session, intent, check, input.signal);
                        throw cause;
                    }
                    throw new Error("批量超分提交状态尚未确认，请查询原批次，暂勿重复提交", { cause });
                }
                try {
                    check();
                    await adopt(session, intent, result, input.sync, check, input.signal);
                } catch (cause) {
                    throw new Error("批量超分回执尚未确认，请查询原批次，暂勿重复提交", { cause });
                }
                return { recovered: false, submitted: true };
            });
        },
    };
}
