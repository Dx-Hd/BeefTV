import { createBeefTVPluginHost } from "@/lib/plugins/plugin-host-runtime";
import { getRegisteredPlugin, listRegisteredPlugins } from "@/lib/plugins/plugin-registry";
import type { BeefTVPluginHost, PluginManifest, PluginManifestV2 } from "@/lib/plugins/plugin-types";
import { disposePluginContributions } from "@/lib/plugins/slot-registry";
import { reportPluginLoadError } from "@/services/api/plugins";
import { useUserStore } from "@/stores/use-user-store";
import {
    isPluginEffectivelyEnabled,
    onPluginStoreLifecycleChange,
    usePluginStore,
} from "@/stores/use-plugin-store";

export type ClientPluginModule = {
    activate?: (host: BeefTVPluginHost) => Promise<(() => void) | void> | (() => void) | void;
    deactivate?: () => Promise<void> | void;
    default?:
        | ((host: BeefTVPluginHost) => Promise<(() => void) | void> | (() => void) | void)
        | {
              activate?: (host: BeefTVPluginHost) => Promise<(() => void) | void> | (() => void) | void;
              deactivate?: () => Promise<void> | void;
          };
};

const activeCleanups = new Map<string, () => void>();
type Loading = { entry?: string; cancelled: boolean; promise: Promise<boolean> };
const loading = new Map<string, Loading>();
/** 每个已激活插件加载的入口地址；从文件夹重新安装后地址变了，就要换成新代码。 */
const loadedEntries = new Map<string, string>();
const importAttempts = new Map<string, number>();
const failedEntries = new Map<string, string>();

