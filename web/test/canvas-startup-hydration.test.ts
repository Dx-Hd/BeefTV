import { expect, mock, test } from "bun:test";

const calls: string[] = [];
let releaseCache!: () => void;
let markCacheStarted!: () => void;
const cacheStarted = new Promise<void>((resolve) => { markCacheStarted = resolve; });
const cacheReady = new Promise<void>((resolve) => { releaseCache = resolve; });
mock.module("@/services/desktop-runtime", () => ({ bootstrapDesktopRuntime: async () => { calls.push("runtime"); } }));
mock.module("@/services/api/workspace", () => ({ getWorkspaceBootstrap: async () => { calls.push("workspace"); return { workspace: { id: "embedded-workspace" } }; } }));
mock.module("@/stores/canvas/use-canvas-store", () => ({
    useCanvasStore: { persist: { rehydrate: async () => { calls.push("cache-start"); markCacheStarted(); await cacheReady; calls.push("cache-end"); } } },
}));
mock.module("@/services/local-workspace-repository", () => ({ hydrateLocalCanvasProjectsFromBackend: async () => { calls.push("backend"); } }));
mock.module("@/services/appearance-bootstrap", () => ({ bootstrapAppearance: async () => { calls.push("appearance"); } }));
mock.module("../src/application", () => { calls.push("application"); return {}; });

test("startup finishes asynchronous browser cache hydration before backend projection and mounting", async () => {
    const originalDocument = globalThis.document;
    globalThis.document = { querySelector: () => null } as unknown as Document;
    try {
        const { startApplication } = await import("../src/bootstrap-workspace");
        const startup = startApplication();
        try {
            await Promise.race([cacheStarted, startup.then(() => { throw new Error("Startup completed without hydrating the cache"); })]);
            expect(calls).toEqual(["runtime", "cache-start"]);
        } finally {
            releaseCache();
            await startup;
        }
        expect(calls).toEqual(["runtime", "cache-start", "cache-end", "backend", "appearance", "application"]);
    } finally {
        globalThis.document = originalDocument;
    }
});

test("embedded startup defers backend projection until the workspace session selects its scope", async () => {
    const originalWindow = globalThis.window;
    globalThis.window = { __BEEFTV_HARNESS__: { embedded: true } } as Window & typeof globalThis;
    try {
        calls.length = 0;
        const { startApplication } = await import("../src/bootstrap-workspace");
        await startApplication();
        expect(calls).toEqual(["runtime", "workspace", "cache-start", "cache-end", "appearance"]);
    } finally {
        globalThis.window = originalWindow;
    }
});
