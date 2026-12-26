import { describe, expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { MemoryRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { WorkspaceSidebarStorageMeter } from "../src/components/layout/workspace-sidebar-storage-meter";

import { accountStorageMeter, accountFileStorageUsageQueryKey } from "../src/lib/account-storage-usage";
import { http } from "../src/services/api/request";
import {
    DEFAULT_CANVAS_DOCUMENT_LIMIT_MB,
    readLocalCanvasDocumentLimitMB,
    updateCanvasDocumentLimitMB,
} from "../src/services/api/resources";

const GB = 1024 ** 3;

describe("account storage meter", () => {
    test("exposes remaining capacity and total capacity", () => {
        const meter = accountStorageMeter({ usedBytes: 2 * GB, totalBytes: 10 * GB });

        expect(meter.usedLabel).toBe("2.0 GB");
        expect(meter.remainingLabel).toBe("8.0 GB");
        expect(meter.totalLabel).toBe("10 GB");
        expect(meter.percent).toBe(20);
        expect(meter.tone).toBe("ok");
        expect(meter.full).toBe(false);
    });

    test("warns when usage reaches seventy percent", () => {
        const meter = accountStorageMeter({ usedBytes: 7 * GB, totalBytes: 10 * GB });

        expect(meter.percent).toBe(70);
        expect(meter.tone).toBe("warn");
        expect(meter.remainingLabel).toBe("3.0 GB");
    });

    test("marks full accounts as critical with zero remaining", () => {
        const meter = accountStorageMeter({ usedBytes: 10 * GB, totalBytes: 10 * GB });

        expect(meter.full).toBe(true);
        expect(meter.tone).toBe("critical");
        expect(meter.remainingBytes).toBe(0);
        expect(meter.remainingLabel).toBe("0 B");
        expect(meter.percent).toBe(100);
    });

    test("treats missing usage as empty instead of overflowing", () => {
        const meter = accountStorageMeter();

        expect(meter.percent).toBe(0);
        expect(meter.remainingLabel).toBe("0 B");
        expect(meter.totalLabel).toBe("0 B");
        expect(meter.tone).toBe("ok");
        expect(meter.full).toBe(false);
    });
});

describe("workspace sidebar storage meter", () => {
    test("keeps local chrome unchanged and shows only the signed-in account's measured usage", () => {
        const client = new QueryClient();
        client.setQueryData([...accountFileStorageUsageQueryKey, "a"], { usedBytes: 2 * GB, totalBytes: 10 * GB });
        client.setQueryData([...accountFileStorageUsageQueryKey, "b"], { usedBytes: 8 * GB, totalBytes: 10 * GB });
        const prev = Object.getOwnPropertyDescriptor(globalThis, "document");
        let active = "";
        const render = (collapsed: boolean) => renderToStaticMarkup(createElement(
            QueryClientProvider, { client }, createElement(MemoryRouter, {}, createElement(WorkspaceSidebarStorageMeter, { collapsed })),
        ));
        try {
            Object.defineProperty(globalThis, "document", { configurable: true, value: {
                querySelector: () => active ? { content: active } : null,
            } });
            expect(render(false)).toBe("");
            active = "a";
            const normal = render(false);
            expect(normal).toContain('href="/assets"');
            expect(normal).toContain("已用 2.0 GB");
            expect(normal).toContain("剩余 8.0 GB");
            expect(normal).toContain('role="progressbar"');
            active = "b";
            const compact = render(true);
            expect(compact).toContain("已用 8.0 GB");
            expect(compact).toContain("is-warn");
            expect(compact).toContain("is-collapsed");
        } finally {
            client.clear();
            if (prev) Object.defineProperty(globalThis, "document", prev);
            else Reflect.deleteProperty(globalThis, "document");
        }
    });

    test("persists custom single-canvas capacity limit only after backend PATCH succeeds", async () => {
        const store = new Map<string, string>();
        const prevLocalStorage = globalThis.localStorage;
        const prevPatch = http.patch;
        let failPatch = false;
        Object.defineProperty(globalThis, "localStorage", {
            configurable: true,
            value: {
                getItem: (key: string) => store.get(key) ?? null,
                setItem: (key: string, value: string) => { store.set(key, value); },
                removeItem: (key: string) => { store.delete(key); },
            },
        });
        http.patch = (async (_url: string, body?: unknown) => {
            if (failPatch) throw new Error("后端保存失败");
            const payload = body as { canvasDocumentMB: number };
            return { canvasDocumentMB: payload.canvasDocumentMB } as never;
        }) as typeof http.patch;
        try {
            expect(readLocalCanvasDocumentLimitMB()).toBe(DEFAULT_CANVAS_DOCUMENT_LIMIT_MB);
            expect(await updateCanvasDocumentLimitMB(256)).toBe(256);
            expect(readLocalCanvasDocumentLimitMB()).toBe(256);
            failPatch = true;
            await expect(updateCanvasDocumentLimitMB(128)).rejects.toThrow("后端保存失败");
            expect(readLocalCanvasDocumentLimitMB()).toBe(256);
            failPatch = false;
            expect(await updateCanvasDocumentLimitMB(0)).toBe(0);
            expect(readLocalCanvasDocumentLimitMB()).toBe(0);
            await expect(updateCanvasDocumentLimitMB(1.5)).rejects.toThrow("单画布容量上限");
            await expect(updateCanvasDocumentLimitMB(-1)).rejects.toThrow("单画布容量上限");
            await expect(updateCanvasDocumentLimitMB(9999)).rejects.toThrow("单画布容量上限");
        } finally {
            http.patch = prevPatch;
            Object.defineProperty(globalThis, "localStorage", {
                configurable: true,
                value: prevLocalStorage,
            });
        }
    });
});
