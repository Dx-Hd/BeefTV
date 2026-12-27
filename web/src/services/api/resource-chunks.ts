import { createClientId } from "@/lib/client-id";
import { getActiveUserScope } from "@/lib/user-scope";
import { ApiError, http, personalAccountId } from "@/services/api/request";
import { normalizeUploadError, ResourceUploadError } from "@/services/api/resource-upload-error";
import type { RemoteResource, ResourceUploadMeta } from "@/services/api/resources";

// One 8 MiB part may take nearly five minutes over a 256 kbit/s uplink.
const PART_TIMEOUT = 300_000;
const MAX_RETRIES = 2;
type UploadSession = { uploadId: string; chunkSize: number; chunkCount: number; received?: number[] };
type RetryState = { key: string; active: number };
const unstableUploads = new WeakMap<Blob, Map<string, RetryState>>();

function retryIdentity(file: Blob, identity: string) {
    let operations = unstableUploads.get(file);
    if (!operations) { operations = new Map(); unstableUploads.set(file, operations); }
    let state = operations.get(identity);
    if (!state) {
        state = { key: "resource-upload:" + createClientId(), active: 0 };
        operations.set(identity, state);
    }
    state.active++;
    return { key: state.key, finish(done: boolean) {
        if (--state.active === 0 && done) operations.delete(identity);
    } };
}

function invalidReceipt(): never {
    throw new ResourceUploadError("上传分片回执无效，请重新核对", { permanent: true });
}

function readReceipt(session: UploadSession, size: number) {
    const { chunkSize, chunkCount, uploadId } = session;
    if (typeof uploadId !== "string" || !/^[a-zA-Z0-9_-]{1,128}$/.test(uploadId)
        || !Number.isSafeInteger(chunkSize) || chunkSize <= 0 || chunkCount !== Math.ceil(size / chunkSize)
        || (session.received !== undefined && !Array.isArray(session.received))) invalidReceipt();
    const received = new Set(session.received);
    let uploaded = 0;
    for (const index of received) {
        if (!Number.isInteger(index) || index < 0 || index >= chunkCount) invalidReceipt();
        uploaded += Math.min(chunkSize, size - index * chunkSize);
    }
    return { received, uploaded, path: "/resources/uploads/" + encodeURIComponent(uploadId) };
}

function cancelled() { return new DOMException("上传已取消", "AbortError"); }

function waitBeforeRetry(ms: number, signal: AbortSignal) {
    return new Promise<void>((resolve, reject) => {
        if (signal.aborted) { reject(cancelled()); return; }
        const abort = () => { clearTimeout(timer); reject(cancelled()); };
        const timer = setTimeout(() => { signal.removeEventListener("abort", abort); resolve(); }, ms);
        signal.addEventListener("abort", abort, { once: true });
    });
}

/** Resume from the server's verified receipt, including when the final reply was lost. */
export async function uploadFileInChunks(
    file: Blob, name: string, kind: string, meta: ResourceUploadMeta | undefined,
    report: (uploaded: number, total: number) => void, signal: AbortSignal, beginCommit: () => void,
) {
    const payload = { fileName: name, kind, size: file.size, width: meta?.width, height: meta?.height, durationMs: meta?.durationMs };
    const owner = [getActiveUserScope(), personalAccountId()];
    const explicit = meta?.idempotencyKey?.trim();
    const generated = explicit ? undefined : retryIdentity(file, JSON.stringify([owner, payload]));
    const headers = { "X-Idempotency-Key": explicit || generated!.key };
    let pending = "";
    let committing = false;
    let finished = false;
    const stillOwned = () => getActiveUserScope() === owner[0] && personalAccountId() === owner[1];
    const check = () => {
        if (signal.aborted || !stillOwned()) throw cancelled();
    };
    try {
        for (let attempt = 0; ; attempt++) {
            try {
                check();
                const session = await http.post<UploadSession>("/resources/uploads", payload, { headers, timeout: 30_000, signal });
                if (!session) invalidReceipt();
                const { path, received, uploaded } = readReceipt(session, file.size);
                if (pending && pending !== path) invalidReceipt();
                pending = path;
                check();
                let confirmed = uploaded;
                if (confirmed > 0) report(confirmed, file.size);
                for (let index = 0; index < session.chunkCount; index++) {
                    if (received.has(index)) continue;
                    check();
                    const start = index * session.chunkSize;
                    const part = file.slice(start, Math.min(file.size, start + session.chunkSize));
                    const previous = confirmed;
                    let transferring = true;
                    const receipt = await http.put<{ index: number }>(path + "/chunks/" + index, part, {
                        headers: { "Content-Type": "application/octet-stream" }, timeout: PART_TIMEOUT, signal,
                        onUploadProgress: ({ loaded }) => {
                            if (transferring && !signal.aborted) report(previous + Math.min(loaded, part.size), file.size);
                        },
                    }).finally(() => { transferring = false; });
                    if (receipt?.index !== index) invalidReceipt();
                    check();
                    confirmed += part.size;
                    report(confirmed, file.size);
                }
                check();
                // The server may finish even if the connection disappears now.
                // Recheck the same key on retry; never cancel an ambiguous commit.
                committing = true;
                beginCommit();
                const complete = await http.post<{ resource: RemoteResource }>(path + "/complete", undefined, { timeout: PART_TIMEOUT, signal });
                const item = complete?.resource;
                if (!item?.id?.trim() || (item.size !== undefined && item.size !== file.size)
                    || (item.kind !== undefined && item.kind !== kind) || (item.status !== undefined && item.status !== "ready")) invalidReceipt();
                finished = true;
                return item;
            } catch (error) {
                check();
                const failure = normalizeUploadError(error);
                if (failure.permanent || attempt >= MAX_RETRIES) throw failure;
                const wait = error instanceof ApiError ? error.retryAfterMs : undefined;
                await waitBeforeRetry(wait ?? 500 * (2 ** attempt), signal);
            }
        }
    } finally {
        generated?.finish(finished);
        if (signal.aborted && pending && !committing && stillOwned()) {
            try {
                await http.delete(pending, { timeout: 10_000 });
            } catch {
                // The account-bound server expiration job reclaims abandoned
                // sessions if the cancellation itself lost its connection.
                console.warn("上传已取消，分片暂未确认清理");
            }
        }
    }
}
