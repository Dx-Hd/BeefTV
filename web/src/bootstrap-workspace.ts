import { bootstrapDesktopRuntime } from "@/services/desktop-runtime";
import { isEmbeddedRuntime } from "@/lib/embedded-runtime";
import { setWorkspaceStorageScope } from "@/lib/user-scope";
import { getWorkspaceBootstrap } from "@/services/api/workspace";

export async function startApplication() {
    await bootstrapDesktopRuntime();
    if (isEmbeddedRuntime() || document.querySelector('meta[name="dxtv-personal-account"]')) {
        const payload = await getWorkspaceBootstrap("scope");
        // Store modules automatically hydrate on import. Select this document's
        // durable workspace before they can read another window's last scope.
        setWorkspaceStorageScope(payload.workspace.id);
    }
    // The bootstrap hydrator selects the final workspace before reading its
    // directory. Loading here would also fetch the former browser namespace.
    const [{ useCanvasStore }, { bootstrapAppearance }] = await Promise.all([
        import("@/stores/canvas/use-canvas-store"),
        import("@/services/appearance-bootstrap"),
    ]);
    await useCanvasStore.persist.rehydrate();
    await bootstrapAppearance().catch(() => console.warn("外观初始化未完成，继续打开工作区"));
    await import("./application");
}
