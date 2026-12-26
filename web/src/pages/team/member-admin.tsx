import { Alert, App, Button, Checkbox, Input, Select, Switch } from "antd";
import { useEffect, useRef, useState } from "react";

import { ApiError } from "@/services/api/request";
import { memberCreateGroup, memberDeleteGroup, memberGroups, memberInvitations, memberInvite, memberRenameGroup, memberRevokeInvitation, memberRoster, memberSetGroup, memberUpdate, type TeamSession } from "@/services/api/team-member";
import { formatTeamPointUsage, type TeamGroup, type TeamGroupLink, type TeamInvitation, type TeamMember, type TeamPointUsage, type TeamRole } from "@/services/api/team";
import { TeamMemberSkillGrants } from "./member-skill-grants";

const roles = [{ value: "admin", label: "管理员" }, { value: "editor", label: "编辑成员" }, { value: "viewer", label: "查看成员" }];

export function TeamMemberAdmin({ auth, usage, onExpired }: { auth: TeamSession; usage: TeamPointUsage[]; onExpired: () => void }) {
    const { modal } = App.useApp();
    const [members, setMembers] = useState<TeamMember[]>([]);
    const [groups, setGroups] = useState<TeamGroup[]>([]);
    const [links, setLinks] = useState<TeamGroupLink[]>([]);
    const [invitations, setInvitations] = useState<TeamInvitation[]>([]);
    const [groupId, setGroupId] = useState("");
    const [groupName, setGroupName] = useState("");
    const [renameName, setRenameName] = useState("");
    const [role, setRole] = useState<TeamRole>("editor");
    const [code, setCode] = useState("");
    const [error, setError] = useState("");
    const [busy, setBusy] = useState(false);
    const [refresh, setRefresh] = useState(0);
    const action = useRef(false);

    useEffect(() => {
        const controller = new AbortController();
        void Promise.all([memberRoster(auth.session, controller.signal), memberGroups(auth.session, controller.signal), memberInvitations(auth.session, controller.signal)])
            .then(([nextMembers, nextGroups, nextInvitations]) => {
                if (controller.signal.aborted) return;
                setMembers(nextMembers); setGroups(nextGroups.groups); setLinks(nextGroups.members); setInvitations(nextInvitations);
                setGroupId(current => nextGroups.groups.some(item => item.id === current) ? current : nextGroups.groups[0]?.id || "");
            }).catch((cause: unknown) => {
                if (controller.signal.aborted) return;
                if (cause instanceof ApiError && cause.status === 401) onExpired();
                else setError(cause instanceof Error ? cause.message : "成员信息读取失败");
            });
        return () => controller.abort();
    }, [auth.session, onExpired, refresh]);
    const run = async (operation: () => Promise<unknown>) => {
        if (action.current) return;
        action.current = true; setBusy(true); setError("");
        try { await operation(); setRefresh(value => value + 1); }
        catch (cause) {
            if (cause instanceof ApiError && cause.status === 401) onExpired();
            else setError(cause instanceof Error ? cause.message : "操作失败，请刷新后重试");
        } finally { action.current = false; setBusy(false); }
    };
    const invite = () => {
        setCode("");
        void run(async () => {
            try { const result = await memberInvite(auth.session, role); setCode(result.code); }
            catch (cause) {
                if (cause instanceof ApiError && cause.status === 401) throw cause;
                throw new Error("邀请码结果未确认，请刷新列表并撤销不需要的邀请码。");
            }
        });
    };
    const removeGroup = () => modal.confirm({
        title: "删除分组？",
        content: "成员不会被删除，只会移出此分组。",
        okText: "删除分组", cancelText: "取消",
        onOk: () => run(() => memberDeleteGroup(auth.session, groupId)),
    });
    return <><section className="team-member-card team-member-management">
        <h2>团队管理</h2>
        <p className="team-member-muted">团队成员共用团队积分余额。</p>
        {error ? <Alert type="error" showIcon title={error} action={<Button size="small" disabled={busy} onClick={() => setRefresh(value => value + 1)}>刷新</Button>} /> : null}
        <h3>邀请成员</h3>
        <div className="team-member-actions"><Select aria-label="邀请角色" value={role} options={roles} disabled={busy} onChange={setRole} /><Button disabled={busy} onClick={invite}>创建邀请码</Button></div>
        {code ? <label className="team-member-form">邀请码（只显示一次，有效期 24 小时）<Input aria-label="邀请码" readOnly value={code} /></label> : null}
        {invitations.length ? <ul className="team-member-list">{invitations.map(item => <li key={item.id}><span>{roles.find(option => option.value === item.role)?.label} · {item.usedAt ? "已使用" : item.revokedAt ? "已撤销" : new Date(item.expiresAt) <= new Date() ? "已过期" : "有效"}</span>{!item.usedAt && !item.revokedAt && new Date(item.expiresAt) > new Date() ? <Button size="small" disabled={busy} onClick={() => void run(() => memberRevokeInvitation(auth.session, item.id))}>撤销</Button> : null}</li>)}</ul> : null}
        <h3>成员</h3>
        <ul className="team-member-list team-member-roster">{members.map(item => {
            const points = usage.find(record => record.memberId === item.id);
            return <li key={item.id}>
                <div className="team-member-roster-info">
                    <strong>{item.displayName}{item.id === auth.member.id ? "（自己）" : ""}</strong>
                    {points ? <span className="team-member-muted">{formatTeamPointUsage(points)}</span> : null}
                </div>
                <div className="team-member-actions team-member-roster-controls">
                    <Select aria-label={`${item.displayName}角色`} value={item.role} options={roles} disabled={busy || item.id === auth.member.id} onChange={next => void run(() => memberUpdate(auth.session, item.id, { role: next }))} />
                    <Switch aria-label={`${item.displayName}启用状态`} checked={item.active} disabled={busy || item.id === auth.member.id} onChange={active => void run(() => memberUpdate(auth.session, item.id, { active }))} />
                </div>
            </li>;
        })}</ul>
        <h3>成员分组</h3>
        <div className="team-member-group-form">
            <Input aria-label="新分组名称" value={groupName} maxLength={80} disabled={busy} onChange={event => setGroupName(event.target.value)} />
            <Button disabled={busy || !groupName.trim()} onClick={() => void run(async () => { await memberCreateGroup(auth.session, groupName.trim()); setGroupName(""); })}>创建分组</Button>
        </div>
        {groups.length ? <>
            <Select aria-label="选择分组" className="team-member-group-name" value={groupId || undefined} options={groups.map(item => ({ value: item.id, label: item.name }))} disabled={busy} onChange={value => { setGroupId(value); setRenameName(""); }} />
            <div className="team-member-group-form team-member-group-form--edit">
                <Input aria-label="分组新名称" value={renameName} maxLength={80} placeholder="输入分组新名称" disabled={busy} onChange={event => setRenameName(event.target.value)} />
                <div className="team-member-actions">
                    <Button disabled={busy || !groupId || !renameName.trim()} onClick={() => void run(async () => { await memberRenameGroup(auth.session, groupId, renameName.trim()); setRenameName(""); })}>重命名分组</Button>
                    <Button disabled={busy || !groupId} onClick={removeGroup}>删除分组</Button>
                </div>
            </div>
            <div className="team-member-actions team-member-group-members">{members.map(item => <Checkbox key={item.id} checked={links.some(link => link.groupId === groupId && link.memberId === item.id)} disabled={busy || !groupId} onChange={event => void run(() => memberSetGroup(auth.session, groupId, item.id, event.target.checked))}>{item.displayName}</Checkbox>)}</div>
        </> : null}
    </section>
    {auth.member.skillGrantMode === "member" && <TeamMemberSkillGrants auth={auth} members={members} onExpired={onExpired} />}
    </>;
}
