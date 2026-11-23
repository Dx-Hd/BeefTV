import { Alert, Input, Modal } from "antd";
import { useState } from "react";

import { adminCreateTeamAccountUser, type TeamUser } from "@/services/api/team-member";

type AdminCreateUserModalProps = {
    open: boolean;
    session: string;
    accountId?: string;
    onClose: () => void;
    onCreated: (user: TeamUser) => void;
};

export function AdminCreateUserModal({ open, session, accountId, onClose, onCreated }: AdminCreateUserModalProps) {
    const [login, setLogin] = useState("");
    const [displayName, setDisplayName] = useState("");
    const [password, setPassword] = useState("");
    const [submitting, setSubmitting] = useState(false);
    const [error, setError] = useState("");

    const resetAndClose = () => {
        if (submitting) return;
        setLogin("");
        setDisplayName("");
        setPassword("");
        setError("");
        onClose();
    };

    const submit = async () => {
        const trimmedLogin = login.trim();
        const trimmedDisplayName = displayName.trim();
        if (!trimmedLogin || !trimmedDisplayName || password.length < 12 || submitting) return;
        setSubmitting(true);
        setError("");
        try {
            const result = await adminCreateTeamAccountUser(
                session,
                { login: trimmedLogin, displayName: trimmedDisplayName, password },
                accountId,
            );
            setLogin("");
            setDisplayName("");
            setPassword("");
            onCreated(result.user);
            onClose();
        } catch (cause) {
            setError(cause instanceof Error ? cause.message : "账号创建失败");
        } finally {
            setSubmitting(false);
        }
    };

    return (
        <Modal
            title="开通成员账号"
            open={open}
            onCancel={resetAndClose}
            onOk={() => void submit()}
            okText="确认开通"
            cancelText="取消"
            confirmLoading={submitting}
            okButtonProps={{ disabled: !login.trim() || !displayName.trim() || password.length < 12 }}
        >
            <div className="space-y-3">
                <p className="text-sm text-foreground/65">关闭自由注册后，由最高权限账号直接开通新成员账号，再配合邀请码加入团队。</p>
                {error ? <Alert type="error" showIcon title={error} /> : null}
                <label className="block space-y-1">
                    <span>登录账号</span>
                    <Input aria-label="新成员登录账号" value={login} autoComplete="off" maxLength={80} disabled={submitting} onChange={(event) => setLogin(event.target.value)} />
                </label>
                <label className="block space-y-1">
                    <span>显示名称</span>
                    <Input aria-label="新成员显示名称" value={displayName} autoComplete="off" maxLength={80} disabled={submitting} onChange={(event) => setDisplayName(event.target.value)} />
                </label>
                <label className="block space-y-1">
                    <span>初始密码（至少 12 个字节）</span>
                    <Input.Password aria-label="新成员初始密码" value={password} autoComplete="new-password" disabled={submitting} onChange={(event) => setPassword(event.target.value)} />
                </label>
            </div>
        </Modal>
    );
}
