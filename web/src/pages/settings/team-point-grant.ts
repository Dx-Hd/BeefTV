import { APP_STATE_STORE_NAME, localForageInstance } from "@/lib/localforage-storage";
import { ApiError } from "@/services/api/request";
import { listPendingGrants, removePendingGrant, savePendingGrant, type PendingGrant } from "./team-points-grant-journal";

const grantJournal = localForageInstance(APP_STATE_STORE_NAME);

async function withGrantLock<T>(key: string, action: () => Promise<T>): Promise<T> {
    if (!navigator.locks) throw new Error("当前浏览器不支持安全积分操作锁。");
    return navigator.locks.request(`team-points-grant:${key}`, action);
}

export function pendingTeamGrants(key: string) {
    return withGrantLock(key, () => listPendingGrants(grantJournal, key));
}

export async function submitTeamGrant(key: string, attempt: PendingGrant, retry: boolean, send: (grant: PendingGrant) => Promise<unknown>, adopt: (next?: PendingGrant) => void) {
    await withGrantLock(key, async () => {
        const outstanding = await listPendingGrants(grantJournal, key);
        if (!retry && outstanding.length) {
            adopt(outstanding[0]);
            throw new Error("另一个窗口有未确认的积分发放，请先核对原操作。");
        }
        await savePendingGrant(grantJournal, key, attempt);
        adopt(attempt);
        try {
            await send(attempt);
        } catch (cause) {
            if (!retry && cause instanceof ApiError && [400, 403].includes(cause.status || 0)) {
                await removePendingGrant(grantJournal, key, attempt);
                adopt((await listPendingGrants(grantJournal, key))[0]);
            }
            throw cause;
        }
        await removePendingGrant(grantJournal, key, attempt);
        adopt((await listPendingGrants(grantJournal, key))[0]);
    });
}
