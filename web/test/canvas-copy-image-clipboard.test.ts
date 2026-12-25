import { afterEach, describe, expect, test } from "bun:test";

import { copyImageToSystemClipboard } from "@/pages/canvas/canvas-project-clipboard";
import { hasBackendResourceStore, resetWorkspaceMode, setWorkspaceCapabilitySnapshot, workspaceCapabilities } from "@/services/workspace-mode";

const originalClipboard = Object.getOwnPropertyDescriptor(globalThis.navigator ?? {}, "clipboard");
const originalClipboardItem = (globalThis as { ClipboardItem?: unknown }).ClipboardItem;
const originalFetch = globalThis.fetch;
const originalWindow = (globalThis as { window?: unknown }).window;

class FakeClipboardItem {
    readonly items: Record<string, Blob | Promise<Blob>>;
    constructor(items: Record<string, Blob | Promise<Blob>>) {
        this.items = items;
    }
}

afterEach(() => {
    resetWorkspaceMode();
    globalThis.fetch = originalFetch;
    if (originalClipboardItem === undefined) delete (globalThis as { ClipboardItem?: unknown }).ClipboardItem;
    else (globalThis as { ClipboardItem?: unknown }).ClipboardItem = originalClipboardItem;
    if (originalWindow === undefined) delete (globalThis as { window?: unknown }).window;
    else (globalThis as { window?: unknown }).window = originalWindow;
    if (globalThis.navigator) {
        if (originalClipboard) Object.defineProperty(globalThis.navigator, "clipboard", originalClipboard);
        else Reflect.deleteProperty(globalThis.navigator, "clipboard");
    }
});

describe("backendResources capability and image clipboard copy", () => {
    test("tracks backendResources separately without changing workspaceCapabilities shape", () => {
        expect(hasBackendResourceStore()).toBe(false);
        setWorkspaceCapabilitySnapshot({
            contractVersion: 1,
            profile: "local",
            capabilities: {
                localAssets: true,
                providerCalls: true,
                backendResources: true,
            },
        });
        expect(hasBackendResourceStore()).toBe(true);
        expect(workspaceCapabilities()).toEqual({
            local: true,
            localAssets: true,
            providerCalls: true,
        });
        resetWorkspaceMode();
        expect(hasBackendResourceStore()).toBe(false);
    });

    test("writes PNG blob via ClipboardItem instead of falling back to text URL", async () => {
        const written: FakeClipboardItem[] = [];
        const textWritten: string[] = [];
        const pngBlob = new Blob([new Uint8Array([0x89, 0x50, 0x4e, 0x47])], { type: "image/png" });

        (globalThis as { ClipboardItem?: unknown }).ClipboardItem = FakeClipboardItem;
        (globalThis as { window?: unknown }).window = { focus: () => {} };
        Object.defineProperty(globalThis.navigator, "clipboard", {
            configurable: true,
            value: {
                write: async (items: FakeClipboardItem[]) => {
                    written.push(...items);
                },
                writeText: async (text: string) => {
                    textWritten.push(text);
                },
            },
        });
        globalThis.fetch = (async () => new Response(pngBlob, { status: 200, headers: { "Content-Type": "image/png" } })) as typeof fetch;

        await copyImageToSystemClipboard("https://example.com/sample.png");

        expect(textWritten).toEqual([]);
        expect(written).toHaveLength(1);
        const resolved = await written[0]!.items["image/png"]!;
        expect(resolved.type).toBe("image/png");
        expect(resolved.size).toBe(pngBlob.size);
    });

    test("throws on failed image fetch without writing a fallback link to clipboard", async () => {
        const textWritten: string[] = [];
        (globalThis as { ClipboardItem?: unknown }).ClipboardItem = FakeClipboardItem;
        (globalThis as { window?: unknown }).window = { focus: () => {} };
        Object.defineProperty(globalThis.navigator, "clipboard", {
            configurable: true,
            value: {
                write: async (items: FakeClipboardItem[]) => {
                    await items[0]!.items["image/png"];
                },
                writeText: async (text: string) => {
                    textWritten.push(text);
                },
            },
        });
        globalThis.fetch = (async () => new Response("nope", { status: 404 })) as typeof fetch;

        await expect(copyImageToSystemClipboard("https://example.com/missing.png")).rejects.toThrow("HTTP 404");
        expect(textWritten).toEqual([]);
    });
});
