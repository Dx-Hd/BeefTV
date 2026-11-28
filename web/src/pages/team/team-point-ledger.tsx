import { Alert, Button, Input, InputNumber, Select } from "antd";
import { useEffect, useRef, useState } from "react";
import { PaginationBar } from "@/components/layout/workspace-page";
import { AppModal } from "@/components/ui/product/app-modal";
import { teamPointEventLabel, type Team, type TeamMember } from "@/services/api/team";
import { ApiError } from "@/services/api/request";
import { correctGrant, readLedger, type LedgerEntry, type LedgerPage } from "@/services/api/team-ledger";
import { pendingTeamGrants, submitTeamGrant } from "@/pages/settings/team-point-grant";
import type { PendingGrant } from "@/pages/settings/team-points-grant-journal";

const kinds = ["grant", "grant_correction", "limit", "reserve", "settled", "refunded"];
const emptyFilters = { start: "", end: "", memberId: "", kind: "", eventId: "" };
function dayBoundary(day: string, offset: number) {
    if (!day) return undefined;
    const [year, month, date] = day.split("-").map(Number);
    return new Date(year, month - 1, date + offset).toISOString();
}
const taskStates: Record<string, string> = { pending: "等待中", queued: "排队中", running: "进行中", succeeded: "已完成", completed: "已完成", failed: "失败", cancelled: "已取消" };

type Props = { accountId: string; team: Team; members: TeamMember[]; canOpenCanvas: boolean; refresh: number; onChanged: () => void; busy: boolean; setBusy: (value: boolean) => void };

