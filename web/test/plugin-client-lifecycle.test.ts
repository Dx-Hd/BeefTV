import { afterEach, beforeEach, expect, spyOn, test } from "bun:test";
import {
    activateClientPluginModule,
    deactivateAllClientPlugins,
    isClientPluginActive,
    loadAndActivateClientPlugin,
    type ClientPluginModule,
} from "../src/lib/plugins/plugin-client-loader";
import { PLUGIN_API_VERSION, type PluginManifestV2 } from "../src/lib/plugins/plugin-types";
import { getPluginSlotEntries } from "../src/lib/plugins/slot-registry";
import { http } from "../src/services/api/request";
import { usePluginStore } from "../src/stores/use-plugin-store";

const id = "delayed-market";
const manifest: PluginManifestV2 = {
    id, apiVersion: PLUGIN_API_VERSION, name: id, version: "1.0.0",
    revision: "abc123", client: "./client/index.js", permissions: [], contributes: {},
};
const state = {
    pluginId: id, platformAvailable: true, userEnabled: true, userConfigured: true,
    effectiveEnabled: true, canToggle: true, canConfigure: false,
};

beforeEach(() => {
    usePluginStore.setState({
        installations: [{ manifest, enabled: true, config: {}, installedAt: "", updatedAt: "" }],
        pluginStates: { [id]: state }, runtimeStatuses: {},
    });
});
afterEach(() => {
    deactivateAllClientPlugins();
    usePluginStore.setState({ installations: [], pluginStates: {}, runtimeStatuses: {} });
});

function deferred<T>() {
    let resolve!: (value: T) => void;
    const promise = new Promise<T>((done) => { resolve = done; });
    return { promise, resolve };
}

test("a client import resolving after disable never activates or reports a failure", async () => {
    const started = deferred<string>();
    const download = deferred<ClientPluginModule>();
    let activations = 0;
    const loading = loadAndActivateClientPlugin(id, {
        manifest,
        importModule(url) { started.resolve(url); return download.promise; },
    });
    expect(await started.promise).toBe("/api/plugins/delayed-market/files/client/index.js?v=abc123");
    usePluginStore.getState().setPluginStates({ [id]: { ...state, effectiveEnabled: false } });
    download.resolve({ activate() { activations++; } });
    expect(await loading).toBe(false);
    expect(activations).toBe(0);
    expect(isClientPluginActive(id)).toBe(false);
    expect(usePluginStore.getState().runtimeStatuses[id]).toBeUndefined();
});

test("a replacement at the same version activates only the new revision", async () => {
    const started = deferred<void>();
    const download = deferred<ClientPluginModule>();
    const calls: string[] = [];
    const first = loadAndActivateClientPlugin(id, {
        manifest,
        importModule() { started.resolve(); return download.promise; },
    });
    await started.promise;
    const replacement = { ...manifest, revision: "new123" };
    const next = loadAndActivateClientPlugin(id, {
        manifest: replacement,
        importModule: async (url) => ({ activate() { calls.push(url); } }),
    });
    download.resolve({ activate() { calls.push("old"); } });
    expect(await first).toBe(false);
    expect(await next).toBe(true);
    expect(calls).toEqual(["/api/plugins/delayed-market/files/client/index.js?v=new123"]);
});

test("late failures remove partial contributions without invalidating the replacement", async () => {
    const started = deferred<void>();
    const done = deferred<void>();
    const request = spyOn(http, "post").mockResolvedValue({});
    try {
        const pending = loadAndActivateClientPlugin(id, {
            manifest,
            importModule: async () => ({
                async activate(host) {
                    started.resolve();
                    await done.promise;
                    host.contribute("app.command", { id: "late-failure", title: "late", handler() {} });
                    throw new Error("late failure");
                },
            }),
        });
        await started.promise;
        usePluginStore.getState().setPluginStates({ [id]: { ...state, effectiveEnabled: false } });
        done.resolve();
        expect(await pending).toBe(false);
        expect(request).not.toHaveBeenCalled();
        expect(getPluginSlotEntries("app.command").some((slot) => slot.pluginId === id)).toBe(false);
    } finally { request.mockRestore(); }
});

test("removing a package while activation is pending disposes even late contributions", async () => {
    const started = deferred<void>();
    const done = deferred<void>();
    let cleaned = 0;
    const loading = loadAndActivateClientPlugin(id, {
        manifest,
        importModule: async () => ({
            async activate(host) {
                started.resolve();
                await done.promise;
                host.contribute("app.command", { id: "late-command", title: "late", handler() {} });
                return () => { cleaned++; };
            },
        }),
    });
    await started.promise;
    usePluginStore.getState().syncBackendPlugins([], {});
    done.resolve();
    expect(await loading).toBe(false);
    expect(cleaned).toBe(1);
    expect(getPluginSlotEntries("app.command").some((slot) => slot.pluginId === id)).toBe(false);
    expect(usePluginStore.getState().installations).toHaveLength(0);
});

test("a full sync removes an active remote revision without deleting local-only preferences", async () => {
    let cleaned = 0;
    const loaded = await loadAndActivateClientPlugin(id, {
        manifest,
        importModule: async () => ({ activate() { return () => { cleaned++; }; } }),
    });
    expect(loaded).toBe(true);
    const store = usePluginStore.getState();
    store.ensurePlugin({ ...manifest, id: "local-tool", client: undefined, revision: undefined });
    store.updateConfig("local-tool", { color: "green" });
    store.syncBackendPlugins([], {});
    expect(cleaned).toBe(1);
    expect(isClientPluginActive(id)).toBe(false);
    expect(usePluginStore.getState().installations.map((p) => p.config)).toEqual([{ color: "green" }]);
});

test("a missing entry is invalid and reports the failing revision exactly once", async () => {
    const request = spyOn(http, "post").mockResolvedValue({});
    try {
        expect(await loadAndActivateClientPlugin(id, { manifest, importModule: async () => ({}) })).toBe(false);
        expect(request).toHaveBeenCalledTimes(1);
        expect(request).toHaveBeenCalledWith("/plugins/delayed-market/load-error", {
            error: expect.stringContaining("activate"), revision: manifest.revision,
        });
        expect(usePluginStore.getState().runtimeStatuses[id]).toBe("invalid");
        expect(usePluginStore.getState().pluginStates[id].effectiveEnabled).toBe(false);
    } finally { request.mockRestore(); }
});

test("failed reporting keeps a visible, redacted error", async () => {
    const request = spyOn(http, "post").mockRejectedValue(new Error("offline"));
    try {
        const result = await activateClientPluginModule(id, {
            activate() { throw new Error("C:\\Users\\someone\\private.js?token=secret-fixture"); },
        }, { manifest });
        expect(result).toBe(false);
        expect(request).toHaveBeenCalledTimes(1);
        const lastError = usePluginStore.getState().installations[0].lastError;
        expect(lastError).toContain("未能上报");
        expect(lastError).not.toContain("someone");
        expect(JSON.stringify(request.mock.calls)).not.toContain("secret-fixture");
    } finally { request.mockRestore(); }
});
