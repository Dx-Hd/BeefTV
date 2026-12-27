import { useMemo, useSyncExternalStore } from "react";
import { useQuery } from "@tanstack/react-query";

import { useCanvasStore } from "@/stores/canvas/use-canvas-store";
import { useUserStore } from "@/stores/use-user-store";
import { listWorkspaceCanvasProjectsPage } from "@/services/api/workspace-data";
import { isLocalWorkspaceMode } from "@/services/workspace-mode";
import { getActiveUserScope } from "@/lib/user-scope";
import { canvasCacheSummaries, subscribeCanvasCache } from "@/lib/canvas/canvas-cache-partitions";
import { canvasDirectoryVersion, localCanvasIndex, mergeCanvasDirectory, readCanvasDirectoryPage, subscribeCanvasDirectory } from "@/services/workspace-canvas-directory";
import { HomeDashboard } from "./home-dashboard";
import "./home-dashboard.css";

export default function HomePage() {
    const userId = useUserStore((state) => state.user?.id);
    const storageMode = useUserStore((state) => state.storageMode);
    const sessionHydrated = useUserStore((state) => state.hydrated);
    const localProjects = useCanvasStore((state) => state.projects);
    const localHydrated = useCanvasStore((state) => state.hydrated);
    const localMode = isLocalWorkspaceMode() || storageMode === "local";
    const scope = getActiveUserScope();
    const version = useSyncExternalStore(subscribeCanvasDirectory, canvasDirectoryVersion);
    const cached = useSyncExternalStore(subscribeCanvasCache, () => canvasCacheSummaries(scope));
    const query = useQuery({
        queryKey: ["beeftv-home-canvases", scope, userId, version],
        queryFn: ({ signal }) => localMode ? readCanvasDirectoryPage(1, { recent: true }, signal)
            : listWorkspaceCanvasProjectsPage({ page: 1, pageSize: 4, sort: "updated", signal }),
        enabled: sessionHydrated && (localMode || Boolean(userId)), retry: false, staleTime: 30_000,
    });
    const projects = useMemo(() => localMode ? mergeCanvasDirectory(query.data?.projects || [],
        localCanvasIndex(localProjects, scope), { recent: true }, query.isError || query.isPending).slice(0, 4)
        : query.data?.projects || [], [query.data, query.isError, query.isPending, localMode, scope, cached, localProjects]);

    return <HomeDashboard projects={projects} loading={!sessionHydrated || !localHydrated || (!projects.length && query.isPending)} error={!projects.length && query.isError} onRetry={() => void query.refetch()} />;
}
