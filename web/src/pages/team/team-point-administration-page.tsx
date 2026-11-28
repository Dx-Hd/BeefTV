import { Alert, Button, InputNumber, Select } from "antd";
import { ChevronRight } from "lucide-react";
import { useEffect, useRef, useState } from "react";

import { TeamPointLedger } from "./team-point-ledger";
import { MemberLimitEditor } from "@/components/team/member-point-limit-editor";
import { formatTeamPointUsage, type Team, type TeamPointUsage } from "@/services/api/team";
import {
    grantAccountTeamPoints, listPointAdminTeams, readTeamPointAdministration, setAccountMemberPointLimit,
    type TeamAccountSession, type TeamPointAdministration,
} from "@/services/api/team-member";
import { pendingTeamGrants, submitTeamGrant } from "@/pages/settings/team-point-grant";
import type { PendingGrant } from "@/pages/settings/team-points-grant-journal";


export function TeamPointAdministrationPage({ account }: { account: TeamAccountSession }) {
    const [teams, setTeams] = useState<Team[]>();
    const [teamId, setTeamId] = useState(() => new URLSearchParams(window.location.search).get("team") || "");
    const [refresh, setRefresh] = useState(0);
    const [error, setError] = useState("");
    const [busy, setBusy] = useState(false);
    useEffect(() => {
        if (!account.user.isSuperAdmin) return;
        const cancel = new AbortController();
        setError("");
        void listPointAdminTeams(account.user.id, cancel.signal).then(items => {
            if (cancel.signal.aborted) return;
            setTeams(items);
            setTeamId(id => id || (items.length === 1 ? items[0].id : ""));
        }).catch((cause: unknown) => {
            if (!cancel.signal.aborted) setError(cause instanceof Error ? cause.message : "团队列表读取失败");
        });
        return () => cancel.abort();
    }, [account.user.id, account.user.isSuperAdmin, refresh]);
    const selected = teams?.find(t => t.id === teamId);

    return <main className="team-member-page team-points-page">
        <header className="team-member-header"><h1>团队积分</h1><Button href="/team">返回团队空间</Button></header>
        <div className="team-member-content">
            {!account.user.isSuperAdmin ? <Alert type="warning" showIcon title="仅最高权限账号可以管理团队积分" /> : <>
                <div className="team-points-team-controls">
                    <label htmlFor="point-admin-team">团队</label>
                    <Select id="point-admin-team" aria-label="选择团队" loading={!teams && !error} disabled={busy || !teams?.length}
                        value={selected?.id} placeholder="选择团队" options={teams?.map(t => ({ value: t.id, label: t.name }))}
                        onChange={id => { setTeamId(id); const url = new URL(window.location.href); url.searchParams.set("team", id); window.history.replaceState(null, "", url); }} />
                    <Button disabled={busy} onClick={() => setRefresh(n => n + 1)}>刷新</Button>
                </div>
                {error ? <Alert type="error" showIcon title={error} /> : selected ? (
                    <TeamPointDetails key={selected.id} accountId={account.user.id} canOpenCanvas={account.teams.some(t => t.active && t.teamId === selected.id)} team={selected} refresh={refresh} reload={() => setRefresh(n => n + 1)} busy={busy} setBusy={setBusy} />
                ) : teams && <p className="team-member-muted">{!teams.length ? "还没有团队。" : teamId ? "指定的团队不可用，请重新选择。" : "请选择要管理的团队。"}</p>}
            </>}
        </div>
    </main>;
}

type DetailProps = {
    accountId: string; canOpenCanvas: boolean; team: Team; refresh: number; reload: () => void;
    busy: boolean; setBusy: (value: boolean) => void;
};