/** 地址带上安装内容的指纹（没有时用版本号），同版本重新安装也会加载新模块而不是浏览器缓存里的旧模块。 */
function clientEntryFor(pluginId: string, manifest?: PluginManifest | PluginManifestV2): string | undefined {
    const cleanClient = manifest?.client ? manifest.client.replace(/^\.\//, "").replace(/^\/+/, "") : "";
    if (!cleanClient) return undefined;
    const revision = manifest?.revision || manifest?.version || "";
    const root = `/api/plugins/${encodeURIComponent(pluginId)}/files`;
    if (manifest?.versionedFiles && /^[0-9a-f]{64}$/.test(revision)) {
        // 失败的 import 会被同页浏览器记住，显式重试时让相对依赖也换用新地址。
        return `${root}/_v/${revision}.${importAttempts.get(pluginId) ?? 0}/${cleanClient}`;
    }
    return `${root}/${cleanClient}?v=${encodeURIComponent(revision)}`;
}

function resolveModuleActivator(
    mod: ClientPluginModule,
): ((host: BeefTVPluginHost) => Promise<(() => void) | void> | (() => void) | void) | null {
    if (typeof mod.activate === "function") return mod.activate;
    if (typeof mod.default === "function") return mod.default;
    if (mod.default && typeof mod.default === "object" && typeof mod.default.activate === "function") {
        return mod.default.activate;
    }
    return null;
}

function resolveModuleDeactivator(mod: ClientPluginModule): (() => Promise<void> | void) | null {
    if (typeof mod.deactivate === "function") return mod.deactivate;
    if (mod.default && typeof mod.default === "object" && typeof mod.default.deactivate === "function") {
        return mod.default.deactivate;
    }
    return null;
}

// 只用来发现永远不返回的插件；加载本身是异步的，不会挡住应用。计时从 import() 开始，
// 页面忙着渲染时计时器照走，太短会把正常的插件记成异常。
const CLIENT_ENTRY_TIMEOUT_MS = 15_000;

function withTimeout<T>(promise: Promise<T>, timeoutMs: number, pluginId: string): Promise<T> {
    return new Promise<T>((resolve, reject) => {
        const timer = setTimeout(() => {
            reject(new Error(`插件 "${pluginId}" 客户端入口激活超时（>${timeoutMs}ms）`));
        }, timeoutMs);
        promise.then(
            (val) => {
                clearTimeout(timer);
                resolve(val);
            },
            (err) => {
                clearTimeout(timer);
                reject(err);
            },
        );
    });
}

type ActivationOptions = {
    manifest?: PluginManifest | PluginManifestV2;
    timeoutMs?: number;
    reportBackendError?: boolean;
    isCurrent?: () => boolean;
};

function errorMessage(error: unknown): string {
    // 模块导入错误经常附带完整 URL。错误既会存浏览器，也可能上报宿主。
    const raw = error instanceof Error ? error.message : String(error);
    const user = useUserStore.getState().user;
    const identified = user && [user.id, user.username, user.email, user.displayName, user.identityUsername]
        .some((name) => name && raw.toLowerCase().includes(name.toLowerCase()));
    if (identified || /[\\/@]|(?:api[-_ ]?key|authorization|bearer|cookie|password|secret|token|username|sk-|密钥|密码|用户名)|[A-Za-z0-9_-]{32}/i.test(raw)) {
        return "插件加载失败，已隐藏敏感信息";
    }
    return raw.trim().slice(0, 500) || "插件加载失败";
}

async function recordFailure(pluginId: string, err: unknown, options: ActivationOptions): Promise<false> {
    if (options.isCurrent?.() === false) {
        disposePluginContributions(pluginId);
        return false;
    }
    const message = errorMessage(err);
    disposePluginContributions(pluginId);
    activeCleanups.delete(pluginId);
    const state = usePluginStore.getState();
    state.setError(pluginId, message);
    const runtime = state.pluginStates[pluginId];
    if (runtime?.effectiveEnabled) {
        state.setPluginStates({ ...state.pluginStates, [pluginId]: { ...runtime, effectiveEnabled: false } });
    }
    state.setRuntimeStatuses({ ...state.runtimeStatuses, [pluginId]: "invalid" });
    if (options.reportBackendError !== false) {
        const revision = options.manifest?.revision;
        try {
            await reportPluginLoadError(pluginId, message, revision);
        } catch {
            const installation = usePluginStore.getState().installations.find((item) => item.manifest.id === pluginId);
            if (installation?.lastError === message && installation.manifest.revision === revision) {
                state.setError(pluginId, message + "（未能上报加载错误）");
            }
        }
    }
    return false;
}

export async function activateClientPluginModule(
    pluginId: string,
    mod: ClientPluginModule,
    options: ActivationOptions = {},
): Promise<boolean> {
    if (options.isCurrent?.() === false) return false;
    if (activeCleanups.has(pluginId)) deactivateClientPlugin(pluginId);
    try {
        const host = createBeefTVPluginHost(pluginId, options.manifest);
        const activator = resolveModuleActivator(mod);
        if (!activator) throw new Error("插件缺少 activate 或默认入口");
        const deactivator = resolveModuleDeactivator(mod);
        const maybeDisposer = await withTimeout(
            Promise.resolve().then(() => options.isCurrent?.() === false ? undefined : activator(host)),
            options.timeoutMs ?? CLIENT_ENTRY_TIMEOUT_MS,
            pluginId,
        );

        const cleanup = () => {
            try {
                if (typeof maybeDisposer === "function") maybeDisposer();
                else if (deactivator) void deactivator();
            } catch {
                console.warn("插件清理失败");
            } finally {
                disposePluginContributions(pluginId);
            }
        };
        if (options.isCurrent?.() === false) {
            cleanup();
            return false;
        }
        activeCleanups.set(pluginId, cleanup);
        usePluginStore.getState().setError(pluginId, undefined);
        return true;
    } catch (err) {
        return recordFailure(pluginId, err, options);
    }
}

export async function loadAndActivateClientPlugin(
    pluginId: string,
    options?: {
        manifest?: PluginManifest | PluginManifestV2;
        timeoutMs?: number;
        importModule?: (url: string) => Promise<ClientPluginModule>;
    },
): Promise<boolean> {
    if (activeCleanups.has(pluginId)) return true;
    const registered = getRegisteredPlugin(pluginId);
    const manifest = options?.manifest ?? registered?.manifest;
    const entry = clientEntryFor(pluginId, manifest);
    const existing = loading.get(pluginId);
    if (existing && !existing.cancelled && existing.entry === entry) return existing.promise;
    if (existing) existing.cancelled = true;
    const current: Loading = { entry, cancelled: false, promise: Promise.resolve(false) };
    const isCurrent = () => !current.cancelled;
    const timeoutMs = options?.timeoutMs ?? CLIENT_ENTRY_TIMEOUT_MS;

    // 插槽按插件 ID 隔离。等旧激活完成清理再装新版本，防止旧清理误删新插槽。
    const run = async () => {
        if (existing) await existing.promise;
        if (!isCurrent()) return false;
        if (registered?.setup) {
            return activateClientPluginModule(pluginId, { activate: registered.setup }, {
                manifest, timeoutMs, isCurrent, reportBackendError: false,
            });
        }
        if (!entry || failedEntries.get(pluginId) === entry) return false;
        try {
            const imported = options?.importModule
                ? options.importModule(entry)
                : import(/* @vite-ignore */ entry) as Promise<ClientPluginModule>;
            const mod = await withTimeout(imported, timeoutMs, pluginId);
            if (!isCurrent()) return false;
            const activated = await activateClientPluginModule(pluginId, mod, { manifest, timeoutMs, isCurrent });
            if (!isCurrent()) return false;
            if (activated) {
                loadedEntries.set(pluginId, entry);
                failedEntries.delete(pluginId);
            } else {
                failedEntries.set(pluginId, entry);
            }
            return activated;
        } catch (err) {
            if (!isCurrent()) return false;
            failedEntries.set(pluginId, entry);
            return recordFailure(pluginId, err, { manifest, isCurrent });
        }
    };
    current.promise = Promise.resolve().then(run);
    loading.set(pluginId, current);
    try {
        return await current.promise;
    } finally {
        if (loading.get(pluginId) === current) loading.delete(pluginId);
    }
}

export function deactivateClientPlugin(pluginId: string): void {
    const pending = loading.get(pluginId);
    if (pending) pending.cancelled = true;
    const cleanup = activeCleanups.get(pluginId);
    activeCleanups.delete(pluginId);
    loadedEntries.delete(pluginId);
    failedEntries.delete(pluginId);
    if (cleanup) {
        cleanup();
    } else {
        disposePluginContributions(pluginId);
    }
}

export function deactivateAllClientPlugins(): void {
    failedEntries.clear();
    importAttempts.clear();
    for (const pluginId of new Set([...activeCleanups.keys(), ...loading.keys()])) {
        deactivateClientPlugin(pluginId);
    }
}

export function isClientPluginActive(pluginId: string): boolean {
    return activeCleanups.has(pluginId);
}

export function activateRegisteredSetupSync(pluginId: string): boolean {
    if (activeCleanups.has(pluginId)) return true;
    const registered = getRegisteredPlugin(pluginId);
    if (!registered?.setup) return false;
    const host = createBeefTVPluginHost(pluginId, registered.manifest);
    try {
        const result = registered.setup(host);
        if (result && typeof (result as Promise<unknown>).then === "function") {
            const pending = () => disposePluginContributions(pluginId);
            activeCleanups.set(pluginId, pending);
            void (result as Promise<(() => void) | void>).then(
                (disposer) => {
                    if (activeCleanups.get(pluginId) !== pending) {
                        try {
                            if (typeof disposer === "function") disposer();
                        } finally {
                            if (!activeCleanups.has(pluginId)) pending();
                        }
                        return;
                    }
                    activeCleanups.set(pluginId, () => {
                        try {
                            if (typeof disposer === "function") disposer();
                        } finally {
                            disposePluginContributions(pluginId);
                        }
                    });
                },
                (err) => {
                    if (activeCleanups.get(pluginId) !== pending) {
                        if (!activeCleanups.has(pluginId)) pending();
                        return;
                    }
                    disposePluginContributions(pluginId);
                    activeCleanups.delete(pluginId);
                    usePluginStore.getState().setError(pluginId, errorMessage(err));
                },
            );
            return true;
        }
        activeCleanups.set(pluginId, () => {
            try {
                if (typeof result === "function") result();
            } catch {
                console.warn("插件清理失败");
            } finally {
                disposePluginContributions(pluginId);
            }
        });
        usePluginStore.getState().setError(pluginId, undefined);
        return true;
    } catch (err) {
        disposePluginContributions(pluginId);
        activeCleanups.delete(pluginId);
        usePluginStore.getState().setError(pluginId, errorMessage(err));
        return false;
    }
}

export function syncActiveClientPlugins(changedPluginId?: string): void {
    const storeState = usePluginStore.getState();
    const installationsById = new Map(storeState.installations.map((inst) => [inst.manifest.id, inst]));

    if (changedPluginId) {
        if (failedEntries.delete(changedPluginId)) {
            importAttempts.set(changedPluginId, (importAttempts.get(changedPluginId) ?? 0) + 1);
        }
        const inst = installationsById.get(changedPluginId);
        const localEnabled = inst ? inst.enabled : false;
        if (!isPluginEffectivelyEnabled(changedPluginId, localEnabled)) {
            if (activeCleanups.has(changedPluginId)) {
                deactivateClientPlugin(changedPluginId);
            } else {
                disposePluginContributions(changedPluginId);
            }
        }
    }

    const registeredById = new Map(listRegisteredPlugins().map((plugin) => [plugin.manifest.id, plugin]));
    const allIds = new Set<string>([
        ...registeredById.keys(),
        ...installationsById.keys(),
        ...activeCleanups.keys(),
        ...loading.keys(),
    ]);

    for (const pluginId of allIds) {
        const plugin = registeredById.get(pluginId);
        const inst = installationsById.get(pluginId);
        const manifest = plugin?.manifest ?? inst?.manifest;
        const localEnabled = inst ? inst.enabled : false;
        const confirmed = !manifest?.client || plugin?.setup
            || storeState.clientRevisions[pluginId] === (manifest.revision || manifest.version);
        const effective = Boolean(inst || plugin) && confirmed && isPluginEffectivelyEnabled(pluginId, localEnabled);
        const pending = loading.get(pluginId);
        if (pending && (!effective || pending.entry !== clientEntryFor(pluginId, manifest))) {
            pending.cancelled = true;
        }

        if (effective) {
            const loadedEntry = loadedEntries.get(pluginId);
            if (loadedEntry && !plugin?.setup && loadedEntry !== clientEntryFor(pluginId, manifest)) {
                deactivateClientPlugin(pluginId);
            }
            if (!activeCleanups.has(pluginId)) {
                if (plugin?.setup) {
                    activateRegisteredSetupSync(pluginId);
                } else if (manifest?.client) {
                    void loadAndActivateClientPlugin(pluginId, { manifest });
                }
            }
        } else {
            if (activeCleanups.has(pluginId)) {
                deactivateClientPlugin(pluginId);
            } else {
                disposePluginContributions(pluginId);
            }
        }
    }
}

onPluginStoreLifecycleChange((changedPluginId) => {
    syncActiveClientPlugins(changedPluginId);
});
