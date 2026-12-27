import { afterEach, expect, test } from "bun:test";
import { ApiError, apiClient } from "@/services/api/request";
import { ResourceUploadError, uploadResourceFile } from "@/services/api/resources";
import { useOperationProgress } from "@/stores/use-operation-progress";

const original = apiClient.defaults.adapter;
const size = 51 << 20;
const block = new Uint8Array(1 << 20);
const file = () => new File(Array.from({ length: 51 }, () => block), "stable.mp4", { type: "video/mp4" });
const session = { uploadId: "resume", chunkCount: 7, chunkSize: 8 << 20 };
const result = { resource: { id: "confirmed", status: "ready", kind: "video", size } };

afterEach(() => {
    apiClient.defaults.adapter = original;
    useOperationProgress.setState({ entries: {} });
});

test("分片和合并使用独立长超时，丢失合并回执后只查询原会话", async () => {
    const keys: string[] = [];
    const sent: number[] = [];
    const timeouts: number[] = [];
    let completes = 0;
    apiClient.defaults.adapter = async (config) => {
        let data: unknown;
        if (config.url === "/resources/uploads") {
            keys.push(String(config.headers.get("X-Idempotency-Key")));
            data = { ...session, received: [...sent] };
        } else if (config.url?.endsWith("/complete")) {
            timeouts.push(config.timeout!);
            expect(Object.values(useOperationProgress.getState().entries)[0]?.cancel).toBeUndefined();
            if (++completes === 1) throw new ApiError("丢失回执", { status: 502, retryAfterMs: 1 });
            data = result;
        } else {
            const index = Number(config.url!.split("/").at(-1));
            timeouts.push(config.timeout!);
            sent.push(index);
            data = { index };
        }
        return { config, status: 200, statusText: "OK", headers: {}, data: { code: 0, data } };
    };
    expect((await uploadResourceFile(file(), "video")).id).toBe("confirmed");
    expect(completes).toBe(2);
    expect(sent).toEqual([0, 1, 2, 3, 4, 5, 6]);
    expect(keys).toHaveLength(2);
    expect(keys[0]).toBe(keys[1]);
    expect(timeouts.every((ms) => ms >= 180_000)).toBe(true);
});

test("暂时断网耗尽重试次数后，同一文件继续用原上传身份跳过已接收片", async () => {
    const keys: string[] = [];
    const sent: number[] = [];
    let offline = true;
    apiClient.defaults.adapter = async (config) => {
        let data: unknown;
        if (config.url === "/resources/uploads") {
            keys.push(String(config.headers.get("X-Idempotency-Key")));
            data = { ...session, received: [...sent] };
        } else if (config.url?.endsWith("/complete")) data = result;
        else {
            const index = Number(config.url!.split("/").at(-1));
            if (index > 0 && offline) throw new ApiError("断网", { retryAfterMs: 1 });
            sent.push(index);
            data = { index };
        }
        return { config, status: 200, statusText: "OK", headers: {}, data: { code: 0, data } };
    };
    const source = file();
    await expect(uploadResourceFile(source, "video")).rejects.toBeInstanceOf(ResourceUploadError);
    expect(sent).toEqual([0]);
    offline = false;
    expect((await uploadResourceFile(source, "video")).id).toBe("confirmed");
    expect(new Set(keys).size).toBe(1);
    expect(sent).toEqual([0, 1, 2, 3, 4, 5, 6]);
});

for (const issue of ["forbidden", "invalid receipt", "bad part", "wrong size"]) {
    test("强校验失败不自动重试或转成本地草稿 " + issue, async () => {
        const called: string[] = [];
        apiClient.defaults.adapter = async (config) => {
            called.push(config.url!);
            if (issue === "forbidden") throw new ApiError("无权限", { status: 403 });
            let data: unknown;
            if (config.url === "/resources/uploads") {
                data = issue === "invalid receipt" ? { ...session, received: [-1] }
                    : issue === "wrong size" ? { ...session, received: [0, 1, 2, 3, 4, 5, 6] } : session;
            } else if (config.url?.endsWith("/complete")) data = { resource: { ...result.resource, size: 1 } };
            else data = { index: 5 };
            return { config, status: 200, statusText: "OK", headers: {}, data: { code: 0, data } };
        };
        const error = await uploadResourceFile(file(), "video").catch((err: unknown) => err);
        expect(error).toBeInstanceOf(ResourceUploadError);
        expect((error as ResourceUploadError).permanent).toBe(true);
        expect(called).toHaveLength(["forbidden", "invalid receipt"].includes(issue) ? 1 : 2);
    });
}

test("取消活动分片不提交合并，保留 AbortError", async () => {
    const cancel = new AbortController();
    const called: string[] = [];
    apiClient.defaults.adapter = async (config) => {
        called.push(config.method + " " + config.url);
        if (config.method === "put") cancel.abort();
        return { config, status: 200, statusText: "OK", headers: {}, data: { code: 0, data: session } };
    };
    const error = await uploadResourceFile(file(), "video", { signal: cancel.signal }).catch((err: unknown) => err);
    expect(error).toBeInstanceOf(DOMException);
    expect((error as DOMException).name).toBe("AbortError");
    expect(called).toEqual(["post /resources/uploads", "put /resources/uploads/resume/chunks/0", "delete /resources/uploads/resume"]);
});
