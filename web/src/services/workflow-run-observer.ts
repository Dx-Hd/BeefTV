import { getWorkflowRun, waitWorkflowChanges, type WorkflowRun } from "./api/canvas-workflows";
import { ApiError } from "./api/request";

type Watch = { id: string; version?: number };
type Observer = {
    signal: AbortSignal;
    pending(): Watch[];
    apply(run: WorkflowRun): Promise<boolean>;
    failed(id: string, cause: unknown): void;
};

function delay(signal: AbortSignal) {
    if (signal.aborted) return;
    return new Promise<void>(resolve => {
        const finish = () => {
            clearTimeout(timer);
            signal.removeEventListener("abort", finish);
            resolve();
        };
        const timer = setTimeout(finish, 5_000);
        signal.addEventListener("abort", finish, { once: true });
    });
}

function distinct(items: Watch[]) {
    const unique = new Map<string, Watch>();
    for (const item of items) {
        const previous = unique.get(item.id);
        // 两个实例的应用进度不一致时，要求服务端返回完整的最新状态。
        unique.set(item.id, previous && previous.version !== item.version ? { id: item.id } : item);
    }
    return unique;
}

/** A page waits for changes to the versions it actually applied. A missing run
 * or a broken connection can only trigger reads, never a new submission. */
export async function observeWorkflowRuns({ signal, pending, apply, failed }: Observer) {
    const ids = [...distinct(pending()).keys()];
    const page = async (keys: string[]) => {
        while (!signal.aborted) {
            const latest = distinct(pending());
            const items = keys.flatMap(id => latest.get(id) ?? []);
            if (!items.length) return;
            const report = (id: string, cause: unknown) => {
                if (!signal.aborted) failed(id, cause);
            };
            let backoff = false;
            try {
                const started = Date.now();
                const response = await waitWorkflowChanges(items, signal);
                if (signal.aborted) return;
                if (!Array.isArray(response?.runs)) throw new Error("工作流运行状态不完整");
                // 代理提前结束等待或返回旧版本时，不能无间歇发起相同查询。
                if (!response.runs.length && Date.now() - started < 1000) backoff = true;
                for (const run of response.runs) {
                    if (signal.aborted) return;
                    if (!run?.id || !keys.includes(run.id) || !latest.has(run.id)) {
                        backoff = true;
                        continue;
                    }
                    const cursor = latest.get(run.id)?.version;
                    if (cursor != null && (run.version == null || run.version <= cursor)) {
                        backoff = true;
                        continue;
                    }
                    try { if (!await apply(run)) backoff = true; }
                    catch (cause) { report(run.id, cause); backoff = true; }
                }
            } catch (cause) {
                if (signal.aborted) return;
                backoff = true;
                if (cause instanceof ApiError && (cause.status === 404 || cause.status === 405)) {
                    // 一条运行记录已被删除时，不影响同一页的其他实例。
                    for (const { id } of items) {
                        if (signal.aborted) return;
                        try {
                            const run = await getWorkflowRun(id, { signal });
                            if (!signal.aborted && run.id === id) await apply(run);
                        } catch (error) { report(id, error); }
                    }
                } else for (const { id } of items) report(id, cause);
            }
            if (backoff) await delay(signal);
        }
    };
    const pages = [];
    for (let offset = 0; offset < ids.length; offset += 100) pages.push(page(ids.slice(offset, offset + 100)));
    await Promise.all(pages);
}
