import { APP_STATE_STORE_NAME, INFINITE_CANVAS_DB_NAME, localForageInstance } from "@/lib/localforage-storage";

const store = localForageInstance(APP_STATE_STORE_NAME);

export async function removeCurrentTeamUpscaleIntent(key: string, expected: unknown, assertCurrent: () => void, signal?: AbortSignal) {
    await store.getItem(key);
    signal?.throwIfAborted();
    assertCurrent();
    const db = await new Promise<IDBDatabase>((resolve, reject) => {
        const request = indexedDB.open(INFINITE_CANVAS_DB_NAME);
        let blocked = false;
        request.onsuccess = () => { if (blocked) request.result.close(); else resolve(request.result); };
        request.onerror = () => reject(request.error || new Error("无法读取超分操作记录"));
        request.onblocked = () => { blocked = true; reject(new Error("超分操作记录正在使用中，请稍后重试")); };
    });
    try {
        signal?.throwIfAborted();
        assertCurrent();
        await new Promise<void>((resolve, reject) => {
            const tx = db.transaction(APP_STATE_STORE_NAME, "readwrite");
            let failure: unknown;
            const abort = () => { try { tx.abort(); } catch { /* The transaction has already completed. */ } };
            signal?.addEventListener("abort", abort, { once: true });
            const finish = () => signal?.removeEventListener("abort", abort);
            const current = tx.objectStore(APP_STATE_STORE_NAME).get(key);
            current.onsuccess = () => {
                try {
                    signal?.throwIfAborted();
                    assertCurrent();
                    if (JSON.stringify(current.result) !== JSON.stringify(expected)) throw new Error("原超分操作记录已变化，请核对原操作");
                    tx.objectStore(APP_STATE_STORE_NAME).delete(key);
                } catch (error) { failure = error; abort(); }
            };
            tx.oncomplete = () => {
                finish();
                try {
                    signal?.throwIfAborted();
                    assertCurrent();
                    resolve();
                } catch (error) {
                    const restore = db.transaction(APP_STATE_STORE_NAME, "readwrite");
                    const objectStore = restore.objectStore(APP_STATE_STORE_NAME);
                    const value = objectStore.get(key);
                    value.onsuccess = () => { if (value.result == null) objectStore.put(expected, key); };
                    restore.oncomplete = () => reject(error);
                    restore.onabort = () => reject(restore.error || error);
                }
            };
            tx.onabort = () => { finish(); reject(failure || (signal?.aborted ? new DOMException("Aborted", "AbortError") : tx.error || new Error("超分操作记录未能更新"))); };
            tx.onerror = () => { /* onabort reports the transaction error. */ };
        });
    } finally { db.close(); }
}
