import type { StateStorage } from "zustand/middleware";
import { ART_CRITIQUE_SCHEMA_VERSION, type ArtCritiqueNodeState, type ArtCritiqueReport } from "@/lib/art-critique/contracts";
import { localForageStorageForScope } from "@/lib/localforage-storage";
import { onStorageNamespaceChange } from "@/lib/user-scope";
import { applyTeamArtCritique, getActiveTeamArtCritique, teamArtCritiqueTransport, type TeamArtCritiqueDelivery } from "@/services/api/team-art-critique";
import { executeTeamArtCritique, type TeamArtCritiqueJournal, type TeamArtCritiqueTransport } from "@/services/team-art-critique-execution";
import { assertArtCritiqueOwner, captureArtCritiqueOwner, type ArtCritiqueOwner } from "@/services/team-art-critique-scope";
import type { TeamCanvasSession } from "@/services/team-canvas-session";

export type TeamArtCritiqueDeliveryReceipt = { runId: string; canvasId: string; nodeId: string; revision: number; replayed: boolean };

export type TeamArtCritiqueDeliveryJournal = {
    load: (session: TeamCanvasSession, nodeId: string) => Promise<TeamArtCritiqueDelivery | null>;
    save: (session: TeamCanvasSession, delivery: TeamArtCritiqueDelivery) => Promise<void>;
    acknowledge: (session: TeamCanvasSession, nodeId: string, runId: string) => Promise<void>;
};

function deliveryKey(session: TeamCanvasSession, nodeId: string) {
    return `team-art-critique-delivery:${JSON.stringify([session.auth.member.teamId, session.auth.member.id, session.canvasId, nodeId])}`;
}

const deliveryWrites = new Map<string, Promise<void>>();
const acknowledgedDeliveries = new WeakMap<TeamCanvasSession, Map<string, { epoch: number; encoded: string }>>();

async function withDeliveryLock<T>(owner: ArtCritiqueOwner, nodeId: string, work: () => Promise<T>): Promise<T> {
    const key = JSON.stringify([owner.scope, deliveryKey(owner.session, nodeId)]);
    const previous = deliveryWrites.get(key) ?? Promise.resolve();
    let release!: () => void;
    const gate = new Promise<void>(resolve => { release = resolve; });
    const pending = previous.catch(() => undefined).then(() => gate);
    deliveryWrites.set(key, pending);
    try {
        await previous.catch(() => undefined);
        assertArtCritiqueOwner(owner);
        if (typeof window === "undefined") return await work();
        if (!navigator.locks) throw new Error("当前环境无法安全锁定批改交付记录，请检查浏览器存储权限");
        return await navigator.locks.request(`team-art-critique-delivery:${key}`, async () => {
            assertArtCritiqueOwner(owner);
            return work();
        });
    } finally {
        release();
        if (deliveryWrites.get(key) === pending) deliveryWrites.delete(key);
    }
}

export function teamArtCritiqueDeliveryStorage(storageForScope: (scope: string) => StateStorage = localForageStorageForScope): TeamArtCritiqueDeliveryJournal {
    const read = async (owner: ArtCritiqueOwner, nodeId: string) => {
        const key = deliveryKey(owner.session, nodeId);
        const raw = await storageForScope(owner.scope).getItem(key);
        assertArtCritiqueOwner(owner);
        if (raw === null) return null;
        let value: unknown;
        try { value = JSON.parse(raw); } catch { throw new Error("批改交付记录无效，请先核对原操作"); }
        if (!value || typeof value !== "object") throw new Error("批改交付记录无效，请先核对原操作");
        const item = value as Partial<TeamArtCritiqueDelivery>;
        if (item.canvasId !== owner.session.canvasId || item.nodeId !== nodeId || typeof item.runId !== "string" || !item.runId || typeof item.sourceNodeId !== "string" || !item.sourceNodeId || typeof item.resourceId !== "string" || !item.resourceId || typeof item.contentSha256 !== "string" || !/^[a-f0-9]{64}$/.test(item.contentSha256) || !Number.isSafeInteger(item.canvasRevision) || !item.canvasRevision || item.canvasRevision < 1 || !item.state || item.state.status !== "completed" || item.state.lastRunId !== item.runId || !item.state.report) throw new Error("批改交付记录无效，请先核对原操作");
        return { delivery: item as TeamArtCritiqueDelivery, encoded: raw };
    };
    const acknowledged = (owner: ArtCritiqueOwner, nodeId: string, encoded: string) => {
        const item = acknowledgedDeliveries.get(owner.session)?.get(deliveryKey(owner.session, nodeId));
        return item?.epoch === owner.epoch && item.encoded === encoded;
    };
    return {
        async load(session, nodeId) {
            const owner = captureArtCritiqueOwner(session);
            return withDeliveryLock(owner, nodeId, async () => {
                const previous = await read(owner, nodeId);
                return previous && !acknowledged(owner, nodeId, previous.encoded) ? previous.delivery : null;
            });
        },
        async save(session, delivery) {
            const owner = captureArtCritiqueOwner(session);
            await withDeliveryLock(owner, delivery.nodeId, async () => {
                const previous = await read(owner, delivery.nodeId);
                const encoded = JSON.stringify(delivery);
                if (previous && previous.encoded !== encoded && !acknowledged(owner, delivery.nodeId, previous.encoded)) throw new Error("已有未核对的批改交付，请先恢复原操作");
                assertArtCritiqueOwner(owner);
                const storage = storageForScope(owner.scope);
                await storage.setItem(deliveryKey(session, delivery.nodeId), encoded);
                assertArtCritiqueOwner(owner);
                if (await storage.getItem(deliveryKey(session, delivery.nodeId)) !== encoded) throw new Error("无法保存批改交付记录");
                assertArtCritiqueOwner(owner);
            });
        },
        async acknowledge(session, nodeId, runId) {
            const owner = captureArtCritiqueOwner(session);
            await withDeliveryLock(owner, nodeId, async () => {
                const previous = await read(owner, nodeId);
                if (!previous || previous.delivery.runId !== runId || acknowledged(owner, nodeId, previous.encoded)) throw new Error("批改交付记录已变化");
                assertArtCritiqueOwner(owner);
                let items = acknowledgedDeliveries.get(session);
                if (!items) { items = new Map(); acknowledgedDeliveries.set(session, items); }
                items.set(deliveryKey(session, nodeId), { epoch: owner.epoch, encoded: previous.encoded });
            });
        },
    };
}

