import { fetchPlugins, setPluginPlatformEnabled, setUserPluginEnabled, type PluginManagement } from "@/services/api/plugins";
import { usePluginStore } from "@/stores/use-plugin-store";

export async function setPluginActivation(pluginId: string, enabled: boolean, scope: PluginManagement["activationScope"] = "user") {
    const next = scope === "system"
        ? await setPluginPlatformEnabled(pluginId, enabled)
        : await setUserPluginEnabled(pluginId, enabled);
    const store = usePluginStore.getState();
    store.setPluginStates({ ...store.pluginStates, [next.pluginId]: next });
    store.setEnabled(pluginId, next.effectiveEnabled);
    return next;
}

type PluginList = Awaited<ReturnType<typeof fetchPlugins>>;
let latestRead: Promise<PluginList> | undefined;
let reads = 0;

// 页面和工作区外壳会同时加载插件。较早的读取跟随新的结果，不把旧清单交还给页面。
// 如果其间启停、上报或账号变化已经写回状态，重新向后端核实。
export async function syncPluginsFromBackend(): Promise<PluginList> {
    const initial = usePluginStore.getState().pluginStates;
    const read: Promise<PluginList> = fetchPlugins().then(result => {
        if (latestRead && latestRead !== read) return latestRead;
        if (initial !== usePluginStore.getState().pluginStates) return syncPluginsFromBackend();
        applyPluginList(result);
        return result;
    });
    latestRead = read;
    reads += 1;
    try {
        return await read;
    } finally {
        if (--reads === 0) latestRead = undefined;
    }
}

function applyPluginList(result: PluginList) {
    const plugins = (result.plugins || []).map((item) => ({
        manifest: {
            ...item.manifest,
            trusted: item.manifest.trusted ?? (item.source === "official" || item.source === "bundled" || item.source === "system"),
        },
        enabled: result.states?.[item.manifest.id]?.effectiveEnabled ?? item.status === "enabled",
    }));
    usePluginStore.getState().syncBackendPlugins(plugins, result.states || {});
}
