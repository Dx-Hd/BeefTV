import { Alert, Button } from "antd";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { useEffect, useState, type ComponentType } from "react";
import { MemoryRouter, Route, Routes, useLocation, useNavigate } from "react-router";

import { APP_STATE_STORE_NAME, localForageInstance } from "@/lib/localforage-storage";
import { isSettingsPath } from "@/lib/settings-navigation";
import { getActiveUserScope, onStorageNamespaceChange, setWorkspaceStorageScope } from "@/lib/user-scope";
import { isEmbeddedRuntime } from "@/lib/embedded-runtime";
import "@/lib/plugins/builtin/ai-art-critique";
import { ApiError } from "@/services/api/request";
import { teamCanvasRevision, teamMemberMe, type TeamSession } from "@/services/api/team-member";
import { clearTeamResourceCache } from "@/services/resource-blob-cache";
import { endTeamCanvasSession, requireCurrentTeamCanvasSession, startTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import "@/styles/workspace-product.css";
import "./member-page.css";

async function acquireCanvasLock(key: string) {
    if (!navigator.locks) throw new Error("当前浏览器不支持安全草稿锁，无法编辑团队画布");
    return new Promise<() => void>((resolve, reject) => {
        void navigator.locks.request(key, { ifAvailable: true }, async (lock) => {
            if (!lock) {
                reject(new Error("此画布已在另一个标签页中编辑，请关闭后重试"));
                return;
            }
            await new Promise<void>((release) => resolve(release));
        }).catch(reject);
    });
}

function TeamCanvasWatch({ session }: { session: TeamCanvasSession }) {
    const navigate = useNavigate();
    const [namespaceVersion, setNamespaceVersion] = useState(0);
    useEffect(() => {
        const openSettings = (event: Event) => {
            const to = (event as CustomEvent<{ to?: string }>).detail?.to;
            if (!isSettingsPath(to)) return;
            event.preventDefault();
            navigate(to);
        };
        window.addEventListener("workspace:navigate", openSettings);
        return () => window.removeEventListener("workspace:navigate", openSettings);
    }, [navigate]);
    useEffect(() => onStorageNamespaceChange(() => setNamespaceVersion((version) => version + 1)), []);
    useEffect(() => {
        const controller = new AbortController();
        const scope = getActiveUserScope();
        const expected = isEmbeddedRuntime() ? `embedded-workspace-v1:${session.scope}` : session.scope;
        if (scope !== expected) return () => controller.abort();
        const stopWatching = onStorageNamespaceChange(() => controller.abort());
        const assertCurrent = () => {
            controller.signal.throwIfAborted();
            requireCurrentTeamCanvasSession(session);
            if (getActiveUserScope() !== scope) throw new DOMException("Aborted", "AbortError");
        };
        let timer: ReturnType<typeof setTimeout>;
        const refresh = async () => {
            try {
                const [{ useCanvasStore }, { refreshLocalCanvasProjectIfChanged }] = await Promise.all([
                    import("@/stores/canvas/use-canvas-store"), import("@/services/local-workspace-repository"),
                ]);
                assertCurrent();
                const version = await teamCanvasRevision(session.auth.session, session.canvasId, controller.signal);
                assertCurrent();
                const current = useCanvasStore.getState().openProject(session.canvasId);
                if (current && version.revision > (current.revision ?? 0)) {
                    await refreshLocalCanvasProjectIfChanged(session.canvasId, assertCurrent);
                    assertCurrent();
                }
            } catch (cause) {
                if (!controller.signal.aborted && cause instanceof ApiError && cause.status === 401) {
                    window.parent.postMessage({ type: "dxtv-team-canvas-expired", fromCanvasId: session.canvasId }, window.location.origin);
                }
            } finally {
                if (!controller.signal.aborted) timer = setTimeout(() => void refresh(), 3000);
            }
        };
        timer = setTimeout(() => void refresh(), 3000);
        return () => { controller.abort(); stopWatching(); clearTimeout(timer); };
    }, [session, namespaceVersion]);
    return null;
}

function TeamCanvasExit({ session }: { session: TeamCanvasSession }) {
    const navigate = useNavigate();
    const { pathname, search } = useLocation();
    const settings = isSettingsPath(pathname + search) ? pathname + search : undefined;
    const [error, setError] = useState("");
    useEffect(() => {
        let cancelled = false;
        void (async () => {
            const [{ syncLocalCanvasProjectToBackend }, { flushCanvasStorePersistence }] = await Promise.all([
                import("@/services/local-workspace-repository"), import("@/stores/canvas/use-canvas-store"),
            ]);
            if (session.auth.member.role !== "viewer") await syncLocalCanvasProjectToBackend(session.canvasId);
            await flushCanvasStorePersistence();
            if (!cancelled) window.parent.postMessage({ type: "dxtv-team-canvas-close", fromCanvasId: session.canvasId, settings }, window.location.origin);
        })().catch((cause: unknown) => {
            if (!cancelled) setError(cause instanceof Error ? cause.message : "画布保存未完成，请返回画布重试");
        });
        return () => { cancelled = true; };
    }, [session, settings]);
    return <div className="team-member-page"><div className="team-member-card team-member-form">
        {error ? <><Alert type="error" showIcon title="画布保存未完成" description={error} /><Button onClick={() => navigate(`/canvas/${encodeURIComponent(session.canvasId)}${session.auth.member.role === "viewer" ? "?readonly=1" : ""}`)}>返回画布</Button></> : "正在保存画布…"}
    </div></div>;
}

export function TeamCanvasFrame({ auth, id }: { auth: TeamSession; id: string }) {
    const [page, setPage] = useState<ComponentType | null>(null);
    const [legacyEditor, setLegacyEditor] = useState<ComponentType<{ auth: TeamSession; id: string; onClose: () => void; onExpired: () => void }> | null>(null);
    const [session, setSession] = useState<TeamCanvasSession>();
    const [error, setError] = useState("");
    const [queryClient] = useState(() => new QueryClient({ defaultOptions: { queries: { retry: false, refetchOnWindowFocus: false } } }));

    useEffect(() => {
        let cancelled = false;
        let current: TeamCanvasSession | undefined;
        let releaseLock: (() => void) | undefined;
        void (async () => {
            const member = await teamMemberMe(auth.session);
            if (member.id !== auth.member.id || member.teamId !== auth.member.teamId || !member.active) throw new Error("团队会话已变化，请重新进入团队");
            if (cancelled) return;
            if (member.role !== "viewer") {
                const suffix = `${member.teamId}:${member.id}:${id}`;
                releaseLock = await acquireCanvasLock(`team-canvas-draft:${suffix}`);
                if (cancelled) { releaseLock(); return; }
                const store = localForageInstance(APP_STATE_STORE_NAME);
                const draft = await store.getItem(`team-canvas-draft:${suffix}`);
                if (cancelled) return;
                if (draft !== null) {
                    releaseLock();
                    releaseLock = undefined;
                    const { TeamCanvasEditor } = await import("./member-canvas");
                    if (!cancelled) setLegacyEditor(() => TeamCanvasEditor);
                    return;
                }
            }
            current = startTeamCanvasSession({ session: auth.session, member }, id);
            setWorkspaceStorageScope(current.scope, { persist: false });
            const [{ applyUserSession }, { openLocalCanvasProjectFromBackend }, { default: CanvasPage }] = await Promise.all([
                import("@/lib/user-session"), import("@/services/local-workspace-repository"), import("@/pages/canvas/project"),
            ]);
            if (cancelled) return;
            await applyUserSession({
                contractVersion: 1,
                profile: "local",
                capabilities: { localAssets: true, providerCalls: false, canvasDelta: member.capabilities?.canvasDelta === true },
                user: { id: member.id, username: member.login, displayName: member.displayName, role: "user", status: "active" },
                workspace: { id: current.scope, name: "团队工作区", owner: "local", storage: "sqlite" },
                storageMode: "local",
                features: { shortDramaEnabled: true, taskCenterEnabled: true, customChannelsEnabled: false, frontendModelsEnabled: false, pluginCenterEnabled: false, systemPluginsVisibleToUsers: false },
            }, { persistScope: false });
            const project = await openLocalCanvasProjectFromBackend(id);
            if (!project) throw new Error("团队画布不存在或无权访问");
            if (cancelled) return;
            current.initialDocumentLoaded = true;
            setSession(current);
            setPage(() => CanvasPage);
        })().catch((cause: unknown) => {
            if (cancelled) return;
            if (cause instanceof ApiError && cause.status === 401) window.parent.postMessage({ type: "dxtv-team-canvas-expired", fromCanvasId: id }, window.location.origin);
            else setError(cause instanceof Error ? cause.message : "团队画布加载失败");
        });
        return () => {
            cancelled = true;
            releaseLock?.();
            if (current) {
                clearTeamResourceCache(current);
                endTeamCanvasSession(current);
            }
        };
    }, [auth, id]);

    if (error) return <main className="team-member-page"><div className="team-member-card team-member-form"><Alert type="error" showIcon title="团队画布无法打开" description={error} /><Button onClick={() => window.parent.postMessage({ type: "dxtv-team-canvas-close", fromCanvasId: id }, window.location.origin)}>返回团队</Button></div></main>;
    if (legacyEditor) {
        const LegacyEditor = legacyEditor;
        return <><Alert type="info" showIcon title="发现之前未处理的团队草稿或生成记录，请先核对并保存后重新打开画布。" /><LegacyEditor auth={auth} id={id} onClose={() => window.parent.postMessage({ type: "dxtv-team-canvas-close", fromCanvasId: id }, window.location.origin)} onExpired={() => window.parent.postMessage({ type: "dxtv-team-canvas-expired", fromCanvasId: id }, window.location.origin)} /></>;
    }
    if (!page || !session) return <main className="team-member-page"><div className="team-member-card">正在打开团队画布…</div></main>;
    const Page = page;
    const canvasRoute = `/canvas/${encodeURIComponent(id)}${session.auth.member.role === "viewer" ? "?readonly=1" : ""}`;
    return <QueryClientProvider client={queryClient}><MemoryRouter initialEntries={["/team", canvasRoute]} initialIndex={1}>
        <TeamCanvasWatch session={session} />
        <Routes>
            <Route path="/canvas/:id" element={<div className="app-user-workspace app-spatial-workspace h-dvh overflow-hidden"><Page /></div>} />
            <Route path="*" element={<TeamCanvasExit session={session} />} />
        </Routes>
    </MemoryRouter></QueryClientProvider>;
}