function checkDeliveryReceipt(delivery: TeamArtCritiqueDelivery, receipt: TeamArtCritiqueDeliveryReceipt) {
    if (receipt.runId !== delivery.runId || receipt.canvasId !== delivery.canvasId || receipt.nodeId !== delivery.nodeId || receipt.revision !== delivery.canvasRevision + 1) throw new Error("批改交付回执不匹配，请核对原操作");
}

export async function recoverTeamArtCritiqueDelivery(session: TeamCanvasSession, nodeId: string, journal: TeamArtCritiqueDeliveryJournal, signal?: AbortSignal) {
    const owner = captureArtCritiqueOwner(session);
    const controller = new AbortController();
    const abort = () => controller.abort();
    const stopWatching = onStorageNamespaceChange(abort);
    signal?.addEventListener("abort", abort, { once: true });
    if (signal?.aborted) abort();
    try {
        const delivery = await journal.load(session, nodeId);
        assertArtCritiqueOwner(owner);
        if (!delivery) return null;
        controller.signal.throwIfAborted();
        const receipt = await applyTeamArtCritique(session, delivery, controller.signal);
        assertArtCritiqueOwner(owner);
        checkDeliveryReceipt(delivery, receipt);
        return { delivery, receipt };
    } finally {
        stopWatching();
        signal?.removeEventListener("abort", abort);
    }
}

export async function runTeamArtCritiqueAndApply(input: Omit<Parameters<typeof executeTeamArtCritique>[0], "transport" | "journal" | "onSourceBound"> & {
    stageJournal: TeamArtCritiqueJournal;
    deliveryJournal: TeamArtCritiqueDeliveryJournal;
    transport?: TeamArtCritiqueTransport;
    onSourceBound?: Parameters<typeof executeTeamArtCritique>[0]["onSourceBound"];
}): Promise<{ report: ArtCritiqueReport; receipt: TeamArtCritiqueDeliveryReceipt }> {
    const owner = captureArtCritiqueOwner(input.session);
    const pending = await input.deliveryJournal.load(input.session, input.nodeId);
    assertArtCritiqueOwner(owner);
    if (pending) {
        if (pending.runId !== input.runId) throw new Error("已有未核对的批改交付，请先恢复原操作");
        const recovered = await recoverTeamArtCritiqueDelivery(input.session, input.nodeId, input.deliveryJournal, input.signal);
        if (!recovered || !recovered.delivery.state.report) throw new Error("原批改交付记录无效");
        return { report: recovered.delivery.state.report, receipt: recovered.receipt };
    }
    const active = await getActiveTeamArtCritique(input.session, input.nodeId, input.signal);
    assertArtCritiqueOwner(owner);
    if (active.state !== "missing" && active.runId !== input.runId) throw new Error("该节点已有未完成的批改，请先恢复原操作");
    let source: { resourceId: string; contentSha256: string; canvasRevision: number; configRevision: number } | undefined;
    const report = await executeTeamArtCritique({ ...input, transport: input.transport ?? teamArtCritiqueTransport, journal: input.stageJournal, onSourceBound: value => { source = value; input.onSourceBound?.(value); } });
    assertArtCritiqueOwner(owner);
    if (input.signal.aborted || !source) throw new DOMException("批改已停止或素材未确认", "AbortError");
    const state: ArtCritiqueNodeState = { schemaVersion: ART_CRITIQUE_SCHEMA_VERSION, status: "completed", sourceNodeId: input.sourceNodeId, sourceFingerprint: input.sourceFingerprint, lastRunId: input.runId, lastRunModel: input.modelKey, analysisStage: "completed", report, updatedAt: new Date().toISOString() };
    const delivery: TeamArtCritiqueDelivery = { runId: input.runId, canvasId: input.session.canvasId, canvasRevision: input.canvasRevision, nodeId: input.nodeId, sourceNodeId: input.sourceNodeId, resourceId: source.resourceId, contentSha256: source.contentSha256, state };
    await input.deliveryJournal.save(input.session, delivery);
    assertArtCritiqueOwner(owner);
    if (input.signal.aborted) throw new DOMException("批改已停止", "AbortError");
    const receipt = await applyTeamArtCritique(input.session, delivery, input.signal);
    assertArtCritiqueOwner(owner);
    checkDeliveryReceipt(delivery, receipt);
    return { report, receipt };
}
