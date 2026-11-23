import { getActiveUserScope } from "@/lib/user-scope";
import { assertCanvasSaveOwner, captureCanvasSaveOwner, type CanvasSaveOwner } from "@/services/canvas-backend-save-owner";
import { CanvasBackendSubmitPausedError, isCanvasSubmitControlError, setCanvasBackendSaveProgress } from "@/services/canvas-revision-conflict";

type CanvasSaveTimer = { timer: ReturnType<typeof setTimeout>; owner: CanvasSaveOwner };

type CanvasBackendSaveQueueOptions = {
    isDeleting: (id: string, scope: string) => boolean;
    commit: (id: string, owner: CanvasSaveOwner) => Promise<void>;
};

export function createCanvasBackendSaveQueue(options: CanvasBackendSaveQueueOptions) {
    const tails = new Map<string, Promise<void>>();
    const timers = new Map<string, CanvasSaveTimer>();
    const keyFor = (scope: string, id: string) => `${scope}\0${id}`;
    const publish = (id: string, scope: string, failed = false) => {
        const key = keyFor(scope, id);
        if (tails.has(key)) setCanvasBackendSaveProgress(id, scope, "saving");
        else if (timers.has(key)) setCanvasBackendSaveProgress(id, scope, "pending");
        else setCanvasBackendSaveProgress(id, scope, failed ? "error" : "done");
    };
    const sync = (id: string, owner = captureCanvasSaveOwner()): Promise<void> => {
        const scope = owner.team ? owner.scope : getActiveUserScope();
        const key = keyFor(scope, id);
        const existing = timers.get(key);
        if (existing) {
            clearTimeout(existing.timer);
            timers.delete(key);
        }
        const previous = tails.get(key) || Promise.resolve();
        const next = previous.catch(() => undefined).then(async () => {
            assertCanvasSaveOwner(owner, id);
            if (options.isDeleting(id, scope)) throw new CanvasBackendSubmitPausedError("画布正在删除，未提交");
            await options.commit(id, owner);
        });
        const tail = next.finally(() => {
            if (tails.get(key) === tail) tails.delete(key);
        });
        tails.set(key, tail);
        publish(id, scope);
        void tail.then(() => publish(id, scope), () => publish(id, scope, true));
        return tail;
    };
    return {
        sync,
        pending(id: string, scope: string) {
            const key = keyFor(scope, id);
            return tails.has(key) || timers.has(key);
        },
        schedule(id: string) {
            const owner = captureCanvasSaveOwner();
            const scope = owner.scope;
            const key = keyFor(scope, id);
            if (options.isDeleting(id, scope)) return;
            const existing = timers.get(key);
            if (existing) clearTimeout(existing.timer);
            const timer = setTimeout(() => {
                timers.delete(key);
                if (options.isDeleting(id, scope)) {
                    publish(id, scope, true);
                    return;
                }
                void sync(id, owner).catch((error) => {
                    if (isCanvasSubmitControlError(error) || (error instanceof Error && error.name === "AbortError")) return;
                    console.error("画布后端持久化失败，等待下次编辑重试", { id, error });
                });
            }, 500);
            timers.set(key, { timer, owner });
            publish(id, scope);
        },
        async flush() {
            const scope = getActiveUserScope();
            const prefix = `${scope}\0`;
            for (const [key, entry] of [...timers.entries()]) {
                if (!key.startsWith(prefix)) continue;
                clearTimeout(entry.timer);
                timers.delete(key);
                const id = key.slice(prefix.length);
                if (options.isDeleting(id, scope)) {
                    publish(id, scope, true);
                    continue;
                }
                void sync(id, entry.owner).catch(() => undefined);
            }
            const pending = [...tails.entries()].filter(([key]) => key.startsWith(prefix)).map(([, tail]) => tail);
            if (pending.length) {
                const results = await Promise.allSettled(pending);
                const failed = results.find((result) => result.status === "rejected");
                if (failed?.status === "rejected" && !isCanvasSubmitControlError(failed.reason)) throw failed.reason;
            }
        },
        async waitForIdle(id: string, scope: string) {
            const key = keyFor(scope, id);
            const timer = timers.get(key);
            if (timer) {
                clearTimeout(timer.timer);
                timers.delete(key);
            }
            const tail = tails.get(key);
            if (tail) await tail.catch(() => undefined);
            if (timer) publish(id, scope, true);
        },
        reset() {
            for (const entry of timers.values()) clearTimeout(entry.timer);
            timers.clear();
            tails.clear();
        },
    };
}
