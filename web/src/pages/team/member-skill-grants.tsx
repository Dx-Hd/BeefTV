import { Alert, Button, Select } from "antd";
import { useEffect, useRef, useState } from "react";

import { ApiError } from "@/services/api/request";
import type { TeamMember } from "@/services/api/team";
import type { TeamSession } from "@/services/api/team-member";
import { teamSkillApi, type TeamSkillItem } from "@/services/team-canvas-skills";

type Props = { auth: TeamSession; members: TeamMember[]; onExpired(): void };
type View = { scope: string; status: "loading" | "ready" | "error"; candidates: TeamSkillItem[]; grants: TeamSkillItem[]; message: string; notice: string; busy: boolean };

const blank = (scope: string): View => ({ scope, status: "loading", candidates: [], grants: [], message: "", notice: "", busy: false });

export function TeamMemberSkillGrants({ auth, members, onExpired }: Props) {
    const allowed = Boolean(auth.session && auth.member.active && auth.member.role === "admin");
    const availableMembers = members.filter((member) => member.teamId === auth.member.teamId);
    const [memberId, setMemberId] = useState("");
    const member = availableMembers.find((item) => item.id === memberId);
    const scope = allowed && member ? [auth.session, auth.member.teamId, auth.member.id, member.id, member.active].join("\0") : "";
    const [view, setView] = useState<View>(() => blank(""));
    const [refresh, setRefresh] = useState(0);
    const scopeRef = useRef(scope);
    const expiredRef = useRef(onExpired);
    const actionRef = useRef<{ scope: string; controller: AbortController } | null>(null);
    scopeRef.current = scope;
    expiredRef.current = onExpired;
    const current = view.scope === scope ? view : blank(scope);
    const memberOptions = availableMembers.map((item) => ({ value: item.id, label: `${item.displayName}${item.active ? "" : "（已停用）"}` }));

    useEffect(() => {
        if (!allowed) {
            setMemberId("");
            return;
        }
        setMemberId((previous) => availableMembers.some((item) => item.id === previous) ? previous : availableMembers[0]?.id || "");
    }, [allowed, auth.member.teamId, members]);

    useEffect(() => {
        if (!scope || !member) return;
        const controller = new AbortController();
        setView(blank(scope));
        void Promise.all([
            teamSkillApi.candidates(auth.session, controller.signal),
            teamSkillApi.memberGrants(auth.session, member.id, controller.signal),
        ]).then(([candidates, grants]) => {
            if (!controller.signal.aborted && scopeRef.current === scope) setView({ ...blank(scope), status: "ready", candidates: candidates.skills, grants: grants.skills });
        }).catch((error: unknown) => {
            if (controller.signal.aborted || scopeRef.current !== scope) return;
            if (error instanceof ApiError && error.status === 401) expiredRef.current();
            setView({ ...blank(scope), status: "error", message: "无法读取技能授权，请刷新后重试。" });
        });
        return () => {
            controller.abort();
            if (actionRef.current?.scope === scope) actionRef.current.controller.abort();
        };
    }, [scope, auth.session, member?.id, refresh]);

    const change = async (kind: "grant" | "revoke", skill: TeamSkillItem, existing?: TeamSkillItem) => {
        if (!allowed || !member || current.status !== "ready" || current.busy || actionRef.current?.scope === scope) return;
        if (kind === "grant" && !member.active) return;
        actionRef.current?.controller.abort();
        const operation = { scope, controller: new AbortController() };
        actionRef.current = operation;
        const isCurrent = () => !operation.controller.signal.aborted && scopeRef.current === scope;
        setView((previous) => previous.scope === scope ? { ...previous, busy: true, message: "", notice: "" } : previous);
        let uncertain = false;
        try {
            if (kind === "grant") {
                await teamSkillApi.grant(auth.session, { memberId: member.id, skillId: skill.skillId, versionId: skill.versionId, contentHash: skill.contentHash, expectedRevision: existing?.revision || 0 }, operation.controller.signal);
            } else {
                await teamSkillApi.revoke(auth.session, member.id, skill.skillId, skill.revision || 0, operation.controller.signal);
            }
        } catch (error) {
            if (!isCurrent()) return;
            if (error instanceof ApiError && error.status === 401) {
                if (actionRef.current === operation) actionRef.current = null;
                expiredRef.current();
                setView({ ...blank(scope), status: "error", message: "登录已失效，请重新登录。" });
                return;
            }
            uncertain = true;
        } finally {
            if (actionRef.current === operation && operation.controller.signal.aborted) actionRef.current = null;
        }
        if (!isCurrent()) return;
        try {
            const [candidates, grants] = await Promise.all([
                teamSkillApi.candidates(auth.session, operation.controller.signal),
                teamSkillApi.memberGrants(auth.session, member.id, operation.controller.signal),
            ]);
            if (!isCurrent()) return;
            setView({ ...blank(scope), status: "ready", candidates: candidates.skills, grants: grants.skills, notice: uncertain ? "操作结果已刷新，请核对当前授权。" : kind === "grant" ? "技能授权已更新。" : "技能授权已撤销。" });
        } catch (error) {
            if (!isCurrent()) return;
            if (error instanceof ApiError && error.status === 401) expiredRef.current();
            setView({ ...blank(scope), status: "error", message: "操作结果尚未确认，请刷新后核对当前授权。" });
        } finally {
            if (actionRef.current === operation) actionRef.current = null;
        }
    };

    if (!allowed) return null;
    const grantsById = new Map(current.grants.map((item) => [item.skillId, item]));
    const activeGrants = current.grants.filter((item) => item.active);
    const disabled = current.status !== "ready" || current.busy;
    return <section className="team-member-card team-member-form" aria-label="成员技能授权">
        <h2>成员技能授权</h2>
        <p className="team-member-muted">选择成员并授权技能版本，成员可以在团队分镜中引用已授权技能。</p>
        {!availableMembers.length ? <p>暂无团队成员。</p> : <label>选择成员<Select aria-label="选择技能授权成员" value={member?.id} options={memberOptions} disabled={current.busy} onChange={(value: string) => { scopeRef.current = ""; setMemberId(value); }} /></label>}
        {member && !member.active ? <Alert type="warning" showIcon title="成员已停用，不能新增授权；已有授权仍可撤销。" /> : null}
        {member && current.status === "loading" ? <p role="status">正在读取技能授权…</p> : null}
        {member && current.status === "error" ? <Alert type="error" showIcon title={current.message} action={<Button onClick={() => setRefresh((value) => value + 1)}>刷新授权</Button>} /> : null}
        {member && current.notice ? <Alert type="info" showIcon title={current.notice} /> : null}
        {member && current.status === "ready" ? <>
            <h3>当前授权</h3>
            {activeGrants.length ? <ul className="team-member-list">{activeGrants.map((item) => <li key={item.skillId}>
                <span><strong>{item.name || `不可用技能（${item.skillId.slice(0, 8)}）`}</strong>{item.version ? ` · ${item.version}` : ""}</span>
                <Button size="small" disabled={disabled} onClick={() => void change("revoke", item)}>撤销授权</Button>
            </li>)}</ul> : <p className="team-member-muted">该成员暂无技能授权。</p>}
            <h3>可授权技能</h3>
            {current.candidates.length ? <ul className="team-member-list">{current.candidates.map((item) => {
                const grant = grantsById.get(item.skillId);
                const sameVersion = Boolean(grant?.active && grant.versionId === item.versionId && grant.contentHash === item.contentHash);
                return <li key={item.skillId}>
                    <span><strong>{item.name}</strong>{item.version ? ` · ${item.version}` : ""}{item.description ? <span className="team-member-muted"> · {item.description}</span> : null}</span>
                    <Button size="small" disabled={disabled || !member.active || sameVersion} onClick={() => void change("grant", item, grant)}>{sameVersion ? "已授权" : grant?.active ? "更新授权" : "授权"}</Button>
                </li>;
            })}</ul> : <p className="team-member-muted">暂无可授权技能。</p>}
        </> : null}
    </section>;
}
