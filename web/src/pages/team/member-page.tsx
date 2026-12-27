import { TeamAvailablePoints } from "@/components/team/team-available-points";
import { Alert, App, Button, Input } from "antd";
import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";

import { ApiError } from "@/services/api/request";
import { appearanceLogoURL, useAppearanceStore } from "@/stores/use-appearance-store";
import { systemSettingsPath, teamPointManagementPath } from "@/lib/hosted-system-config";
import { TeamLedgerCanvas } from "./team-ledger-canvas";
import { TeamPointAdministrationPage } from "./team-point-administration-page";
import { assignTeamCanvasProject, createAccountTeam, createTeamAsset, createTeamCanvas, createTeamProject, deleteTeamCanvas, deleteTeamProject, editTeamAsset, enterAccountTeam, joinAccountTeam, joinTeam, loginTeam, loginTeamAccount, logoutTeam, logoutTeamAccount, readTeamMedia, registerTeamAccount, renameTeamProject, teamAccountMe, teamAsset, teamAssets, teamCanvas, teamCanvases, teamMedia, teamPoints, teamPointUsage, teamProjects, uploadTeamMedia, type TeamAccountSession, type TeamAccountTeam, type TeamAsset, type TeamCanvas, type TeamMedia, type TeamProject, type TeamSession } from "@/services/api/team-member";
import { formatTeamPointUsage, teamPointEventLabel } from "@/services/api/team";
import { canManageAccountTeams, hasAccountSession, hasSystemConfigPermission, markAccountSession, setTeamAccountSession, useTeamAccountSession } from "@/services/team-account-session";
import { AdminCreateUserModal } from "@/components/team/admin-create-user-modal";
import { SystemAccountPermissions } from "@/components/team/system-account-permissions";
import { AppModal } from "@/components/ui/product/app-modal";
import { TeamSectionStatus, useTeamDashboardSection } from "./team-dashboard-section";
import { TeamMemberAdmin } from "./member-admin";
import { TeamCanvasHost } from "./team-canvas-host";
import { TeamVideoPreview } from "./member-video";
import { saveAs } from "file-saver";
import { TeamCanvasesGallery, TeamProjectsGallery } from "./team-gallery-cards";
import "./member-page.css";

const roles = { admin: "管理员", editor: "编辑成员", viewer: "查看成员" };

type AuthMode = "account-login" | "register" | "login" | "join";

function TeamBrand() {
    const appearance = useAppearanceStore(state => state.appearance);
    const logo = appearanceLogoURL(appearance, typeof document !== "undefined" && document.documentElement.classList.contains("dark") ? "dark" : "light");
    const [failed, setFailed] = useState("");
    return <div className="team-member-brand">
        {appearance.logoConfigured && logo && failed !== logo && <img className="me-2 inline-block size-5 object-contain align-middle" alt="" src={logo} referrerPolicy="no-referrer" onError={() => setFailed(logo)} />}
        {appearance.brandName} <span>团队空间</span>
    </div>;
}

