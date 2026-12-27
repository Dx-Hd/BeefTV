import { useEffect, useMemo, useState, useSyncExternalStore } from "react";
import { useInfiniteQuery } from "@tanstack/react-query";
import { canvasCacheSummaries, subscribeCanvasCache } from "@/lib/canvas/canvas-cache-partitions";
import { canvasWorkspaceProjectId, listCanvasWorkspaceProjectCanvases } from "@/lib/canvas/canvas-workspace-project";
import { getActiveUserScope } from "@/lib/user-scope";
import { canvasDirectoryVersion, localCanvasIndex, readCanvasGroupPage, rememberCompleteCanvasGroup, subscribeCanvasDirectory } from "@/services/workspace-canvas-directory";
import { useCanvasStore } from "@/stores/canvas/use-canvas-store";

export function useWorkspaceCanvasGroup(id: string, team: boolean) {
    const scope = getActiveUserScope();
    const live = useCanvasStore((state) => state.projects);
    const cache = useSyncExternalStore(subscribeCanvasCache, () => canvasCacheSummaries(scope));
    const revision = useSyncExternalStore(subscribeCanvasDirectory, canvasDirectoryVersion);
    const current = live.find((p) => p.id === id) || cache.get(id);
    const root = current ? canvasWorkspaceProjectId(current) : "";
    const [expanded, setExpanded] = useState("");
    const query = useInfiniteQuery({
        queryKey: ["canvas-members", scope, root, revision],
        enabled: !team && Boolean(root) && (id !== root || expanded === root),
        queryFn: ({ pageParam, signal }) => readCanvasGroupPage(root, pageParam, signal),
        initialPageParam: 1,
        getNextPageParam: (page) => page.hasMore ? page.page + 1 : undefined,
        staleTime: 30_000, retry: false,
    });
    useEffect(() => {
        if (!team && query.data && !query.isError) void rememberCompleteCanvasGroup(scope, root, query.data.pages);
    }, [scope, team, root, query.data, query.isError]);
    const members = useMemo(() => {
        const byId = new Map(query.data?.pages.flatMap((p) => p.projects).map((p) => [p.id, p]));
        for (const item of localCanvasIndex(live, scope).values()) {
            if (canvasWorkspaceProjectId(item) !== root) continue;
            const remote = byId.get(item.id);
            if (item.id === id || !query.data || item.draft && (!remote || (item.revision || 0) >= (remote.revision || 0))) byId.set(item.id, item);
        }
        return listCanvasWorkspaceProjectCanvases([...byId.values()], id);
    }, [query.data, scope, root, cache, id, live]);
    return {
        members,
        pagination: team ? undefined : {
            activate: () => setExpanded(root),
            total: Math.max(query.data?.pages[0]?.total || 0, members.length),
            hasMore: query.hasNextPage,
            loading: query.isFetching,
            failed: query.isError,
            more: () => { if (!query.isFetching) void (query.hasNextPage ? query.fetchNextPage() : query.refetch()); },
        },
    };
}
