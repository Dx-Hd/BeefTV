import { expect, spyOn, test } from "bun:test";
import { ApiError, http } from "@/services/api/request";
import { createCanvasBatchAdmission } from "@/services/canvas-batch-admission";
import { observeCanvasBatch, type BatchChanges, type TaskBatch } from "@/services/api/canvas-task-batches";
import type { GenerationTask } from "@/services/api/task-center";

const batch: TaskBatch = { id: "batch-id", projectId: "scene", sourceNodeId: "script", revision: 1, concurrency: 2, state: "running" };
function result(i: number, status: GenerationTask["status"] = "succeeded"): GenerationTask {
    return { id: "task-" + i, clientOperationId: "batch:approved:" + i, clientContext: { nodeId: "image-" + i }, projectId: batch.projectId,
        type: "canvas_image", status, prompt: "scene " + i, createdAt: "date", updatedAt: status + i, attempts: 1 };
}
function change(tasks: GenerationTask[], more = false): BatchChanges {
    return { batch, tasks, total: tasks.length, more, links: tasks.map(task => ({ itemId: task.id, taskId: task.id, targetId: task.clientContext!.nodeId!,
        nodeId: task.clientContext!.nodeId!, updatedAt: task.updatedAt })) };
}
const prepare = async (queue: ReturnType<typeof createCanvasBatchAdmission>, index: number) => {
    const nodeId = "image-" + index;
    const slot = queue.item("row-"+index, nodeId);
    const operationId = result(index).clientOperationId!;
    await slot.plan({ sourceNodeId: nodeId, submissions: [{ operationId }] });
    await slot.dispatch.prepareTarget({ projectId: batch.projectId, nodeId, clientOperationId: operationId });
    const promise = slot.dispatch.dependencies.createTask({ projectId: batch.projectId, prompt: "scene "+index, input: { metadata: { clientOperationId: operationId, nodeId } } });
    await slot.ready;
    return { promise };
};

test("100 个任务先完整保存一次，收到逆序回执仍只绑定各自目标", async () => {
    const calls: string[] = [];
    const queue = createCanvasBatchAdmission(batch, () => true, () => {}, {
        save: async () => { calls.push("save"); },
        submit: async (_, items) => {
            calls.push("submit:"+items.length);
            return { batch, tasks: items.map((_, i) => result(i, "queued")).reverse() };
        },
    });
    const items = await Promise.all(Array.from({length:100},(_,i) => prepare(queue, i)));
    expect(calls).toEqual([]);
    expect(await queue.release()).toBe(100);
    expect(calls).toEqual(["save","submit:100"]);
    expect((await Promise.all(items.map(i => i.promise))).map(t => t.id)).toEqual(items.map((_,i) => "task-"+i));
});

test("保存屏障拒绝和切换画布都不能触发模型入队", async () => {
    for (const denied of [true,false]) {
        let current = true, sent = 0;
        const queue = createCanvasBatchAdmission(batch, () => current, () => {}, {
            save: async () => {
                if (denied) throw new Error("草稿未保存");
                current = false;
            },
            submit: async () => { sent++; return {batch,tasks:[]}; },
        });
        const entry = await prepare(queue, 1);
        const failure = entry.promise.catch(error => error);
        expect(await queue.release()).toBe(0);
        expect((await failure).status).toBe(409);
        expect(sent).toBe(0);
    }
});

test("只有明确的受理前错误可以移出一镜，断线不会拆分重发", async () => {
    const calls: string[][] = [];
    const queue = createCanvasBatchAdmission(batch, () => true, () => {}, {
        save: async () => {},
        submit: async (_, items) => {
            calls.push(items.map(item => item.itemId));
            if (calls.length === 1) throw new ApiError("需要替换引用", { status: 400, reason: "reference_media_requires_url", details: {batchItemIndex:1} });
            throw new TypeError("offline");
        },
    });
    const items = await Promise.all([0,1,2].map(i => prepare(queue,i)));
    const failures = Promise.all(items.map(item => item.promise.catch(error => error)));
    expect(await queue.release()).toBe(0);
    expect(calls).toEqual([["row-0","row-1","row-2"],["row-0","row-2"]]);
    expect((await failures)[1].reason).toBe("reference_media_requires_url");
});