export default function TeamMemberPage({ standalone = false }: { standalone?: boolean }) {
    const [auth, setAuth] = useState<TeamSession>();
    const account = useTeamAccountSession();
    const setAccount = setTeamAccountSession;
    const [restoring, setRestoring] = useState(hasAccountSession);
    const [mode, setMode] = useState<AuthMode>("account-login");
    const [teamId, setTeamId] = useState("");
    const [invitation, setInvitation] = useState("");
    const [login, setLogin] = useState("");
    const [displayName, setDisplayName] = useState("");
    const [password, setPassword] = useState("");
    const [busy, setBusy] = useState(false);
    const [error, setError] = useState("");
    const submitting = useRef(false);

    useEffect(() => {
        // 会话 Cookie 不区分端口：主界面登录后直接打开团队入口也应免重复登录。
        const expected = hasAccountSession();
        const controller = new AbortController();
        teamAccountMe("", controller.signal)
            .then(result => {
                if (controller.signal.aborted) return;
                markAccountSession(true);
                setAccount({ ...result, session: "" });
            })
            .catch((cause: unknown) => {
                if (controller.signal.aborted) return;
                if (cause instanceof ApiError && cause.status === 401) markAccountSession(false);
                else if (expected) setError("账号状态读取失败，请重新登录后重试。");
            })
            .finally(() => { if (!controller.signal.aborted) setRestoring(false); });
        return () => controller.abort();
    }, []);

    const submit = async (event: FormEvent) => {
        event.preventDefault();
        if (submitting.current) return;
        submitting.current = true; setBusy(true); setError("");
        try {
            if (mode === "register") {
                const result = await registerTeamAccount(login.trim(), displayName.trim(), password);
                markAccountSession(true); setPassword(""); setAccount({ ...result, session: "" });
            } else if (mode === "account-login") {
                const result = await loginTeamAccount(login.trim(), password);
                markAccountSession(true); setPassword(""); setAccount({ ...result, session: "" });
            } else {
                const result = mode === "join"
                    ? await joinTeam(invitation.trim(), login.trim(), displayName.trim(), password)
                    : await loginTeam(teamId.trim(), login.trim(), password);
                setPassword(""); setInvitation(""); setAuth(result);
            }
        } catch (cause) {
            setError(cause instanceof Error ? cause.message : "登录失败，请检查后重试");
        } finally { submitting.current = false; setBusy(false); }
    };
    const switchMode = (next: AuthMode) => { setMode(next); setPassword(""); setInvitation(""); setError(""); };
    const leaveTeam = async () => {
        if (!auth) return;
        const token = auth.session;
        setAuth(undefined); setPassword(""); setError("");
        if (!account) setMode("login");
        try { await logoutTeam(token); }
        catch { setError("退出结果未确认，请联系团队管理员停用该会话。"); }
    };
    const leaveAccount = async () => {
        if (!account || busy) return;
        const token = account.session;
        setBusy(true); setAccount(undefined); setMode("account-login"); setPassword(""); setError("");
        try {
            await logoutTeamAccount(token, account.user.id);
            try {
                const remaining = await teamAccountMe("");
                markAccountSession(true);
                setAccount({ ...remaining, session: "" });
            } catch (cause) {
                if (cause instanceof ApiError && cause.status === 401) markAccountSession(false);
                else setError("账号状态读取失败，请重新登录后重试。");
            }
        } catch { setError("退出结果未确认，请重新登录后核对。"); }
        finally { setBusy(false); }
    };
    const expired = useCallback(() => {
        setAuth(undefined); setPassword("");
        if (account) setError("团队会话已失效，请重新进入团队。");
        else { setMode("login"); setError("登录已失效，请重新登录。"); }
    }, [account]);
    if (restoring) return <main className="team-member-page team-member-auth"><div className="team-member-card team-member-login">正在恢复账号…</div></main>;
    if (auth) return <TeamDashboard key={auth.member.id} auth={auth} pointManager={standalone && account?.user.isSuperAdmin === true} onLeave={() => void leaveTeam()} onExpired={expired} />;
    const query = new URLSearchParams(window.location.search);
    const linkedTeam = query.get("team");
    const linkedCanvas = query.get("openCanvas");
    if (account && standalone && linkedTeam && linkedCanvas) {
        return <TeamLedgerCanvas key={`${account.user.id}:${linkedTeam}:${linkedCanvas}`} account={account} teamId={linkedTeam} canvasId={linkedCanvas} />;
    }
    if (account && standalone && query.get("manage") === "points") {
        return <TeamPointAdministrationPage key={account.user.id} account={account} />;
    }
    if (account) return <TeamAccountHome account={account} standalone={standalone} onEntered={next => { setAuth(next); setError(""); }} onLeave={() => void leaveAccount()} onExpired={() => { markAccountSession(false); setAccount(undefined); setMode("account-login"); setPassword(""); setError("账号登录已失效，请重新登录。"); }} />;

    const accountMode = mode === "account-login" || mode === "register";
    return <main className="team-member-page team-member-auth">
        <div className="team-member-card team-member-login">
            <TeamBrand />
            <h1>{mode === "register" ? "注册账号" : mode === "join" ? "加入团队" : mode === "login" ? "登录团队" : "登录"}</h1>
            <p className="team-member-muted">{mode === "register" ? "注册后即可使用个人工作台，也可创建或加入团队。" : mode === "account-login" ? "登录后使用个人工作台或管理团队。" : mode === "join" ? "使用管理员提供的一次性邀请码创建成员账号。" : "输入团队编号和成员账号。"}</p>
            {error ? <Alert type="error" showIcon title={error} /> : null}
            <form onSubmit={event => void submit(event)} className="team-member-form">
                {mode === "join" ? <label>邀请码<Input aria-label="邀请码" value={invitation} autoComplete="off" required disabled={busy} onChange={event => setInvitation(event.target.value)} /></label> : null}
                {mode === "login" ? <label>团队编号<Input aria-label="团队编号" value={teamId} autoComplete="organization" required disabled={busy} onChange={event => setTeamId(event.target.value)} /></label> : null}
                <label>{accountMode ? "账号" : "成员账号"}<Input aria-label={accountMode ? "账号" : "成员账号"} value={login} autoComplete="username" required disabled={busy} onChange={event => setLogin(event.target.value)} /></label>
                {mode === "register" || mode === "join" ? <label>显示名称<Input aria-label="显示名称" value={displayName} required disabled={busy} onChange={event => setDisplayName(event.target.value)} /></label> : null}
                <label>密码<Input.Password aria-label="密码" value={password} autoComplete={mode === "register" || mode === "join" ? "new-password" : "current-password"} required disabled={busy} onChange={event => setPassword(event.target.value)} /></label>
                {mode === "register" || mode === "join" ? <span className="team-member-muted">密码至少 12 个字节。</span> : null}
                <Button type="primary" htmlType="submit" loading={busy} block>{mode === "register" ? "注册并登录" : mode === "join" ? "加入团队" : "登录"}</Button>
                {mode === "account-login" ? <>
                    <Button type="text" disabled={busy} onClick={() => switchMode("register")}>注册账号</Button>
                    <Button type="text" disabled={busy} onClick={() => switchMode("login")}>按团队编号登录</Button>
                    <Button type="text" disabled={busy} onClick={() => switchMode("join")}>直接用邀请码加入</Button>
                </> : null}
                {mode === "register" ? <Button type="text" disabled={busy} onClick={() => switchMode("account-login")}>已有账号，登录</Button> : null}
                {mode === "login" ? <>
                    <Button type="text" disabled={busy} onClick={() => switchMode("account-login")}>账号登录</Button>
                    <Button type="text" disabled={busy} onClick={() => switchMode("join")}>使用邀请码加入</Button>
                </> : null}
                {mode === "join" ? <>
                    <Button type="text" disabled={busy} onClick={() => switchMode("account-login")}>已有账号，登录</Button>
                    <Button type="text" disabled={busy} onClick={() => switchMode("login")}>按团队编号登录</Button>
                </> : null}
            </form>
        </div>
    </main>;
}

