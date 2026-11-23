import { KeyRound, LoaderCircle, LogOut, UserRound, Users } from "lucide-react";
import { Alert, App, Button, Dropdown, Input } from "antd";
import { useEffect, useRef, useState, type FormEvent } from "react";
import { useNavigate } from "react-router";

import { AccountSettingsModal } from "@/components/account-settings/account-settings-modal";
import { AppModal } from "@/components/ui/product/app-modal/app-modal";
import { cn } from "@/lib/utils";
import { ApiError } from "@/services/api/request";
import { changeTeamAccountPassword, loginTeamAccount, logoutTeamAccount, registerTeamAccount, teamAccountMe } from "@/services/api/team-member";
import { hasAccountSession, markAccountSession, setTeamAccountSession, useTeamAccountSession } from "@/services/team-account-session";

export function WorkspaceTeamAccount({ collapsed }: { collapsed: boolean }) {
    const navigate = useNavigate();
    const { message } = App.useApp();
    const account = useTeamAccountSession();
    const setAccount = setTeamAccountSession;
    const [restoring, setRestoring] = useState(hasAccountSession);
    const [authOpen, setAuthOpen] = useState(false);
    const [menuOpen, setMenuOpen] = useState(false);
    const [beefOpen, setBeefOpen] = useState(false);
    const [passwordOpen, setPasswordOpen] = useState(false);
    const [oldPassword, setOldPassword] = useState("");
    const [newPassword, setNewPassword] = useState("");
    const [passwordError, setPasswordError] = useState("");
    const [passwordBusy, setPasswordBusy] = useState(false);
    const [mode, setMode] = useState<"login" | "register">("login");
    const [login, setLogin] = useState("");
    const [displayName, setDisplayName] = useState("");
    const [password, setPassword] = useState("");
    const [busy, setBusy] = useState(false);
    const [error, setError] = useState("");
    const submitting = useRef(false);

    useEffect(() => {
        // 会话 Cookie 不区分端口：即使本origin没有登录标记（例如先在独立团队入口登录），
        // 也尝试恢复，避免主界面要求重复登录。
        const expected = hasAccountSession();
        const controller = new AbortController();
        teamAccountMe("", controller.signal)
            .then(result => {
                if (controller.signal.aborted) return;
                markAccountSession(true);
                setAccount({ ...result, session: "" });
                setAuthOpen(false);
            })
            .catch((cause: unknown) => {
                if (controller.signal.aborted) return;
                if (cause instanceof ApiError && cause.status === 401) { markAccountSession(false); setAccount(undefined); }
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
            const result = mode === "register"
                ? await registerTeamAccount(login.trim(), displayName.trim(), password)
                : await loginTeamAccount(login.trim(), password);
            markAccountSession(true);
            setAccount({ ...result, session: "" });
            setPassword("");
            setAuthOpen(false);
            message.success(mode === "register" ? "注册成功，已登录" : "登录成功");
        } catch (cause) {
            setError(cause instanceof Error ? cause.message : "登录失败，请检查后重试");
        } finally { submitting.current = false; setBusy(false); }
    };

    const leave = async () => {
        if (!account || busy) return;
        setBusy(true);
        const previous = account;
        setAccount(undefined);
        try {
            await logoutTeamAccount(previous.session, previous.user.id);
            try {
                const remaining = await teamAccountMe("", undefined, previous.user.id);
                markAccountSession(true);
                setAccount({ ...remaining, session: "" });
            } catch (cause) {
                if (cause instanceof ApiError && cause.status === 401) { markAccountSession(false); setAccount(undefined); }
                else { markAccountSession(false); message.error("退出后账号状态读取失败，请重新登录核对。"); }
            }
        } catch {
            markAccountSession(false);
            message.error("退出结果未确认，请重新登录后核对。");
        } finally { setBusy(false); }
    };

    const rowClassName = cn("app-workspace-nav-link app-workspace-official-account group relative flex min-h-11 w-full min-w-0 items-center justify-between gap-2 rounded-[var(--r-md)] px-3 py-2 text-[var(--fs-body)] text-foreground/62 hover:bg-surface-hover hover:text-foreground", collapsed && "is-collapsed");
    const name = account?.user.displayName || account?.user.login || "";

    return <>
        {account ? (
            <Dropdown
                trigger={["click"]}
                open={menuOpen}
                onOpenChange={setMenuOpen}
                menu={{
                    items: [
                        { key: "teams", icon: <Users className="size-4" />, label: "我的团队" },
                        { key: "password", icon: <KeyRound className="size-4" />, label: "修改密码" },
                        { key: "beeftv", icon: <UserRound className="size-4" />, label: "BeefTV 账户" },
                        { type: "divider" },
                        { key: "logout", icon: <LogOut className="size-4" />, label: "退出登录", danger: true },
                    ],
                    onClick: ({ key }) => {
                        setMenuOpen(false);
                        if (key === "teams") navigate("/teams");
                        else if (key === "password") {
                            setOldPassword("");
                            setNewPassword("");
                            setPasswordError("");
                            setPasswordOpen(true);
                        } else if (key === "beeftv") setBeefOpen(true);
                        else if (key === "logout") void leave();
                    },
                }}
            >
                <button type="button" className={rowClassName} style={collapsed ? undefined : { paddingLeft: 10 }} disabled={busy} aria-label={`账号：${name}`} title={`账号：${name}`}>
                    <span className="app-workspace-nav-main flex min-w-0 items-center gap-2.5">
                        <span className="grid size-6 shrink-0 place-items-center rounded-full bg-primary/10 text-[12px] leading-none font-medium text-primary" aria-hidden="true">{name.slice(0, 1) || "账"}</span>
                        {!collapsed ? <span className="app-workspace-nav-title truncate">{name}</span> : null}
                    </span>
                </button>
            </Dropdown>
        ) : (
            <button type="button" className={rowClassName} style={collapsed ? undefined : { paddingLeft: 10 }} disabled={restoring} aria-label={restoring ? "正在读取账户" : "注册或登录账号"} title={restoring ? "正在读取账户" : "注册或登录账号"} onClick={() => { setError(""); setAuthOpen(true); }}>
                <span className="app-workspace-nav-main flex min-w-0 items-center gap-2.5">
                    <span className="app-workspace-nav-icon" aria-hidden="true">
                        {restoring ? <LoaderCircle className="size-4 motion-safe:animate-spin" strokeWidth={1.8} /> : <UserRound className="size-4" strokeWidth={1.8} />}
                    </span>
                    {!collapsed ? <span className="app-workspace-nav-title truncate">{restoring ? "正在读取账户" : "注册 / 登录"}</span> : null}
                </span>
            </button>
        )}
        <AppModal title={mode === "register" ? "注册账号" : "登录"} open={authOpen} onCancel={() => { if (!busy) setAuthOpen(false); }} footer={null} width={400} destroyOnHidden>
            <form className="grid gap-4 p-6" onSubmit={event => void submit(event)}>
                <p className="m-0 text-[13px] leading-5 text-[var(--user-ink-muted)]">{mode === "register" ? "注册后即可创建或加入团队，在主页头像处进入团队画布。" : "登录后点击左下角头像，进入我的团队与团队画布。"}</p>
                {error ? <Alert type="error" showIcon message={error} /> : null}
                <label className="grid gap-1.5 text-[12px] leading-[18px] font-medium">账号<Input aria-label="账号" value={login} autoComplete="username" required disabled={busy} onChange={event => setLogin(event.target.value)} /></label>
                {mode === "register" ? <label className="grid gap-1.5 text-[12px] leading-[18px] font-medium">显示名称<Input aria-label="显示名称" value={displayName} required disabled={busy} onChange={event => setDisplayName(event.target.value)} /></label> : null}
                <label className="grid gap-1.5 text-[12px] leading-[18px] font-medium">密码<Input.Password aria-label="密码" value={password} autoComplete={mode === "register" ? "new-password" : "current-password"} required disabled={busy} onChange={event => setPassword(event.target.value)} /></label>
                {mode === "register" ? <span className="text-[12px] leading-[18px] text-[var(--user-ink-muted)]">密码至少 12 个字节。</span> : null}
                <Button type="primary" htmlType="submit" loading={busy} block>{mode === "register" ? "注册并登录" : "登录"}</Button>
                <Button type="text" disabled={busy} onClick={() => { setMode(mode === "register" ? "login" : "register"); setPassword(""); setError(""); }}>{mode === "register" ? "已有账号，登录" : "注册账号"}</Button>
            </form>
        </AppModal>
        <AccountSettingsModal open={beefOpen} onClose={() => setBeefOpen(false)} />
        <AppModal
            title="修改登录密码"
            open={passwordOpen}
            onCancel={() => { if (!passwordBusy) setPasswordOpen(false); }}
            footer={null}
            width={400}
            destroyOnHidden
        >
            <form
                className="grid gap-4 p-6"
                onSubmit={(event) => {
                    event.preventDefault();
                    if (!account || passwordBusy) return;
                    setPasswordBusy(true);
                    setPasswordError("");
                    void changeTeamAccountPassword(account.session, oldPassword, newPassword, account.user.id)
                        .then(() => {
                            setPasswordOpen(false);
                            setOldPassword("");
                            setNewPassword("");
                            message.success("密码已修改");
                        })
                        .catch((cause: unknown) => {
                            setPasswordError(cause instanceof Error ? cause.message : "密码修改失败");
                        })
                        .finally(() => setPasswordBusy(false));
                }}
            >
                {passwordError ? <Alert type="error" showIcon message={passwordError} /> : null}
                <label className="grid gap-1.5 text-[12px] leading-[18px] font-medium">
                    当前密码
                    <Input.Password aria-label="当前密码" value={oldPassword} autoComplete="current-password" required disabled={passwordBusy} onChange={(event) => setOldPassword(event.target.value)} />
                </label>
                <label className="grid gap-1.5 text-[12px] leading-[18px] font-medium">
                    新密码（至少 12 个字节）
                    <Input.Password aria-label="新密码" value={newPassword} autoComplete="new-password" required disabled={passwordBusy} onChange={(event) => setNewPassword(event.target.value)} />
                </label>
                <Button type="primary" htmlType="submit" loading={passwordBusy} disabled={!oldPassword || newPassword.length < 12} block>
                    保存新密码
                </Button>
            </form>
        </AppModal>
    </>;
}