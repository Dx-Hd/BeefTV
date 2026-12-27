import { Alert, App, Button, Checkbox, Input, Modal, Switch } from "antd";
import { useEffect, useState } from "react";

import { AdminCreateUserModal } from "@/components/team/admin-create-user-modal";
import { adminManageTeamAccountUser, teamAccountMe, teamAccountSystemPermissions, updateTeamAccountRegistrationPolicy, updateTeamAccountSystemPermissions, type SystemConfigPermissionKey, type TeamUser } from "@/services/api/team-member";
import { setTeamAccountSession, SYSTEM_CONFIG_PERMISSIONS, useTeamAccountSession } from "@/services/team-account-session";

export function SystemAccountPermissions({ refresh = 0 }: { refresh?: number }) {
    const { message, modal } = App.useApp();
    const account = useTeamAccountSession();
    const isSuperAdmin = Boolean(account?.user?.isSuperAdmin);
    const [permissionUsers, setPermissionUsers] = useState<TeamUser[]>([]);
    const [registrationClosed, setRegistrationClosed] = useState(false);
    const [savingRegistrationPolicy, setSavingRegistrationPolicy] = useState(false);
    const [permissionsLoading, setPermissionsLoading] = useState(false);
    const [permissionsError, setPermissionsError] = useState("");
    const [savingPermissionUserId, setSavingPermissionUserId] = useState("");
    const [resetTarget, setResetTarget] = useState<TeamUser>();
    const [resetPasswordValue, setResetPasswordValue] = useState("");
    const [createUserOpen, setCreateUserOpen] = useState(false);

    useEffect(() => {
        if (!isSuperAdmin || !account?.user.id) {
            setPermissionUsers([]);
            setPermissionsError("");
            setPermissionsLoading(false);
            return;
        }
        const controller = new AbortController();
        setPermissionsLoading(true);
        setPermissionsError("");
        void teamAccountSystemPermissions("", controller.signal, account.user.id)
            .then((result) => {
                if (!controller.signal.aborted) {
                    setPermissionUsers(result.users);
                    setRegistrationClosed(Boolean(result.registrationClosed));
                }
            })
            .catch((cause: unknown) => {
                if (!controller.signal.aborted) {
                    setPermissionsError(cause instanceof Error ? cause.message : "系统权限列表读取失败");
                }
            })
            .finally(() => {
                if (!controller.signal.aborted) setPermissionsLoading(false);
            });
        return () => controller.abort();
    }, [account?.user.id, isSuperAdmin, refresh]);

    const toggleUserPermission = async (targetUser: TeamUser, key: SystemConfigPermissionKey, checked: boolean) => {
        if (!account?.user.id || savingPermissionUserId) return;
        const current = targetUser.permissions || [];
        const next = checked
            ? Array.from(new Set([...current, key]))
            : current.filter((item) => item !== key);
        setSavingPermissionUserId(targetUser.id);
        setPermissionsError("");
        try {
            const result = await updateTeamAccountSystemPermissions("", targetUser.id, next, account.user.id);
            setPermissionUsers((users) => users.map((item) => (item.id === targetUser.id ? result.user : item)));
            message.success("系统权限已更新");
        } catch (cause) {
            setPermissionsError(cause instanceof Error ? cause.message : "系统权限更新失败");
        } finally {
            setSavingPermissionUserId("");
        }
    };

    const toggleRegistrationPolicy = async (allowOpenRegistration: boolean) => {
        if (!account?.user.id || savingRegistrationPolicy) return;
        setSavingRegistrationPolicy(true);
        setPermissionsError("");
        try {
            const result = await updateTeamAccountRegistrationPolicy("", !allowOpenRegistration, account.user.id);
            setRegistrationClosed(result.registrationClosed);
            message.success(result.registrationClosed ? "已关闭自由注册" : "已开启自由注册");
        } catch (cause) {
            setPermissionsError(cause instanceof Error ? cause.message : "注册策略更新失败");
        } finally {
            setSavingRegistrationPolicy(false);
        }
    };

    const toggleUserActive = async (targetUser: TeamUser, active: boolean) => {
        if (!account?.user.id || savingPermissionUserId) return;
        setSavingPermissionUserId(targetUser.id);
        setPermissionsError("");
        try {
            const result = await adminManageTeamAccountUser("", targetUser.id, { active }, account.user.id);
            setPermissionUsers((users) => users.map((item) => (item.id === targetUser.id ? result.user : item)));
            message.success(active ? "账号已启用" : "账号已停用");
        } catch (cause) {
            setPermissionsError(cause instanceof Error ? cause.message : "账号状态更新失败");
        } finally {
            setSavingPermissionUserId("");
        }
    };

    const submitResetPassword = async () => {
        if (!account?.user.id || !resetTarget || savingPermissionUserId) return;
        setSavingPermissionUserId(resetTarget.id);
        setPermissionsError("");
        try {
            const result = await adminManageTeamAccountUser("", resetTarget.id, { newPassword: resetPasswordValue }, account.user.id);
            setPermissionUsers((users) => users.map((item) => (item.id === resetTarget.id ? result.user : item)));
            setResetTarget(undefined);
            setResetPasswordValue("");
            message.success(`已重置「${resetTarget.displayName}」的登录密码`);
        } catch (cause) {
            setPermissionsError(cause instanceof Error ? cause.message : "密码重置失败");
        } finally {
            setSavingPermissionUserId("");
        }
    };

    const confirmTransferSuperAdmin = (targetUser: TeamUser) => {
        modal.confirm({
            title: `将最高权限移交给「${targetUser.displayName}」？`,
            content: "移交后，当前账号将降为普通授权账号，无法再管理他人权限。",
            okText: "确认移交",
            cancelText: "取消",
            onOk: async () => {
                if (!account?.user.id) return;
                setSavingPermissionUserId(targetUser.id);
                setPermissionsError("");
                try {
                    await adminManageTeamAccountUser("", targetUser.id, { transferSuperAdmin: true }, account.user.id);
                    const me = await teamAccountMe("", undefined, account.user.id);
                    setTeamAccountSession({ ...me, session: account.session });
                    message.success(`已将最高权限移交给「${targetUser.displayName}」`);
                } catch (cause) {
                    setPermissionsError(cause instanceof Error ? cause.message : "最高权限移交失败");
                } finally {
                    setSavingPermissionUserId("");
                }
            },
        });
    };

    if (!isSuperAdmin) return null;

    return <>
        <section className="space-y-3" aria-label="系统功能权限">
            <div className="flex flex-wrap items-center justify-between gap-3">
                <h2>系统功能权限</h2>
                <div className="flex flex-wrap items-center gap-3">
                    <Button size="small" onClick={() => setCreateUserOpen(true)}>开通成员账号</Button>
                    <label className="flex items-center gap-2 text-sm">
                        <span>允许新用户自由注册</span>
                        <Switch
                            aria-label="允许新用户自由注册"
                            checked={!registrationClosed}
                            loading={savingRegistrationPolicy}
                            onChange={(checked) => void toggleRegistrationPolicy(checked)}
                        />
                    </label>
                </div>
            </div>
            <p className="text-sm text-foreground/65">仅最高权限账号与被授权账号可见「模型配置」「存储设置」「积分定价」与「DXTV MCP」。授权「积分定价」后可设置模型价格，团队账本、积分发放、更正和成员限额仍由最高管理员管理。</p>
            {permissionsError ? <Alert type="error" showIcon title={permissionsError} /> : null}
            {permissionsLoading ? (
                <p className="text-sm text-foreground/65">正在读取账号权限…</p>
            ) : !permissionUsers.length ? (
                <p className="text-sm text-foreground/65">暂无其他已注册账号</p>
            ) : (
                <div className="space-y-2">
                    {permissionUsers.map((item) => (
                        <div key={item.id} className="flex flex-wrap items-center justify-between gap-3 rounded-[var(--r-md)] border border-border/60 px-3 py-2">
                            <div className="min-w-40">
                                <span className="font-medium">{item.displayName}</span>
                                <span className="ml-2 text-xs text-foreground/55">({item.login})</span>
                            </div>
                            {item.isSuperAdmin ? (
                                <span className="text-xs font-medium text-primary">最高权限账号（全部权限）</span>
                            ) : (
                                <div className="flex flex-wrap items-center gap-4">
                                    {SYSTEM_CONFIG_PERMISSIONS.map((perm) => (
                                        <Checkbox
                                            key={perm.key}
                                            checked={Boolean(item.permissions?.includes(perm.key))}
                                            disabled={savingPermissionUserId === item.id}
                                            onChange={(event) => void toggleUserPermission(item, perm.key, event.target.checked)}
                                        >
                                            {perm.label}
                                        </Checkbox>
                                    ))}
                                    <Switch
                                        size="small"
                                        aria-label={`${item.displayName}账号启用状态`}
                                        checked={item.active}
                                        disabled={savingPermissionUserId === item.id}
                                        onChange={(checked) => void toggleUserActive(item, checked)}
                                    />
                                    <Button
                                        size="small"
                                        disabled={savingPermissionUserId === item.id}
                                        onClick={() => { setResetTarget(item); setResetPasswordValue(""); }}
                                    >
                                        重置密码
                                    </Button>
                                    <Button
                                        size="small"
                                        disabled={!item.active || savingPermissionUserId === item.id}
                                        onClick={() => confirmTransferSuperAdmin(item)}
                                    >
                                        设为最高权限
                                    </Button>
                                </div>
                            )}
                        </div>
                    ))}
                </div>
            )}
        </section>
        <Modal
            title={resetTarget ? `重置「${resetTarget.displayName}」密码` : "重置密码"}
            open={Boolean(resetTarget)}
            onCancel={() => { if (!savingPermissionUserId) { setResetTarget(undefined); setResetPasswordValue(""); } }}
            onOk={() => void submitResetPassword()}
            okText="确认重置"
            cancelText="取消"
            confirmLoading={Boolean(resetTarget && savingPermissionUserId === resetTarget.id)}
            okButtonProps={{ disabled: resetPasswordValue.length < 12 }}
        >
            <label className="block space-y-2">
                <span>新密码（至少 12 个字节）</span>
                <Input.Password aria-label="重置新密码" value={resetPasswordValue} autoComplete="new-password" onChange={(event) => setResetPasswordValue(event.target.value)} />
            </label>
        </Modal>
        <AdminCreateUserModal
            open={createUserOpen}
            session=""
            accountId={account?.user.id}
            onClose={() => setCreateUserOpen(false)}
            onCreated={(user) => {
                setPermissionUsers((users) => (users.some((item) => item.id === user.id) ? users : [...users, user]));
                message.success(`已开通成员账号「${user.displayName}」（${user.login}）`);
            }}
        />
    </>;
}