function TeamAccountHome({ account, standalone, onEntered, onLeave, onExpired }: { account: TeamAccountSession; standalone: boolean; onEntered: (next: TeamSession) => void; onLeave: () => void; onExpired: () => void }) {
    const [teams, setTeams] = useState<TeamAccountTeam[]>(account.teams);
    const [teamName, setTeamName] = useState("");
    const [joinCode, setJoinCode] = useState("");
    const [busy, setBusy] = useState(false);
    const [error, setError] = useState("");
    const [notice, setNotice] = useState("");
    const [createUserOpen, setCreateUserOpen] = useState(false);
    const [permissionsOpen, setPermissionsOpen] = useState(false);
    const action = useRef(false);

    useEffect(() => {
        const controller = new AbortController();
        teamAccountMe(account.session, controller.signal, account.user.id)
            .then(result => { if (!controller.signal.aborted) setTeams(result.teams); })
            .catch((cause: unknown) => {
                if (controller.signal.aborted) return;
                if (cause instanceof ApiError && cause.status === 401) onExpired();
                else setError(cause instanceof Error ? cause.message : "团队列表读取失败");
            });
        return () => controller.abort();
    }, [account.session, account.user.id, onExpired]);

    const run = async (operation: () => Promise<void>) => {
        if (action.current) return;
        action.current = true; setBusy(true); setError("");
        try { await operation(); }
        catch (cause) {
            if (cause instanceof ApiError && cause.status === 401) onExpired();
            else setError(cause instanceof Error ? cause.message : "操作失败，请重试");
        } finally { action.current = false; setBusy(false); }
    };
    const enter = (item: TeamAccountTeam) => void run(async () => { onEntered(await enterAccountTeam(account.session, item.teamId, account.user.id)); });
    const create = () => {
        const name = teamName.trim();
        if (!name) return;
        void run(async () => {
            const result = await createAccountTeam(account.session, name, account.user.id);
            setTeamName("");
            onEntered({ member: result.member, session: result.session });
        });
    };
    const join = () => {
        const code = joinCode.trim();
        if (!code) return;
        void run(async () => {
            const result = await joinAccountTeam(account.session, code, account.user.id);
            setJoinCode("");
            onEntered(result);
        });
    };

    return <main className="team-member-page team-member-auth">
        <div className="team-member-card team-member-login">
            <TeamBrand />
            <h1>你好，{account.user.displayName}</h1>
            <p className="team-member-muted">账号 {account.user.login} · 在个人工作区创作，或与团队协作。</p>
            {error ? <Alert type="error" showIcon title={error} /> : null}
            {notice ? <Alert type="success" showIcon title={notice} /> : null}
            <Button type="primary" href={`/?account=${encodeURIComponent(account.user.id)}`} disabled={busy} block>进入个人工作台</Button>
            {standalone && (hasSystemConfigPermission(account, "channels") || hasSystemConfigPermission(account, "points")) && <Button href={systemSettingsPath} disabled={busy} block>系统配置</Button>}
            {standalone && account.user.isSuperAdmin && <Button href={teamPointManagementPath} disabled={busy} block>团队积分</Button>}
            {account.user.isSuperAdmin ? <Button disabled={busy} onClick={() => setCreateUserOpen(true)} block>开通成员账号</Button> : null}
            {standalone && account.user.isSuperAdmin ? <Button disabled={busy} onClick={() => setPermissionsOpen(true)} block>账号权限</Button> : null}
            <section className="team-member-form" id="team-management" aria-label="我的团队">
                <strong>{standalone && window.location.hash === "#team-management" && canManageAccountTeams({ user: account.user, teams }) ? "团队管理" : "我的团队"}</strong>
                {teams.length === 0 ? <span className="team-member-muted">还没有团队，创建一个或凭邀请码加入。</span> : null}
                {teams.map(item => <div key={item.teamId} style={{ display: "flex", alignItems: "center", gap: 8 }}>
                    <span style={{ flex: 1, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>{item.teamName} <span className="team-member-muted">（{roles[item.role]}）</span></span>
                    <Button size="small" disabled={busy || !item.active} onClick={() => enter(item)}>{item.active ? "进入团队" : "已停用"}</Button>
                </div>)}
            </section>
            <form className="team-member-form" onSubmit={event => { event.preventDefault(); create(); }}>
                <label>创建团队<Input aria-label="新团队名称" value={teamName} placeholder="团队名称" required disabled={busy} onChange={event => setTeamName(event.target.value)} /></label>
                <Button htmlType="submit" loading={busy} block>创建团队</Button>
            </form>
            <form className="team-member-form" onSubmit={event => { event.preventDefault(); join(); }}>
                <label>加入团队<Input aria-label="团队邀请码" value={joinCode} placeholder="管理员提供的一次性邀请码" autoComplete="off" required disabled={busy} onChange={event => setJoinCode(event.target.value)} /></label>
                <Button htmlType="submit" loading={busy} block>使用邀请码加入</Button>
            </form>
            <Button type="text" disabled={busy} onClick={onLeave}>退出登录</Button>
            {standalone && account.user.isSuperAdmin ? (
                <AppModal title="账号权限" open={permissionsOpen} width={860} footer={null} scrollBody onCancel={() => setPermissionsOpen(false)}>
                    <SystemAccountPermissions />
                </AppModal>
            ) : null}
            <AdminCreateUserModal
                open={createUserOpen}
                session={account.session}
                accountId={account.user.id}
                onClose={() => setCreateUserOpen(false)}
                onCreated={(created) => setNotice(`已开通成员账号「${created.displayName}」（${created.login}），请向其发放团队邀请码。`)}
            />
        </div>
    </main>;
}

function TeamDashboard({ auth, pointManager, onLeave, onExpired }: { auth: TeamSession; pointManager: boolean; onLeave: () => void; onExpired: () => void }) {
    const { modal } = App.useApp();
    const [refresh, setRefresh] = useState(0);
    const pointsSection = useTeamDashboardSection(auth.session, refresh, onExpired, teamPoints);
    const usageSection = useTeamDashboardSection(auth.session, refresh, onExpired, teamPointUsage);
    const projectSection = useTeamDashboardSection(auth.session, refresh, onExpired, teamProjects);
    const canvasSection = useTeamDashboardSection(auth.session, refresh, onExpired, teamCanvases);
    const assetSection = useTeamDashboardSection(auth.session, refresh, onExpired, teamAssets);
    const fileSection = useTeamDashboardSection(auth.session, refresh, onExpired, teamMedia);
    const points = pointsSection.data;
    const usage = usageSection.data ?? [];
    const projects = projectSection.data ?? [];
    const canvases = canvasSection.data ?? [];
    const assets = assetSection.data ?? [];
    const media = fileSection.data ?? [];
    const [projectName, setProjectName] = useState("");
    const [projectKeyword, setProjectKeyword] = useState("");
    const [editingProject, setEditingProject] = useState("");
    const [renameProjectName, setRenameProjectName] = useState("");
    const [activeCanvasId, setActiveCanvasId] = useState("");
    const [canvasName, setCanvasName] = useState("");
    const [canvasKeyword, setCanvasKeyword] = useState("");
    const [projectFilter, setProjectFilter] = useState("all");
    const [canvasUncertain, setCanvasUncertain] = useState(false);
    const canvasIntent = useRef<{ id: string; title: string } | null>(null);
    const [editingAsset, setEditingAsset] = useState<TeamAsset>();
    const [editAssetTitle, setEditAssetTitle] = useState("");
    const [editAssetContent, setEditAssetContent] = useState("");
    const [file, setFile] = useState<File>();
    const fileInputRef = useRef<HTMLInputElement>(null);
    const [uploadUncertain, setUploadUncertain] = useState(false);
    const uploadIntent = useRef<{ file: File; operationId: string } | null>(null);
    const [assetTitle, setAssetTitle] = useState("");
    const [textContent, setTextContent] = useState("");
    const [busy, setBusy] = useState(false);
    const [error, setError] = useState("");
    const [notice, setNotice] = useState("");
    const [preview, setPreview] = useState<{ url: string; type: string; id: string }>();
    const action = useRef(false);
    const editable = auth.member.role !== "viewer";

    useEffect(() => () => { if (preview?.url) URL.revokeObjectURL(preview.url); }, [preview]);

    const refreshProjectCanvases = () => { projectSection.retry(); canvasSection.retry(); };
    const run = async (operation: () => Promise<void>, success: string, refreshSection?: () => void) => {
        if (action.current) return;
        action.current = true; setBusy(true); setError(""); setNotice("");
        try { await operation(); setNotice(success); refreshSection?.(); }
        catch (cause) {
            if (cause instanceof ApiError && cause.status === 401) onExpired();
            else setError(cause instanceof Error ? cause.message : "操作结果未确认，请刷新后核对");
        } finally { action.current = false; setBusy(false); }
    };
    const createProject = () => {
        const name = projectName.trim();
        if (!name) return;
        void run(async () => {
            try { await createTeamProject(auth.session, name); }
            catch (cause) {
                if (cause instanceof ApiError && cause.status && cause.status < 500) throw cause;
                setRefresh(value => value + 1);
                throw new Error("项目创建结果未确认，请刷新项目列表后核对。");
            }
            setProjectName("");
        }, "项目已创建。", projectSection.retry);
    };
    const renameProject = (item: TeamProject) => {
        const name = renameProjectName.trim();
        if (!name) return;
        void run(async () => {
            try { await renameTeamProject(auth.session, item.id, name, item.revision); }
            catch (cause) {
                if (cause instanceof ApiError && cause.status && cause.status < 500) {
                    if (cause.status === 409) setRefresh(value => value + 1);
                    throw cause;
                }
                try {
                    const current = await teamProjects(auth.session);
                    if (current.some(project => project.id === item.id && project.name === name)) { setEditingProject(""); return; }
                } catch (readError) {
                    if (readError instanceof ApiError && readError.status === 401) throw readError;
                }
                setRefresh(value => value + 1);
                throw new Error("项目改名结果未确认，请刷新列表后核对。");
            }
            setEditingProject("");
        }, "项目名称已更新。", projectSection.retry);
    };
    const removeProject = (item: TeamProject) => modal.confirm({
        title: `删除项目“${item.name}”？`,
        content: "项目内的章节、分镜等数据会被删除；团队画布和素材会保留，画布将移出项目。进行中的任务完成或取消后才能删除。",
        okText: "删除项目", cancelText: "取消",
        onOk: () => run(async () => {
            try { await deleteTeamProject(auth.session, item.id, item.revision); }
            catch (cause) {
                if (cause instanceof ApiError && cause.status && cause.status < 500) {
                    if (cause.status === 409) setRefresh(value => value + 1);
                    throw cause;
                }
                try {
                    const current = await teamProjects(auth.session);
                    if (!current.some(project => project.id === item.id)) return;
                } catch (readError) {
                    if (readError instanceof ApiError && readError.status === 401) throw readError;
                }
                setRefresh(value => value + 1);
                throw new Error("项目删除结果未确认，请刷新列表后核对。");
            }
        }, "项目已删除，关联画布和素材已保留。", refreshProjectCanvases),
    });
    const assignCanvas = (item: TeamCanvas, projectId: string) => {
        if (!Number.isSafeInteger(item.revision) || !item.revision) { setError("画布版本无效，请刷新后重试。"); return; }
        void run(async () => {
            try { await assignTeamCanvasProject(auth.session, item.id, projectId, item.revision!); }
            catch (cause) {
                if (cause instanceof ApiError && cause.status && cause.status < 500) {
                    if (cause.status === 409) setRefresh(value => value + 1);
                    throw cause;
                }
                try {
                    const current = await teamCanvas(auth.session, item.id);
                    if ((current.projectId || "") === projectId) return;
                } catch (readError) {
                    if (readError instanceof ApiError && readError.status === 401) throw readError;
                }
                setRefresh(value => value + 1);
                throw new Error("画布项目归属未确认，请刷新列表后核对。");
            }
        }, "画布项目归属已更新。", refreshProjectCanvases);
    };
    const removeCanvas = (item: TeamCanvas) => {
        if (!Number.isSafeInteger(item.revision) || !item.revision) { setError("画布版本无效，请刷新后重试。"); return; }
        modal.confirm({
            title: `删除画布“${item.title || "未命名画布"}”？`,
            content: "画布和其中的节点将被删除，团队素材和已完成的任务记录会保留。其他成员尚未保存的草稿无法自动恢复；存在进行中或待结算任务时不能删除。",
            okText: "删除画布", cancelText: "取消",
            onOk: () => run(async () => {
                try { await deleteTeamCanvas(auth.session, item.id, item.revision!); }
                catch (cause) {
                    if (cause instanceof ApiError && cause.status && cause.status < 500 && cause.status !== 408) {
                        if (cause.status === 409) {
                            try { canvasSection.setData(await teamCanvases(auth.session)); }
                            catch (readError) { if (readError instanceof ApiError && readError.status === 401) throw readError; }
                        }
                        throw cause;
                    }
                    try { await teamCanvas(auth.session, item.id); }
                    catch (readError) {
                        if (readError instanceof ApiError && readError.status === 404) return;
                        if (readError instanceof ApiError && readError.status === 401) throw readError;
                    }
                    throw new Error("画布删除结果未确认，请刷新列表后核对。");
                }
            }, "画布已删除，团队素材和任务记录已保留。", refreshProjectCanvases),
        });
    };
    const createCanvas = () => {
        const intent = canvasIntent.current || (canvasName.trim() ? { id: crypto.randomUUID(), title: canvasName.trim() } : null);
        if (!intent) return;
        canvasIntent.current = intent;
        void run(async () => {
            try { await createTeamCanvas(auth.session, intent.id, intent.title); }
            catch (cause) {
                if (cause instanceof ApiError && cause.status === 401) throw cause;
                if (cause instanceof ApiError && [400, 403].includes(cause.status || 0)) { canvasIntent.current = null; setCanvasUncertain(false); throw cause; }
                try {
                    const existing = await teamCanvas(auth.session, intent.id);
                    if (existing.id !== intent.id) throw new Error("画布编号不匹配");
                } catch {
                    setCanvasUncertain(true);
                    throw new Error("画布创建结果未确认，请使用“核对并重试”或刷新列表查看。");
                }
            }
            canvasIntent.current = null; setCanvasUncertain(false); setCanvasName(""); setActiveCanvasId(intent.id);
        }, "画布已创建。", refreshProjectCanvases);
    };
    const upload = () => {
        if (!file) return;
        const intent = uploadIntent.current || { file, operationId: crypto.randomUUID() };
        uploadIntent.current = intent;
        void run(async () => {
            try { await uploadTeamMedia(auth.session, intent.file, intent.operationId); }
            catch (cause) {
                if (cause instanceof ApiError && cause.status && cause.status < 500 && cause.status !== 408) throw cause;
                setUploadUncertain(true);
                throw new Error("文件上传结果未确认，请使用“核对并重试”继续原上传。");
            }
            uploadIntent.current = null; setUploadUncertain(false); setFile(undefined);
        }, "文件已上传，可在下方保存为素材。", fileSection.retry);
    };
    const saveMedia = (item: TeamMedia) => {
        const title = assetTitle.trim();
        if (!title) { setError("请填写素材名称。"); return; }
        if (item.kind !== "image" && item.kind !== "video" && item.kind !== "audio") { setError("此文件类型暂不能保存为媒体素材。"); return; }
        void run(async () => {
            await createTeamAsset(auth.session, { id: `team-${item.id}`, kind: item.kind, title, coverUrl: "", tags: [], data: { storageKey: `resource:${item.id}`, width: item.width, height: item.height, bytes: item.size, mimeType: item.mimeType } });
            setAssetTitle("");
        }, "素材已保存。", assetSection.retry);
    };
    const saveText = () => {
        const title = assetTitle.trim();
        if (!title || !textContent.trim()) { setError("请填写素材名称和文字内容。"); return; }
        void run(async () => {
            await createTeamAsset(auth.session, { id: crypto.randomUUID(), kind: "text", title, coverUrl: "", tags: [], data: { content: textContent } });
            setAssetTitle(""); setTextContent("");
        }, "文字素材已保存。", assetSection.retry);
    };
    const saveAssetEdit = () => {
        if (!editingAsset) return;
        const title = editAssetTitle.trim();
        const content = editingAsset.kind === "text" ? editAssetContent : undefined;
        if (!title || (content !== undefined && !content.trim())) return;
        void run(async () => {
            try { await editTeamAsset(auth.session, editingAsset, title, content); }
            catch (cause) {
                if (cause instanceof ApiError && cause.status && cause.status < 500 && cause.status !== 408) {
                    if (cause.status === 409) {
                        try { assetSection.setData(await teamAssets(auth.session)); }
                        catch (readError) {
                            if (readError instanceof ApiError && readError.status === 401) throw readError;
                            throw new Error("素材已被其他成员修改，请刷新列表后重新编辑。");
                        }
                    }
                    throw cause;
                }
                try {
                    const current = await teamAsset(auth.session, editingAsset.id);
                    assetSection.setData(items => items?.map(item => item.id === current.id ? current : item));
                    if (current.title === title && (content === undefined || current.data?.content === content)) { setEditingAsset(undefined); return; }
                } catch (readError) {
                    if (readError instanceof ApiError && readError.status === 401) throw readError;
                }
                throw new Error("素材修改结果未确认，请刷新后核对。");
            }
            setEditingAsset(undefined);
        }, "素材已更新。", assetSection.retry);
    };
    const showMedia = (item: TeamMedia) => {
        if (item.kind === "video" || item.mimeType?.startsWith("video/")) {
            setPreview({ url: "", type: "video/", id: item.id });
            return;
        }
        void run(async () => {
            const blob = await readTeamMedia(auth.session, item.id);
            setPreview({ url: URL.createObjectURL(blob), type: blob.type, id: item.id });
        }, "文件已读取。");
    };

    if (activeCanvasId) return <TeamCanvasHost auth={auth} id={activeCanvasId} onExpired={onExpired} onSwitch={setActiveCanvasId} onClose={() => { setActiveCanvasId(""); setRefresh(value => value + 1); }} />;

    return <main className="team-member-page">
        <header className="team-member-header">
            <div><TeamBrand /><p className="team-member-muted">{auth.member.displayName} · {roles[auth.member.role]}</p></div>
            <div className="team-member-actions"><Button disabled={busy} onClick={() => setRefresh(value => value + 1)}>刷新</Button><Button disabled={busy} onClick={onLeave}>退出</Button></div>
        </header>
        <div className="team-member-content">
            <Alert type="info" showIcon title="团队画布支持文字、图片和音视频素材，并可生成图片、视频和配音；视频参考素材需要管理员配置对应积分。" />
            {error ? <Alert type="error" showIcon title={error} /> : null}
            {notice ? <Alert type="success" showIcon title={notice} /> : null}
            {auth.member.role === "admin" ? <TeamMemberAdmin auth={auth} usage={usage} onExpired={onExpired} /> : null}
            <div className="team-member-grid">
                <section className="team-member-card team-member-card--wide team-member-points-card">
                    <div className="team-member-section-head">
                        <h2>团队积分</h2>
                        {pointManager && <Button size="small" href={`${teamPointManagementPath}&team=${encodeURIComponent(auth.member.teamId)}`}>管理团队积分</Button>}
                    </div>
                    <TeamSectionStatus title="团队积分" section={pointsSection} />
                    <TeamSectionStatus title="成员用量" section={usageSection} />
                    <div className="team-member-points-content">
                        <div className="team-member-points-summary">
                            <strong className="team-member-balance">{points?.account.balance ?? "—"} <small>积分</small></strong>
                            <p className="team-member-muted">团队编号：{auth.member.teamId}</p>
                            {usage.find(item => item.memberId === auth.member.id) ? <p className="team-member-muted">我的生成：{formatTeamPointUsage(usage.find(item => item.memberId === auth.member.id)!)}</p> : null}
                            <TeamAvailablePoints session={auth.session} required={0} refresh={refresh} />
                        </div>
                        {points?.events.length ? (
                            <ul className="team-member-list team-member-point-events" aria-label="积分记录">
                                {points.events.map(event => <li key={event.id}>
                                    <span>{teamPointEventLabel(event.kind)}{event.amount ? ` ${event.amount > 0 ? "+" : ""}${event.amount} 积分` : ""}</span>
                                    <time className="team-member-muted" dateTime={event.createdAt}>{new Date(event.createdAt).toLocaleString()}</time>
                                </li>)}
                            </ul>
                        ) : points && <p className="team-member-muted">暂无积分记录</p>}
                    </div>
                </section>
                <TeamSectionStatus title="团队项目" section={projectSection} />
                {projectSection.data && <TeamProjectsGallery
                    session={auth.session}
                    projects={projects}
                    canvases={canvases}
                    editable={editable}
                    isAdmin={auth.member.role === "admin"}
                    busy={busy}
                    loading={projectSection.loading}
                    projectName={projectName}
                    keyword={projectKeyword}
                    selectedFilter={projectFilter}
                    editingProject={editingProject}
                    renameProjectName={renameProjectName}
                    onKeywordChange={setProjectKeyword}
                    onSelectFilter={setProjectFilter}
                    onProjectNameChange={setProjectName}
                    onCreateProject={createProject}
                    onStartRename={(item) => { setEditingProject(item.id); setRenameProjectName(item.name); }}
                    onRenameValueChange={setRenameProjectName}
                    onSaveRename={renameProject}
                    onCancelRename={() => setEditingProject("")}
                    onRemoveProject={removeProject}
                />}
                <TeamSectionStatus title="团队画布" section={canvasSection} />
                {canvasSection.data && <TeamCanvasesGallery
                    session={auth.session}
                    canvases={canvases}
                    projects={projects}
                    editable={editable}
                    isAdmin={auth.member.role === "admin"}
                    busy={busy}
                    loading={canvasSection.loading}
                    projectsReady={Boolean(projectSection.data) && !projectSection.error}
                    canvasName={canvasName}
                    canvasUncertain={canvasUncertain}
                    keyword={canvasKeyword}
                    selectedFilter={projectFilter}
                    onKeywordChange={setCanvasKeyword}
                    onSelectFilter={setProjectFilter}
                    onCanvasNameChange={setCanvasName}
                    onCreateCanvas={createCanvas}
                    onAssignProject={assignCanvas}
                    onOpenCanvas={setActiveCanvasId}
                    onRemoveCanvas={removeCanvas}
                />}
                <section className="team-member-card"><h2>团队素材</h2>
                    <TeamSectionStatus title="团队素材" section={assetSection} />
                    {assets.length ? <ul className="team-member-list team-member-asset-list">{assets.map(item => <li key={item.id}>
                        {item.kind === "text" && item.data?.content ? <details><summary>{item.title || "未命名素材"}</summary><p className="team-member-text">{item.data.content}</p></details> : <strong>{item.title || "未命名素材"}</strong>}
                        <div className="team-member-actions"><span className="team-member-muted">{item.kind}</span>{editable && editingAsset?.id !== item.id ? <Button size="small" disabled={busy || assetSection.loading || !!editingAsset} onClick={() => { setEditingAsset(item); setEditAssetTitle(item.title); setEditAssetContent(item.data?.content || ""); }}>编辑素材</Button> : null}</div>
                        {editable && editingAsset?.id === item.id ? <div className="team-member-form team-member-asset-edit"><label>素材新名称<Input aria-label="素材新名称" value={editAssetTitle} maxLength={120} disabled={busy} onChange={event => setEditAssetTitle(event.target.value)} /></label>{item.kind === "text" ? <label>修改文字内容<Input.TextArea aria-label="修改文字内容" value={editAssetContent} maxLength={50000} rows={3} disabled={busy} onChange={event => setEditAssetContent(event.target.value)} /></label> : null}<div className="team-member-actions"><Button disabled={busy || !editAssetTitle.trim() || (item.kind === "text" && !editAssetContent.trim())} onClick={saveAssetEdit}>保存修改</Button><Button disabled={busy} onClick={() => setEditingAsset(undefined)}>取消编辑</Button></div></div> : null}
                    </li>)}</ul> : assetSection.data && <p className="team-member-muted">暂无团队素材</p>}
                    {editable ? <div className="team-member-form"><label>素材名称<Input aria-label="素材名称" value={assetTitle} maxLength={120} disabled={busy} onChange={event => setAssetTitle(event.target.value)} /></label><label>文字素材内容<Input.TextArea aria-label="文字素材内容" value={textContent} maxLength={50000} rows={3} disabled={busy} onChange={event => setTextContent(event.target.value)} /></label><Button disabled={busy || !assetTitle.trim() || !textContent.trim()} onClick={saveText}>保存文字素材</Button></div> : null}
                </section>
                <section className="team-member-card team-member-file-card"><h2>团队文件</h2>
                    <TeamSectionStatus title="团队文件" section={fileSection} />
                    {editable ? <div className="team-member-actions team-member-upload">
                        <input ref={fileInputRef} aria-label="选择文件" type="file" hidden disabled={busy} onChange={event => { setFile(event.currentTarget.files?.[0]); uploadIntent.current = null; setUploadUncertain(false); event.currentTarget.value = ""; }} />
                        <Button disabled={busy} onClick={() => fileInputRef.current?.click()}>选择文件</Button>
                        <Button type="primary" disabled={!file || busy} loading={busy} onClick={upload}>{uploadUncertain ? "核对并重试" : "上传文件"}</Button>
                        {file ? <span className="team-member-muted team-member-upload-name">{file.name}</span> : null}
                    </div> : null}
                    {media.length ? <ul className="team-member-list team-member-file-list">{media.map(item => {
                        const saved = assets.some(asset => asset.data?.storageKey === `resource:${item.id}`);
                        return <li key={item.id}>
                            <span className="team-member-file">{item.kind} · {item.id}</span>
                            <div className="team-member-actions">
                                {editable && item.kind !== "file" && !saved ? <Button size="small" disabled={busy || !assetSection.data || Boolean(assetSection.error)} onClick={() => saveMedia(item)}>保存为素材</Button> : null}
                                <Button size="small" disabled={busy} onClick={() => showMedia(item)}>查看</Button>
                            </div>
                        </li>;
                    })}</ul> : fileSection.data && <p className="team-member-muted">暂无团队文件</p>}
                    {preview ? <div className="team-member-preview">
                        {preview.type.startsWith("image/") ? <img src={preview.url} alt="团队文件预览" />
                            : preview.type.startsWith("video/") ? <TeamVideoPreview open session={auth.session} storageKey={"resource:" + preview.id} onExpired={onExpired} />
                            : preview.type.startsWith("audio/") ? <audio src={preview.url} controls /> : null}
                        {preview.url ? <a href={preview.url} download={preview.id}>下载文件</a>
                            : <Button size="small" disabled={busy} onClick={() => void run(async () => {
                                saveAs(await readTeamMedia(auth.session, preview.id), preview.id);
                            }, "已请求下载原文件。")}>下载文件</Button>}
                    </div> : null}
                </section>
            </div>
        </div>
    </main>;
}