test("一次长轮询分发 100 镜，只追踪第 100 镜，旧查询不能拒绝新到的回执", async () => {
    const reads: [number,number][] = [];
    let answer!: (reply: BatchChanges) => void;
    const watch = observeCanvasBatch(batch, () => {}, async (_key,_revision,known,wait) => {
        reads.push([known.size,wait]);
        if (reads.length===1) return change(Array.from({length:100},(_,i)=>result(i,i===99 ? "running" : "succeeded")));
        if (reads.length===2) return new Promise<BatchChanges>(resolve => { answer = resolve; });
        return change([result(100)]);
    });
    const all = Array.from({length:100},(_,i) => watch({id:result(i).id}));
    await Promise.all(all.slice(0,99));
    const late = watch({id:result(100).id});
    answer(change([result(99)]));
    expect((await all[99]).status).toBe("succeeded");
    expect((await late).id).toBe("task-100");
    expect(reads).toEqual([[0,0],[100,12000],[100,0]]);
});

test("完整页之后仅传游标，服务重启从分页回执恢复，未重复提交生成", async () => {
    const requests: any[] = [];
    const post = spyOn(http, "post").mockImplementation(async (url, data) => {
        expect(url).toBe("/task-batches/batch-id/changes");
        requests.push(data);
        if (requests.length === 1) return { ...change([result(1, "running"), result(2)]), cursor: "watch-1" };
        if (requests.length === 2) return { ...change([result(2)], true), cursorReset: true };
        return { ...change([result(1)]), cursor: "watch-2" };
    });
    try {
        const watch = observeCanvasBatch(batch, () => {});
        const [a,b] = await Promise.all([watch({id:"task-1"}),watch({id:"task-2"})]);
        expect([a.id,b.id]).toEqual(["task-1","task-2"]);
        expect(requests).toEqual([
            {projectId:"scene",revision:0,known:{},waitMs:0},
            {projectId:"scene",revision:1,cursor:"watch-1",waitMs:12000},
            {projectId:"scene",revision:1,known:{"task-2":"succeeded2"},waitMs:0},
        ]);
    } finally { post.mockRestore(); }
});

test("按操作号迟到的订阅不能清除正在等待的原任务回执", async () => {
    const cursors: Array<string | undefined> = [];
    let answer!: (reply: BatchChanges) => void;
    const watch = observeCanvasBatch(batch, () => {}, async (_key, _revision, _known, _wait, _signal, cursor) => {
        cursors.push(cursor);
        if (cursors.length === 1) return { ...change([result(1, "running"), result(2)]), cursor: "first" };
        if (cursors.length === 2) return new Promise<BatchChanges>(resolve => { answer = resolve; });
        return change([result(1),result(3)]);
    });
    const original = watch({id:"task-1"});
    await watch({id:"task-2"});
    const late = watch({operation:result(3).clientOperationId});
    answer({ ...change([]), cursor:"expired-subscription" });
    expect((await original).id).toBe("task-1");
    expect((await late).id).toBe("task-3");
    expect(cursors).toEqual([undefined, "first", undefined]);
});

test("原操作号恢复跨页，不采纳错误工作区或其他目标的回执", async () => {
    let step=0;
    const watch = observeCanvasBatch(batch, () => {}, async () => ++step===1 ? change([result(1)],true) : change([result(2)]));
    expect((await watch({operation:result(2).clientOperationId})).id).toBe("task-2");
    expect(step).toBe(2);
    const wrong = observeCanvasBatch(batch, () => {}, async () => change([{...result(1),projectId:"elsewhere"}]));
    await expect(wrong({id:"task-1"})).rejects.toThrow("原节点");
    const moved = observeCanvasBatch(batch, () => {}, async () => change([result(2)]));
    await expect(moved({id:"task-2",operation:"other-operation"})).rejects.toThrow("操作号");
});

test("关闭最后一个消费者只结束监听，不取消服务端任务", async () => {
    let aborted = 0;
    const watch=observeCanvasBatch(batch,()=>{},async (_key,_revision,_known,_wait,signal) => new Promise<BatchChanges>((_,reject) => {
        signal!.addEventListener("abort",()=>{aborted++;reject(new Error("aborted"));},{once:true});
    }));
    const first=new AbortController(), second=new AbortController();
    const a=watch({id:"task-1"},{signal:first.signal}).catch(e=>e.name);
    const b=watch({id:"task-2"},{signal:second.signal}).catch(e=>e.name);
    await Promise.resolve();
    first.abort();
    expect(await a).toBe("AbortError");
    expect(aborted).toBe(0);
    second.abort();
    expect(await b).toBe("AbortError");
    expect(aborted).toBe(1);
});
