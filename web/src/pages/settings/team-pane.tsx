import { Alert, App, Button, Checkbox, Input, InputNumber, Modal, Select, Switch } from "antd";
import { useEffect, useRef, useState } from "react";

import { PageHeader } from "@/components/layout/workspace-page";
import { APP_STATE_STORE_NAME, localForageInstance } from "@/lib/localforage-storage";
import { scopedStorageKey } from "@/lib/user-scope";
import { ApiError } from "@/services/api/request";
import { createGroup, createTeam, deleteGroup, formatTeamPointUsage, getTeamEntry, getTeamGenerationCosts, getTeamPoints, getTeamPointUsage, grantTeamPoints, inviteMember, listGroups, listInvitations, listMembers, listTeams, renameGroup, resolveTeamGeneration, revokeInvitation, setGroupMember, setTeamMemberPointLimit, updateMember, type Team, type TeamEntry, type TeamGenerationCost, type TeamGroup, type TeamGroupLink, type TeamInvitation, type TeamMember, type TeamPoints, type TeamPointUsage, type TeamRole } from "@/services/api/team";
import { adminManageTeamAccountUser, teamAccountMe, teamAccountSystemPermissions, updateTeamAccountRegistrationPolicy, updateTeamAccountSystemPermissions, type SystemConfigPermissionKey, type TeamUser } from "@/services/api/team-member";
import { AdminCreateUserModal } from "@/components/team/admin-create-user-modal";
import { setTeamAccountSession, SYSTEM_CONFIG_PERMISSIONS, useTeamAccountSession } from "@/services/team-account-session";
import { listPendingGrants, removePendingGrant, savePendingGrant, type PendingGrant } from "./team-points-grant-journal";

async function withGrantLock<T>(key: string, action: () => Promise<T>): Promise<T> {
    if (!navigator.locks) throw new Error("当前浏览器不支持安全积分操作锁。");
    return navigator.locks.request(`team-points-grant:${key}`, action);
}
const grantJournal = localForageInstance(APP_STATE_STORE_NAME);
const roles = [{ value: "admin", label: "管理员" }, { value: "editor", label: "编辑成员" }, { value: "viewer", label: "查看成员" }];
const roleLabel = (role: TeamRole) => roles.find(item => item.value === role)?.label || role;
const costLabel = (micros: number) => (micros / 1_000_000).toLocaleString("zh-CN", { minimumFractionDigits: 2, maximumFractionDigits: 6 });
const chargeLabels: Record<string, string> = { reserved: "待结算", settled: "已结算", refunded: "已退还" };
const chargeDetails = ({ charge, imageReference, referenceImages }: TeamGenerationCost) => charge.kind === "image" ? `${charge.resolution} · ${charge.quality} · 1 张${imageReference ? ` · 参考图生图${referenceImages ? ` · ${referenceImages} 张参考图` : ""}` : ""}` : charge.kind === "audio" ? `${charge.audioVoice} · ${charge.audioFormat} · ${charge.textCharacters} 字符` : charge.kind === "video" ? `${charge.resolution} · ${charge.aspectRatio || "比例未记录"} · ${charge.durationMs / 1000} 秒${charge.generateAudio ? " · 生成声音" : ""}` : charge.kind === "transcription" ? "字幕转写" : charge.kind === "upscale" ? `超分 · ${charge.resolution}` : charge.kind === "art-critique" ? "审美批改" : "文本生成";