function TeamPointDetails({ accountId, canOpenCanvas, team, refresh, reload, busy, setBusy }: DetailProps) {
    const [view, setView] = useState<TeamPointAdministration>();
    const [loading, setLoading] = useState(true);
    const [loadError, setLoadError] = useState("");
    const [writeError, setWriteError] = useState("");
    const [notice, setNotice] = useState("");
    const [amount, setAmount] = useState<number | null>(null);
    const [pending, setPending] = useState<PendingGrant>();
    const [journalReady, setJournalReady] = useState(false);
    const working = useRef(false);
    const journalKey = `hosted-team-points:${accountId}:${team.id}`;
    const adoptGrant = (next?: PendingGrant) => {
        setPending(next);
        setAmount(next?.amount ?? null);
    };
    useEffect(() => {
        let active = true;
        void pendingTeamGrants(journalKey).then(items => {
            if (active) { adoptGrant(items[0]); setJournalReady(true); }
        }).catch((cause: unknown) => { if (active) setWriteError(cause instanceof Error ? cause.message : "无法读取上次发放记录"); });
        return () => { active = false; };
    }, [journalKey]);
    useEffect(() => {
        const cancel = new AbortController();
        setLoading(true); setLoadError("");
        void readTeamPointAdministration(accountId, team.id, cancel.signal).then(data => {
            if (!cancel.signal.aborted) setView(data);
        }).catch((cause: unknown) => {
            if (!cancel.signal.aborted) { setView(undefined); setLoadError(cause instanceof Error ? cause.message : "团队积分读取失败"); }
        }).finally(() => { if (!cancel.signal.aborted) setLoading(false); });
        return () => cancel.abort();
    }, [accountId, team.id, refresh]);

    const save = async (write: () => Promise<unknown>, success: string) => {
        if (working.current || loading || !view) return;
        working.current = true;
        setBusy(true); setWriteError(""); setNotice("");
        try { await write(); setNotice(success); }
        catch (cause) { setWriteError(cause instanceof Error ? cause.message : "操作结果未确认，请刷新核对。"); }
        finally { working.current = false; setBusy(false); reload(); }
    };
    const grant = () => {
        const attempt = pending || (amount !== null && Number.isSafeInteger(amount) && amount > 0
            ? { teamId: team.id, operationId: crypto.randomUUID(), amount, expectedBalance: view?.account.balance } : undefined);
        if (!attempt || !journalReady) return;
        void save(() => submitTeamGrant(journalKey, attempt, Boolean(pending),
            item => grantAccountTeamPoints(accountId, item.teamId, item.operationId, item.amount, item.expectedBalance), adoptGrant), "积分已发放");
    };
    const setLimit = (member: TeamPointUsage, limit: number | null) =>
        save(() => setAccountMemberPointLimit(accountId, team.id, member.memberId, limit, member.limitRevision), limit === null ? "成员上限已取消" : "成员上限已保存");

    if (loadError) return <Alert type="error" showIcon title={loadError} />;
    if (!view) return <p role="status">正在读取团队积分…</p>;
    const disabled = busy || loading;
    const usage = new Map(view.usage.map(item => [item.memberId, item]));
    return <>
        {writeError && <Alert type="error" showIcon title={writeError} />}
        {notice && <Alert role="status" type="success" showIcon title={notice} />}
        <section className="team-member-card team-member-form" aria-label="积分发放">
            <h2>团队余额</h2><strong className="team-member-balance">{view.account.balance} <small>积分</small></strong>
            {!pending && amount !== null && Number.isSafeInteger(amount) && amount > 0 && <p aria-live="polite" aria-label="发放预览">{Number.isSafeInteger(view.account.balance + amount)
                ? `向「${team.name}」发放 ${amount} 积分，团队余额从 ${view.account.balance} 变为 ${view.account.balance + amount}。`
                : "发放后余额将超过允许的范围。"}</p>}
            <form className="team-points-grant-controls" onSubmit={event => { event.preventDefault(); grant(); }}>
                <label htmlFor="team-grant-amount">发放数量</label>
                <InputNumber id="team-grant-amount" aria-label="发放数量" min={1} max={Number.MAX_SAFE_INTEGER} precision={0} value={amount} disabled={disabled || !journalReady || !!pending} onChange={setAmount} />
                <Button type="primary" htmlType="submit" disabled={disabled || !journalReady || !amount || !Number.isSafeInteger(amount) || amount < 1 || (!pending && !Number.isSafeInteger(view.account.balance + amount))}>{pending ? "核对并重试" : "发放积分"}</Button>
            </form>
            {pending && !busy && <Alert type="warning" showIcon title="上次发放结果待确认，可按原操作编号核对并重试。" />}
        </section>
        <section className="team-member-card team-member-form" aria-label="成员使用上限">
            <h2>成员使用上限</h2>
            {view.members.length ? <ul className="team-points-members">{view.members.map(member => {
                const item = usage.get(member.id);
                const identity = <><strong>{member.displayName}</strong><span className="team-member-muted">{member.login}</span></>;
                return <li key={member.id}>{item ? (
                    <MemberLimitEditor name={member.displayName} usage={item} busy={disabled} onSave={value => setLimit(item, value)}
                        summary={<>
                            {identity}
                            <span>{formatTeamPointUsage(item)}</span>
                            <span className="team-points-member-action"><ChevronRight size={14} aria-hidden="true" />管理积分上限</span>
                        </>} />
                ) : <div className="team-points-member-heading">{identity}</div>}</li>;
            })}</ul> : <p className="team-member-muted">这个团队还没有成员。</p>}
        </section>
        <TeamPointLedger accountId={accountId} team={team} members={view.members} canOpenCanvas={canOpenCanvas} busy={busy} setBusy={setBusy} refresh={refresh} onChanged={reload} />
    </>;
}
