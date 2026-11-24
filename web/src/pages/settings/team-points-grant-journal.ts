import type { GrantAdjustment } from "@/services/api/team-ledger";

export type PendingGrant = { teamId: string; operationId: string; amount: number; expectedBalance?: number; adjustment?: GrantAdjustment };

type GrantStore = {
    getItem<T>(key: string): Promise<T | null>;
    setItem<T>(key: string, value: T): Promise<T>;
    removeItem(key: string): Promise<void>;
    keys(): Promise<string[]>;
};

function validGrant(value: unknown): value is PendingGrant {
    if (!value || typeof value !== "object") return false;
    const grant = value as Partial<PendingGrant>;
    if (grant.expectedBalance !== undefined && (!Number.isSafeInteger(grant.expectedBalance) || grant.expectedBalance < 0)) return false;
    if (grant.adjustment !== undefined) {
        const a = grant.adjustment;
        if (!a || typeof a.sourceEventId !== "string" || !a.sourceEventId || !Number.isSafeInteger(a.expectedTotal) || a.expectedTotal < 0 || !Number.isSafeInteger(a.correctedTotal) || a.correctedTotal < 0 || Math.abs(a.correctedTotal - a.expectedTotal) !== grant.amount || typeof a.reason !== "string" || !a.reason.trim()) return false;
    }
    return typeof grant.teamId === "string" && !!grant.teamId && typeof grant.operationId === "string" && !!grant.operationId && Number.isSafeInteger(grant.amount) && (grant.amount || 0) > 0;
}

function sameGrant(left: PendingGrant, right: PendingGrant) {
    return left.teamId === right.teamId && left.operationId === right.operationId && left.amount === right.amount && left.expectedBalance === right.expectedBalance
        && left.adjustment?.sourceEventId === right.adjustment?.sourceEventId && left.adjustment?.expectedTotal === right.adjustment?.expectedTotal
        && left.adjustment?.correctedTotal === right.adjustment?.correctedTotal && left.adjustment?.reason === right.adjustment?.reason;
}

function operationKey(base: string, operationId: string) {
    return `${base}:operation:${encodeURIComponent(operationId)}`;
}

function legacyResolutionKey(base: string, operationId: string) {
    return `${base}:legacy-resolved:${encodeURIComponent(operationId)}`;
}

export async function listPendingGrants(store: GrantStore, base: string): Promise<PendingGrant[]> {
    const prefix = `${base}:operation:`;
    const keys = (await store.keys()).filter((key) => key.startsWith(prefix)).sort();
    keys.unshift(base);
    const grants = new Map<string, PendingGrant>();
    for (const key of keys) {
        const value = await store.getItem<unknown>(key);
        if (value === null) continue;
        if (!validGrant(value) || (key !== base && key !== operationKey(base, value.operationId))) throw new Error("积分操作记录无效，请联系管理员核对。");
        if (key === base) {
            const resolution = await store.getItem<unknown>(legacyResolutionKey(base, value.operationId));
            if (resolution !== null) {
                if (!validGrant(resolution) || !sameGrant(resolution, value)) throw new Error("积分操作记录存在冲突，请联系管理员核对。");
                continue;
            }
        }
        const previous = grants.get(value.operationId);
        if (previous && !sameGrant(previous, value)) throw new Error("积分操作记录存在冲突，请联系管理员核对。");
        if (!previous) grants.set(value.operationId, value);
    }
    return [...grants.values()];
}

export async function savePendingGrant(store: GrantStore, base: string, grant: PendingGrant): Promise<void> {
    if (!validGrant(grant)) throw new Error("积分操作记录无效，请联系管理员核对。");
    const key = operationKey(base, grant.operationId);
    const existing = await store.getItem<unknown>(key);
    if (existing !== null && (!validGrant(existing) || !sameGrant(existing, grant))) throw new Error("积分操作记录存在冲突，请联系管理员核对。");
    if (existing === null) await store.setItem(key, grant);
    const saved = await store.getItem<unknown>(key);
    if (!validGrant(saved) || !sameGrant(saved, grant)) throw new Error("积分操作记录未能保存，请检查本地存储。");
}

export async function removePendingGrant(store: GrantStore, base: string, grant: PendingGrant): Promise<void> {
    const key = operationKey(base, grant.operationId);
    const current = await store.getItem<unknown>(key);
    if (current !== null && (!validGrant(current) || !sameGrant(current, grant))) throw new Error("积分操作记录存在冲突，请联系管理员核对。");
    if (current !== null) await store.removeItem(key);
    const legacy = await store.getItem<unknown>(base);
    if (legacy !== null && validGrant(legacy) && sameGrant(legacy, grant)) {
        // An older window can still write this key without taking our lock. Leave
        // it intact and remember only this operation's completed disposition.
        const resolution = legacyResolutionKey(base, grant.operationId);
        const previous = await store.getItem<unknown>(resolution);
        if (previous !== null && (!validGrant(previous) || !sameGrant(previous, grant))) throw new Error("积分操作记录存在冲突，请联系管理员核对。");
        if (previous === null) await store.setItem(resolution, grant);
        const saved = await store.getItem<unknown>(resolution);
        if (!validGrant(saved) || !sameGrant(saved, grant)) throw new Error("积分操作记录未能保存，请检查本地存储。");
    }
}