export function TeamPane() {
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
    const [teams, setTeams] = useState<Team[]>([]);
    const [entry, setEntry] = useState<TeamEntry>();
    const [teamId, setTeamId] = useState("");
    const [name, setName] = useState("");
    const [members, setMembers] = useState<TeamMember[]>([]);
    const [usage, setUsage] = useState<TeamPointUsage[]>([]);
    const [groups, setGroups] = useState<TeamGroup[]>([]);
    const [links, setLinks] = useState<TeamGroupLink[]>([]);
    const [invitations, setInvitations] = useState<TeamInvitation[]>([]);
    const [points, setPoints] = useState<TeamPoints>();
    const [costs, setCosts] = useState<TeamGenerationCost[]>([]);
    const [costPage, setCostPage] = useState(0);
    const [costsLoading, setCostsLoading] = useState(false);
    const [costsError, setCostsError] = useState("");
    const [groupId, setGroupId] = useState("");
    const [groupName, setGroupName] = useState("");
    const [renameName, setRenameName] = useState("");
    const [role, setRole] = useState<TeamRole>("editor");
    const [invitationCode, setInvitationCode] = useState("");
    const [amount, setAmount] = useState<number | null>(null);
    const [busy, setBusy] = useState(false);
    const busyRef = useRef(false);
    const [loading, setLoading] = useState(true);
    const [error, setError] = useState("");
    const [refresh, setRefresh] = useState(0);
    const pendingGrant = useRef<PendingGrant | null>(null);
    const journalKey = useRef(scopedStorageKey("team-points-grant"));
    const [journalReady, setJournalReady] = useState(false);
    const [uncertainGrant, setUncertainGrant] = useState(false);
    const [review, setReview] = useState<TeamGenerationCost>();
    const [reviewStatus, setReviewStatus] = useState<"settled" | "refunded">();
    const [reviewNote, setReviewNote] = useState("");
    const [reviewPending, setReviewPending] = useState(false);
    const [reviewConflict, setReviewConflict] = useState(false);
    const [reviewError, setReviewError] = useState("");

    useEffect(() => {
        let active = true;
        void withGrantLock(journalKey.current, () => listPendingGrants(grantJournal, journalKey.current)).then(saved => {
            if (!active) return;
            if (saved[0]) {
                pendingGrant.current = saved[0]; setTeamId(saved[0].teamId); setAmount(saved[0].amount); setUncertainGrant(true);
            }
            setJournalReady(true);
        }).catch((cause: unknown) => { if (active) setError(cause instanceof Error ? cause.message : "无法读取积分操作记录，请检查本地存储。"); });
        return () => { active = false; };
    }, []);

    useEffect(() => {
        const controller = new AbortController();
        setLoading(true);
        setError("");
        void Promise.all([listTeams(controller.signal), getTeamEntry(controller.signal)]).then(([items, nextEntry]) => {
            if (controller.signal.aborted) return;
            setTeams(items); setEntry(nextEntry);
            setTeamId(current => items.some(item => item.id === current) ? current : items[0]?.id || "");
        }).catch((cause: unknown) => {
            if (controller.signal.aborted) return;
            setError(cause instanceof ApiError && cause.status === 404 ? "当前服务尚未启用团队管理。" : cause instanceof Error ? cause.message : "团队列表读取失败");
        }).finally(() => { if (!controller.signal.aborted) setLoading(false); });
        return () => controller.abort();
    }, [refresh]);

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

    useEffect(() => {
        const controller = new AbortController();
        setMembers([]); setUsage([]); setGroups([]); setLinks([]); setInvitations([]); setPoints(undefined); setGroupId(""); setInvitationCode("");
        if (!teamId) return () => controller.abort();
        void Promise.all([listMembers(teamId, controller.signal), listGroups(teamId, controller.signal), listInvitations(teamId, controller.signal), getTeamPoints(teamId, controller.signal).then(async account => ({ account, usage: await getTeamPointUsage(teamId, controller.signal) }))])
            .then(([nextMembers, nextGroups, nextInvitations, accounting]) => {
                if (controller.signal.aborted) return;
                setMembers(nextMembers); setUsage(accounting.usage); setGroups(nextGroups.groups); setLinks(nextGroups.members); setInvitations(nextInvitations); setPoints(accounting.account);
                setGroupId(current => nextGroups.groups.some(item => item.id === current) ? current : nextGroups.groups[0]?.id || "");
            }).catch((cause: unknown) => { if (!controller.signal.aborted) setError(cause instanceof Error ? cause.message : "团队信息读取失败"); });
        return () => controller.abort();
    }, [teamId, refresh]);

    useEffect(() => {
        const controller = new AbortController();
        setCosts([]); setCostsError("");
        if (!teamId || points?.account.teamId !== teamId) { setCostsLoading(false); return () => controller.abort(); }
        setCostsLoading(true);
        void getTeamGenerationCosts(teamId, costPage * 100, controller.signal)
            .then(items => { if (!controller.signal.aborted) setCosts(items); })
            .catch((cause: unknown) => { if (!controller.signal.aborted) setCostsError(cause instanceof Error ? cause.message : "生成记录读取失败"); })
            .finally(() => { if (!controller.signal.aborted) setCostsLoading(false); });
        return () => controller.abort();
    }, [teamId, costPage, points]);

    const reload = () => setRefresh(value => value + 1);
    const run = async (operation: () => Promise<unknown>, success: string) => {
        if (busyRef.current) return;
        busyRef.current = true; setBusy(true); setError("");
        try { await operation(); message.success(success); reload(); }
        catch (cause) { setError(cause instanceof Error ? cause.message : "操作失败"); }
        finally { busyRef.current = false; setBusy(false); }
    };
    const addTeam = () => {
        const value = name.trim();
        if (!value) { message.warning("请输入团队名称"); return; }
        void run(async () => { const created = await createTeam(value); setCostPage(0); setTeamId(created.id); setName(""); }, "团队已创建");
    };
    const createInvitation = async () => {
        if (busyRef.current) return;
        busyRef.current = true; setBusy(true); setError(""); setInvitationCode("");
        try { const result = await inviteMember(teamId, role); setInvitationCode(result.code); setInvitations(current => [result.invitation, ...current]); }
        catch { setError("邀请码结果未确认，请刷新列表并撤销不需要的邀请码。"); }
        finally { busyRef.current = false; setBusy(false); }
    };
    const grant = async () => {
        if (busyRef.current) return;
        const pending = pendingGrant.current;
        const attempt = pending || (teamId && amount && Number.isSafeInteger(amount) && amount > 0 ? { teamId, operationId: crypto.randomUUID(), amount } : null);
        if (!attempt) { message.warning("请输入正整数积分"); return; }
        busyRef.current = true; setBusy(true); setError("");
        const adopt = (next?: PendingGrant) => {
            pendingGrant.current = next || null;
            setUncertainGrant(!!next);
            setAmount(next?.amount ?? null);
            if (next) setTeamId(next.teamId);
        };
        try {
            await withGrantLock(journalKey.current, async () => {
                const outstanding = await listPendingGrants(grantJournal, journalKey.current);
                if (!pending && outstanding.length) {
                    adopt(outstanding[0]);
                    throw new Error("另一个窗口有未确认的积分发放，请先核对原操作。");
                }
                await savePendingGrant(grantJournal, journalKey.current, attempt);
                pendingGrant.current = attempt;
                try {
                    await grantTeamPoints(attempt.teamId, attempt.operationId, attempt.amount, "");
                } catch (cause) {
                    if (!pending && cause instanceof ApiError && [400, 403].includes(cause.status || 0)) {
                        await removePendingGrant(grantJournal, journalKey.current, attempt);
                        adopt((await listPendingGrants(grantJournal, journalKey.current))[0]);
                    } else adopt(attempt);
                    throw cause;
                }
                await removePendingGrant(grantJournal, journalKey.current, attempt);
                adopt((await listPendingGrants(grantJournal, journalKey.current))[0]);
            });
            message.success("积分已发放"); reload();
        } catch (cause) {
            if (pendingGrant.current) setUncertainGrant(true);
            setError(cause instanceof Error ? cause.message : "积分发放结果待确认");
        } finally { busyRef.current = false; setBusy(false); }
    };

    const changeLimit = (memberId: string, usage: TeamPointUsage, limit: number | null) => run(async () => {
        try { await setTeamMemberPointLimit(teamId, memberId, limit, usage.limitRevision); }
        catch (cause) {
            if (cause instanceof ApiError && cause.status === 409) { reload(); throw cause; }
            if (!(cause instanceof ApiError) || !cause.status || cause.status >= 500) {
                reload();
                throw new Error("积分上限变更结果未确认，请刷新后核对。");
            }
            throw cause;
        }
    }, limit === null ? "积分上限已取消" : "积分上限已更新");
    const removeGroup = () => modal.confirm({
        title: "删除分组？",
        content: "成员不会被删除，只会移出此分组。",
        okText: "删除分组", cancelText: "取消",
        onOk: () => run(() => deleteGroup(teamId, groupId), "分组已删除"),
    });
    const openReview = (item: TeamGenerationCost) => {
        setReview(item); setReviewStatus(undefined); setReviewNote(""); setReviewPending(false); setReviewConflict(false); setReviewError("");
    };
    const closeReview = () => {
        if (busyRef.current) return;
        setReview(undefined);
        if (reviewPending || reviewConflict) reload();
    };
    const submitReview = async () => {
        if (!review || !reviewStatus || !reviewNote.trim() || busyRef.current || reviewConflict) return;
        busyRef.current = true; setBusy(true); setReviewError("");
        try {
            await resolveTeamGeneration(teamId, review.charge.id, reviewStatus, reviewNote.trim());
            setReview(undefined); setCostPage(0); message.success(reviewStatus === "refunded" ? "积分已退还" : "积分已结算"); reload();
        } catch (cause) {
            setReviewPending(true);
            if (cause instanceof ApiError && cause.status === 409) {
                setReviewConflict(true); setReviewError(`${cause.message}，请关闭窗口并刷新核对。`);
            } else setReviewError("核对结果未确认，可使用原内容重试，或关闭窗口后刷新查看。");
        } finally { busyRef.current = false; setBusy(false); }
    };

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
                    reload();
                } catch (cause) {
                    setPermissionsError(cause instanceof Error ? cause.message : "最高权限移交失败");
                } finally {
                    setSavingPermissionUserId("");
                }
            },
        });
    };

    return <div className="settings-pane">
        <PageHeader title="团队管理" />
        <div className="settings-section space-y-5">
            {isSuperAdmin ? (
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
                    <p className="text-sm text-foreground/65">仅最高权限账号与被授权账号可见「模型配置」「存储设置」「积分定价」与「DXTV MCP」。</p>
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
            ) : null}
            <Alert type="info" showIcon title="团队画布支持文字、图片和音视频素材，并可生成图片、视频和配音；视频参考素材需要配置对应积分。" />
            {entry ? <div className="flex flex-wrap items-center gap-3"><span>{!entry.enabled ? "成员入口尚未启用" : !entry.pageAvailable ? "成员接口已启用，尚未配置成员页面" : entry.localUrl ? "成员入口已启用" : `成员入口已启用，请使用证书对应的地址和端口 ${entry.port || ""} 访问`}</span>{entry.localUrl ? <Button href={entry.localUrl} target="_blank" rel="noopener noreferrer">打开成员入口</Button> : null}</div> : null}
            {error ? <Alert type="error" showIcon title={error} action={<Button onClick={reload}>重新加载</Button>} /> : null}
            <div className="flex flex-wrap items-end gap-3">
                <label className="min-w-48 flex-1 space-y-2"><span>当前团队</span><Select aria-label="当前团队" className="w-full" value={teamId || undefined} options={teams.map(item => ({ value: item.id, label: item.name }))} disabled={loading || busy || uncertainGrant} onChange={value => { setCostPage(0); setTeamId(value); }} /></label>
                <label className="min-w-48 flex-1 space-y-2"><span>新团队名称</span><Input aria-label="新团队名称" value={name} maxLength={80} disabled={loading || busy || uncertainGrant} onChange={event => setName(event.target.value)} /></label>
                <Button onClick={addTeam} disabled={loading || busy || uncertainGrant || !!error}>创建团队</Button>
                <Button onClick={reload} disabled={loading || busy}>刷新</Button>
            </div>
            {teamId ? <>
                <p>团队编号：{teamId}</p>
                <section className="space-y-3" aria-label="团队积分">
                    <h2>团队积分</h2>
                    <p>当前余额：{points?.account.balance ?? "加载中"} 积分</p>
                    <div className="flex flex-wrap items-end gap-3">
                        <label className="space-y-2"><span>发放积分</span><InputNumber aria-label="发放积分" min={1} max={Number.MAX_SAFE_INTEGER} precision={0} value={amount} disabled={busy || uncertainGrant || !journalReady} onChange={setAmount} /></label>
                        <Button type="primary" loading={busy} disabled={!journalReady} onClick={() => void grant()}>{uncertainGrant ? "核对并重试" : "发放积分"}</Button>
                    </div>
                    {uncertainGrant ? <Alert type="warning" showIcon title="上次发放结果待确认，请使用“核对并重试”，不要重复创建发放。" /> : null}
                    {points?.events.length ? <ul className="space-y-1">{points.events.map(event => <li key={event.id}>{({ grant: "发放", reserve: "预留", settled: "结算", refunded: "退还", limit: "成员上限调整" } as Record<string, string>)[event.kind] || event.kind}{event.amount ? ` ${event.amount > 0 ? "+" : ""}${event.amount} 积分` : ""} · {new Date(event.createdAt).toLocaleString()}{event.note ? ` · 依据：${event.note}` : ""}</li>)}</ul> : null}
                </section>
                <section className="space-y-3" aria-label="生成成本">
                    <h2>生成成本</h2>
                    <p>成本按生成时的后台配置计算，实际金额以上游账单为准。待处理记录优先显示。</p>
                    {costsError ? <Alert type="error" showIcon title={costsError} /> : costs.length ? <ul className="space-y-1">{costs.map(item => <li key={item.charge.id} className="flex flex-wrap items-center gap-2"><span>{item.charge.modelKey} · {chargeDetails(item)} · {item.charge.points} 积分 · {item.apiCostMicros == null ? "配置成本未知" : `配置成本 ¥${costLabel(item.apiCostMicros)}`} · {chargeLabels[item.charge.status] || item.charge.status}</span>{item.reviewable ? <Button size="small" disabled={busy} onClick={() => openReview(item)}>核对积分</Button> : null}</li>)}</ul> : <p>{costsLoading ? "正在读取生成记录" : costPage ? "没有更多生成记录" : "暂无生成记录"}</p>}
                    <div className="flex flex-wrap items-center gap-2"><Button disabled={busy || costsLoading || costPage === 0} onClick={() => setCostPage(page => page - 1)}>上一页</Button><span>第 {costPage + 1} 页</span><Button disabled={busy || costsLoading || costPage >= 100000 || costs.length < 100} onClick={() => setCostPage(page => page + 1)}>下一页</Button></div>
                </section>
                <section className="space-y-3" aria-label="邀请成员">
                    <h2>邀请成员</h2>
                    <div className="flex flex-wrap gap-3"><Select aria-label="邀请角色" value={role} options={roles} disabled={busy} onChange={setRole} /><Button disabled={busy} onClick={() => void createInvitation()}>创建邀请码</Button></div>
                    {invitationCode ? <label className="block space-y-2"><span>邀请码（只显示一次，有效期 24 小时）</span><Input aria-label="邀请码" value={invitationCode} readOnly /></label> : null}
                    {invitations.map(invitation => <div key={invitation.id} className="flex flex-wrap items-center gap-3"><span>{roleLabel(invitation.role)} · {invitation.usedAt ? "已使用" : invitation.revokedAt ? "已撤销" : new Date(invitation.expiresAt) <= new Date() ? "已过期" : "有效"}</span>{!invitation.usedAt && !invitation.revokedAt ? <Button size="small" disabled={busy} onClick={() => void run(() => revokeInvitation(teamId, invitation.id), "邀请码已撤销")}>撤销</Button> : null}</div>)}
                </section>
                <section className="space-y-3" aria-label="团队成员">
                    <h2>团队成员</h2>
                    {!members.length ? <p>暂无加入的成员</p> : members.map(item => {
                        const record = usage.find(value => value.memberId === item.id);
                        return <div key={item.id} className="flex flex-wrap items-center gap-3"><span className="min-w-32">{item.displayName}</span>{record ? <><span>{formatTeamPointUsage(record)}</span><MemberLimitEditor name={item.displayName} usage={record} busy={busy} onSave={limit => changeLimit(item.id, record, limit)} /></> : null}<Select aria-label={`${item.displayName}角色`} value={item.role} options={roles} disabled={busy} onChange={next => void run(() => updateMember(teamId, item.id, { role: next }), "成员权限已更新")} /><Switch aria-label={`${item.displayName}启用状态`} checked={item.active} disabled={busy} onChange={active => void run(() => updateMember(teamId, item.id, { active }), "成员状态已更新")} /></div>;
                    })}
                </section>
                <section className="space-y-3" aria-label="成员分组">
                    <h2>成员分组</h2>
                    <div className="flex flex-wrap items-end gap-3"><label className="space-y-2"><span>新分组名称</span><Input aria-label="新分组名称" value={groupName} maxLength={80} disabled={busy} onChange={event => setGroupName(event.target.value)} /></label><Button disabled={busy || !groupName.trim()} onClick={() => void run(async () => { await createGroup(teamId, groupName.trim()); setGroupName(""); }, "分组已创建")}>创建分组</Button></div>
                    {groups.length ? <><Select aria-label="选择分组" value={groupId || undefined} options={groups.map(item => ({ value: item.id, label: item.name }))} disabled={busy} onChange={value => { setGroupId(value); setRenameName(""); }} /><div className="flex flex-wrap items-end gap-3"><label className="space-y-2"><span>分组新名称</span><Input aria-label="分组新名称" value={renameName} maxLength={80} disabled={busy} onChange={event => setRenameName(event.target.value)} /></label><Button disabled={busy || !groupId || !renameName.trim()} onClick={() => void run(async () => { await renameGroup(teamId, groupId, renameName.trim()); setRenameName(""); }, "分组已重命名")}>重命名分组</Button><Button disabled={busy || !groupId} onClick={removeGroup}>删除分组</Button></div><div className="flex flex-wrap gap-3">{members.map(item => <Checkbox key={item.id} checked={links.some(link => link.groupId === groupId && link.memberId === item.id)} disabled={busy || !groupId} onChange={event => void run(() => setGroupMember(teamId, groupId, item.id, event.target.checked), "分组成员已更新")}>{item.displayName}</Checkbox>)}</div></> : null}
                </section>
            </> : null}
            <Modal title="核对生成积分" open={Boolean(review)} onCancel={closeReview} onOk={() => void submitReview()} okText={reviewPending ? "核对并重试" : "确认处理"} cancelText={reviewPending || reviewConflict ? "关闭并刷新" : "取消"} confirmLoading={busy} cancelButtonProps={{ disabled: busy }} okButtonProps={{ disabled: !reviewStatus || !reviewNote.trim() || reviewConflict }}>
                {review ? <div className="space-y-3">
                    <p>任务编号：{review.charge.taskId}</p>
                    <p>{review.charge.modelKey} · {chargeDetails(review)} · {review.charge.points} 积分</p>
                    <Alert type="warning" showIcon title="请先核对上游账单。此操作会确定积分结算结果，不能自动撤销。" />
                    {reviewError ? <Alert type="error" showIcon title={reviewError} /> : null}
                    <label className="block space-y-2"><span>核对结果</span><Select aria-label="核对结果" className="w-full" value={reviewStatus} disabled={reviewPending || busy} options={[{ value: "settled", label: "上游已收费，结算积分" }, { value: "refunded", label: "上游未收费或已退款，退还积分" }]} onChange={setReviewStatus} /></label>
                    <label className="block space-y-2"><span>核对依据（请勿填写密钥）</span><Input aria-label="核对依据" value={reviewNote} maxLength={200} disabled={reviewPending || busy} onChange={event => setReviewNote(event.target.value)} /></label>
                </div> : null}
            </Modal>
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
        </div>
    </div>;
}

function MemberLimitEditor({ name, usage, busy, onSave }: { name: string; usage: TeamPointUsage; busy: boolean; onSave: (limit: number | null) => Promise<void> }) {
    const [value, setValue] = useState<number | null>(usage.limit);
    useEffect(() => setValue(usage.limit), [usage.limit, usage.limitRevision]);
    return <details><summary>管理{name}积分上限</summary><div className="space-y-2"><p>累计上限包含已结算和待结算积分，退还后释放额度；不设上限时仍受团队余额限制。</p><div className="flex flex-wrap items-center gap-2"><InputNumber aria-label={`${name}累计积分上限`} min={0} max={Number.MAX_SAFE_INTEGER} precision={0} value={value} disabled={busy} onChange={setValue} /><Button size="small" disabled={busy || value === null || !Number.isSafeInteger(value) || value < 0} onClick={() => void onSave(value)}>保存上限</Button><Button size="small" disabled={busy || usage.limit === null} onClick={() => void onSave(null)}>取消上限</Button></div></div></details>;
}
