import type { GenerationTask } from "./task-center";

type GenerationTaskSubscriptionDependencies = {
    queryTask(id: string, options?: { signal: AbortSignal }): Promise<GenerationTask>;
    waitTask(id: string, options?: { signal?: AbortSignal; initialTask?: GenerationTask; onTaskUpdate?: (task: GenerationTask) => void }): Promise<GenerationTask>;
    notifyTaskChanged?: (task: GenerationTask) => void;
};

export function createGenerationTaskSubscriptionService(dependencies: GenerationTaskSubscriptionDependencies) {
    type Entry = {
        listeners: Set<(task: GenerationTask) => void>;
        latest?: GenerationTask;
        observation?: Promise<void>;
        controller: AbortController;
    };
    const entries = new Map<string, Entry>();
    const publish = (entry: Entry, task: GenerationTask) => {
        if (entry.controller.signal.aborted || entry.latest === task) return;
        entry.latest = task;
        for (const listener of entry.listeners) listener(task);
        // Auxiliary broadcast failures must never prevent direct subscribers
        // from receiving a durable task update.
        try {
            if (dependencies.notifyTaskChanged) dependencies.notifyTaskChanged(task);
            else if (typeof window !== "undefined" && typeof window.dispatchEvent === "function") {
                window.dispatchEvent(new CustomEvent("canvas:task-updated", { detail: { task } }));
            }
        } catch (error) {
            console.warn("生成任务的辅助通知失败，本地订阅者已正常更新", { taskId: task.id, error });
        }
    };
    const observe = (id: string, entry: Entry) => {
        if (entry.observation) return entry.observation;
        const observation = (async () => {
            const { signal } = entry.controller;
            const initial = await dependencies.queryTask(id, { signal });
            if (signal.aborted) return;
            publish(entry, initial);
            if (initial.status === "succeeded" || initial.status === "failed" || initial.status === "cancelled") return;
            const terminal = await dependencies.waitTask(id, {
                signal,
                initialTask: initial,
                onTaskUpdate: (task) => publish(entry, task),
            });
            publish(entry, terminal);
        })().catch((error) => {
            if (entry.controller.signal.aborted) return;
            // 观察失败不能永久占住 entry，否则页面重新订阅时也不会再查询任务。
            // Only clear this attempt: a newer subscriber may already have
            // installed its replacement while this rejection was settling.
            if (entry.observation === observation) entry.observation = undefined;
            console.warn("生成任务观察中断，后续订阅将重新建立连接", { taskId: id, error });
        });
        entry.observation = observation;
        return observation;
    };
    return {
        subscribe(ids: readonly string[], listener: (task: GenerationTask) => void) {
            const notify = (task: GenerationTask) => listener(task);
            const uniqueIds = [...new Set(ids)];
            for (const id of uniqueIds) {
                const entry = entries.get(id) ?? { listeners: new Set<(task: GenerationTask) => void>(), controller: new AbortController() };
                entries.set(id, entry);
                entry.listeners.add(notify);
                if (entry.latest) listener(entry.latest);
                const activeObservation = observe(id, entry);
                // A subscriber can arrive after an observation has rejected but
                // before its catch handler clears the shared promise. Hand off
                // once that promise settles so this live subscriber cannot be
                // stranded in that narrow cleanup window.
                void activeObservation?.then(() => {
                    if (entry.listeners.has(notify) && !entry.observation) observe(id, entry);
                });
            }
            return () => {
                for (const id of uniqueIds) {
                    const entry = entries.get(id);
                    if (!entry?.listeners.delete(notify) || entry.listeners.size) continue;
                    // 同一个渲染周期内切换消费者仍共享原观察；最后一个离开后只停止读取。
                    queueMicrotask(() => {
                        if (!entry.listeners.size && entries.get(id) === entry) {
                            entries.delete(id);
                            entry.controller.abort();
                        }
                    });
                }
            };
        },
    };
}
