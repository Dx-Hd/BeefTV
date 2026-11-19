import { describe, expect, test } from "bun:test";
import { listPendingGrants, removePendingGrant, savePendingGrant } from "../src/pages/settings/team-points-grant-journal";

function storeFixture() {
    const records = new Map<string, unknown>();
    return {
        records,
        async getItem<T>(key: string) { return (records.get(key) ?? null) as T | null; },
        async setItem<T>(key: string, value: T) { records.set(key, value); return value; },
        async removeItem(key: string) { records.delete(key); },
        async keys() { return [...records.keys()]; },
    };
}

const legacy = { teamId: "team-a", operationId: "legacy-op", amount: 10 };
const first = { teamId: "team-a", operationId: "op-a", amount: 20 };
const second = { teamId: "team-b", operationId: "op-b", amount: 30 };

describe("team points grant journal", () => {
    test("keeps separate unresolved operations and only removes the resolved one", async () => {
        const store = storeFixture();
        await store.setItem("journal", legacy);
        await savePendingGrant(store, "journal", first);
        await savePendingGrant(store, "journal", second);
        expect(await listPendingGrants(store, "journal")).toEqual([legacy, first, second]);
        await removePendingGrant(store, "journal", first);
        expect(await listPendingGrants(store, "journal")).toEqual([legacy, second]);
        await removePendingGrant(store, "journal", legacy);
        expect(await store.getItem("journal")).toEqual(legacy);
        expect(await listPendingGrants(store, "journal")).toEqual([second]);
        await store.setItem("journal", { teamId: "team-c", operationId: "new-legacy", amount: 40 });
        expect(await listPendingGrants(store, "journal")).toEqual([{ teamId: "team-c", operationId: "new-legacy", amount: 40 }, second]);
    });

    test("refuses to overwrite or delete an operation whose identity changed", async () => {
        const store = storeFixture();
        await savePendingGrant(store, "journal", first);
        await expect(savePendingGrant(store, "journal", { ...first, amount: 99 })).rejects.toThrow("冲突");
        await expect(removePendingGrant(store, "journal", { ...first, teamId: "another" })).rejects.toThrow("冲突");
        expect(await listPendingGrants(store, "journal")).toEqual([first]);
        await store.setItem("journal:operation:broken", { ...first, operationId: "other" });
        await expect(listPendingGrants(store, "journal")).rejects.toThrow("无效");
    });
});