export function TeamPointLedger({ accountId, team, members, canOpenCanvas, refresh, onChanged, busy, setBusy }: Props) {
    const [filters, setFilters] = useState(emptyFilters);
    const [paging, setPaging] = useState<{ page: number; size: number; snapshot?: number }>({ page: 1, size: 20 });
    const [result, setResult] = useState<LedgerPage>();
    const [error, setError] = useState("");
    const [receipt, setReceipt] = useState("");
    const [task, setTask] = useState<LedgerEntry>();
    const [original, setOriginal] = useState<LedgerEntry>();
    const [target, setTarget] = useState<number | null>(null);
    const [reason, setReason] = useState("");
    const [pending, setPending] = useState<PendingGrant>();
    const [journalReady, setJournalReady] = useState(false);
    const [adjustError, setAdjustError] = useState("");
    const working = useRef(false);
    const journalKey = `team-grant-corrections:${accountId}:${team.id}`;
    useEffect(() => {
        let active = true;
        void pendingTeamGrants(journalKey)
            .then((items) => {
                if (active) {
                    setPending(items[0]);
                    setJournalReady(true);
                }
            })
            .catch((cause: Error) => {
                if (active) setAdjustError(cause.message);
            });
        return () => {
            active = false;
        };
    }, [journalKey]);
    useEffect(() => {
        setPaging((p) => (p.page === 1 && p.snapshot === undefined ? p : { page: 1, size: p.size }));
    }, [refresh]);
    useEffect(() => {
        const cancel = new AbortController();
        setResult(undefined);
        setError("");
        if (filters.start && filters.end && filters.start > filters.end) {
            setError("开始日期不能晚于结束日期。");
            return;
        }
        void readLedger(
            accountId,
            team.id,
            {
                ...paging,
                from: dayBoundary(filters.start, 0),
                until: dayBoundary(filters.end, 1),
                memberId: filters.memberId || undefined,
                kind: filters.kind || undefined,
                eventId: filters.eventId || undefined,
            },
            cancel.signal,
        )
            .then((page) => {
                if (!cancel.signal.aborted) setResult(page);
            })
            .catch((cause: Error) => {
                if (!cancel.signal.aborted) setError(cause.message);
            });
        return () => cancel.abort();
    }, [accountId, team.id, filters, paging, refresh]);
    function filter(values: Partial<typeof emptyFilters>) {
        setPaging((p) => ({ page: 1, size: p.size }));
        setFilters((f) => ({ ...f, ...values }));
    }
    function startCorrection(entry: LedgerEntry) {
        setOriginal(entry);
        setTarget(entry.effectiveTotal ?? entry.amount);
        setReason("");
        setAdjustError("");
        setReceipt("");
    }
    async function commitCorrection() {
        const old = original?.effectiveTotal ?? original?.amount;
        const adjustment =
            pending?.adjustment ??
            (original && old !== undefined && target !== null && Number.isSafeInteger(target) && target >= 0 && target !== old && reason.trim()
                ? { sourceEventId: original.id, expectedTotal: old, correctedTotal: target, reason: reason.trim() }
                : undefined);
        if (!adjustment || busy || working.current || !journalReady) return;
        const attempt = pending ?? { teamId: team.id, operationId: crypto.randomUUID(), amount: Math.abs(adjustment.correctedTotal - adjustment.expectedTotal), adjustment };
        working.current = true;
        setBusy(true);
        setAdjustError("");
        setReceipt("");
        try {
            await submitTeamGrant(journalKey, attempt, Boolean(pending), (item) => correctGrant(accountId, team.id, item.operationId, item.adjustment!), setPending);
            setOriginal(undefined);
            setReceipt("发放已更正，原流水与更正流水均已保留。");
            onChanged();
        } catch (cause) {
            if (cause instanceof ApiError && cause.reason === "team_point_grant_changed") setOriginal(undefined);
            setAdjustError(cause instanceof Error ? cause.message : "更正结果未确认，请按原操作核对。");
            onChanged();
        } finally {
            working.current = false;
            setBusy(false);
        }
    }
    return (
        <section className="team-member-card team-member-form" aria-label="积分流水">
            <h2>积分流水</h2>
            <div className="team-points-filters">
                <label className="team-points-date-filter">
                    开始日期
                    <Input type="date" aria-label="开始日期" value={filters.start} onChange={(e) => filter({ start: e.target.value })} />
                </label>
                <label className="team-points-date-filter">
                    结束日期
                    <Input type="date" aria-label="结束日期" value={filters.end} onChange={(e) => filter({ end: e.target.value })} />
                </label>
                <label>
                    成员
                    <Select aria-label="筛选成员" value={filters.memberId} options={[{ value: "", label: "全部成员" }, ...members.map((m) => ({ value: m.id, label: m.displayName }))]} onChange={(memberId) => filter({ memberId })} />
                </label>
                <label>
                    流水类型
                    <Select aria-label="筛选类型" value={filters.kind} options={[{ value: "", label: "全部类型" }, ...kinds.map((kind) => ({ value: kind, label: teamPointEventLabel(kind) }))]} onChange={(kind) => filter({ kind })} />
                </label>
                <Button onClick={() => filter(emptyFilters)}>清除筛选</Button>
            </div>
            {filters.eventId && (
                <p>
                    正在查看原始发放单{" "}
                    <Button size="small" onClick={() => filter({ eventId: "" })}>
                        查看全部流水
                    </Button>
                </p>
            )}
            {error && <Alert type="error" showIcon title={error} />}
            {receipt && <Alert role="status" type="success" showIcon title={receipt} />}
            {adjustError && !original && <Alert type="error" showIcon title={adjustError} />}
            {pending && !original && (
                <Alert
                    type="warning"
                    showIcon
                    title="有一笔更正等待核对"
                    action={
                        <Button disabled={busy} onClick={() => void commitCorrection()}>
                            核对并重试更正
                        </Button>
                    }
                />
            )}
            {!error &&
                (!result ? (
                    <p role="status">正在读取积分流水…</p>
                ) : result.items.length ? (
                    <ul className="team-points-ledger">
                        {result.items.map((e) => (
                            <li key={e.id}>
                                <strong>
                                    {teamPointEventLabel(e.kind)}
                                    {e.kind === "settled" ? (e.taskId ? ` ${e.chargePoints} 积分` : "") : e.kind === "limit" ? "" : ` ${e.amount > 0 ? "+" : ""}${e.amount} 积分`}
                                </strong>
                                <div className="team-points-ledger-detail">
                                    {e.kind === "settled" && <span>余额变动 {e.amount} 积分，已在预留时扣除。</span>}
                                    {e.kind === "grant" && <span>当前计入 {e.effectiveTotal} 积分</span>}
                                    {e.note && <span>{e.note}</span>}
                                </div>
                                <time dateTime={e.createdAt}>{new Date(e.createdAt).toLocaleString()}</time>
                                <div className="team-points-ledger-people">
                                    <span>操作人 {e.actorName}</span>
                                    <span>{e.memberName && `成员 ${e.memberName}`}</span>
                                </div>
                                <div className="team-points-ledger-actions">
                                    {e.kind === "grant" && (
                                        <Button size="small" disabled={busy || !!pending || !journalReady} onClick={() => startCorrection(e)}>
                                            更正发放
                                        </Button>
                                    )}
                                    {e.sourceEventId && (
                                        <Button size="small" onClick={() => filter({ ...emptyFilters, eventId: e.sourceEventId! })}>
                                            查看原单
                                        </Button>
                                    )}
                                    {e.taskId && (
                                        <Button size="small" onClick={() => setTask(e)}>
                                            查看画布任务
                                        </Button>
                                    )}
                                </div>
                            </li>
                        ))}
                    </ul>
                ) : (
                    <p>没有符合条件的积分流水。</p>
                ))}
            {result && <PaginationBar current={paging.page} pageSize={paging.size} total={result.total} onChange={(page, size) => setPaging({ page, size, snapshot: result.snapshot })} />}
            <AppModal
                title="更正发放"
                open={!!original}
                onCancel={() => {
                    if (!busy) setOriginal(undefined);
                }}
                footer={null}
            >
                {original && (
                    <div className="team-member-form team-points-dialog-content">
                        <p>
                            团队「{team.name}」原单发放 {original.amount} 积分，当前计入 {original.effectiveTotal} 积分。
                        </p>
                        <label>
                            正确发放数量
                            <InputNumber aria-label="正确发放数量" min={0} max={Number.MAX_SAFE_INTEGER} precision={0} disabled={busy || !!pending} value={target} onChange={setTarget} />
                        </label>
                        <label>
                            更正原因
                            <Input aria-label="更正原因" maxLength={200} disabled={busy || !!pending} value={reason} onChange={(e) => setReason(e.target.value)} />
                        </label>
                        {target !== null && original.effectiveTotal !== undefined && (
                            <p>
                                本次余额变动 {target - original.effectiveTotal > 0 ? "+" : ""}
                                {target - original.effectiveTotal} 积分。
                            </p>
                        )}
                        {adjustError && <Alert type="error" showIcon title={adjustError} />}
                        <Button
                            type="primary"
                            loading={busy}
                            disabled={!journalReady || (!pending && (target === null || !Number.isSafeInteger(target) || target < 0 || target === original.effectiveTotal || !reason.trim()))}
                            onClick={() => void commitCorrection()}
                        >
                            {pending ? "核对并重试更正" : "确认更正"}
                        </Button>
                    </div>
                )}
            </AppModal>
            <AppModal title="画布任务" open={!!task} footer={null} onCancel={() => setTask(undefined)}>
                {task && (
                    <div className="team-member-form team-points-dialog-content">
                        <p>画布 {task.canvasTitle || task.canvasId}</p>
                        <p>画布编号 {task.canvasId}</p>
                        <p>节点 {task.nodeId}</p>
                        <p>任务编号 {task.taskId}</p>
                        <p>任务状态 {taskStates[task.taskStatus || ""] || task.taskStatus || "原任务记录不可用"}</p>
                        <p>模型 {task.modelKey}</p>
                        <p>
                            计费 {teamPointEventLabel(task.chargeStatus === "reserved" ? "reserve" : task.chargeStatus || "")} · {task.chargePoints} 积分
                        </p>
                        {canOpenCanvas && task.canvasAvailable && (
                            <Button href={`/team?team=${encodeURIComponent(team.id)}&openCanvas=${encodeURIComponent(task.canvasId!)}`} target="_blank" rel="noopener">
                                打开所属画布
                            </Button>
                        )}
                    </div>
                )}
            </AppModal>
        </section>
    );
}
