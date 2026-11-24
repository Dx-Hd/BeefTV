import { TeamAvailablePoints } from "@/components/team/team-available-points";
import { Alert, Button, InputNumber } from "antd";
import { useRef, useState } from "react";
import { AppModal } from "@/components/ui/product/app-modal";
import type { TeamGenerationBatchItem, TeamGenerationBatchQuote, TeamGenerationBatchRequest } from "@/services/api/team-member";

export const MAX_TEAM_BATCH_RESULTS = 24;
type BatchNode = { id: string; title?: string };
type QuotedItem = TeamGenerationBatchRequest["items"][number];

export function batchQuoteItems(quote: TeamGenerationBatchQuote, canvasId: string, revision: number, requested: TeamGenerationBatchItem[]): QuotedItem[] {
    const expected = new Map(requested.map(item => [item.nodeId, item.count]));
    const total = requested.reduce((sum, item) => sum + item.count, 0);
    if (expected.size !== requested.length || total < 1 || total > MAX_TEAM_BATCH_RESULTS ||
        quote?.canvasId !== canvasId || quote.canvasRevision !== revision ||
        !Number.isSafeInteger(quote.totalPoints) || quote.totalPoints < 0 ||
        quote.totalTasks !== total || !Array.isArray(quote.items) || quote.items.length !== expected.size) {
        throw new Error("批量报价不完整或画布已变化，请重新报价。");
    }
    const seen = new Set<string>();
    let quotedPoints = 0;
    const items = quote.items.map(item => {
        const detail = item?.quote;
        if (!detail || seen.has(detail.nodeId) || expected.get(detail.nodeId) !== item.count ||
            !Number.isSafeInteger(item.count) || item.count < 1 || detail.canvasRevision !== revision ||
            !Number.isSafeInteger(detail.configRevision) || detail.configRevision < 0 ||
            !Number.isSafeInteger(detail.pricing?.rateRevision) || detail.pricing.rateRevision < 0 ||
            (detail.promptFingerprint === undefined ? detail.effectivePrompt !== undefined : !/^[a-f0-9]{64}$/u.test(detail.promptFingerprint) || typeof detail.effectivePrompt !== "string" || !detail.effectivePrompt.trim() || new TextEncoder().encode(detail.effectivePrompt).length > 1 << 20) ||
            !Number.isSafeInteger(detail.pricing?.points) || detail.pricing.points < 0) {
            throw new Error("批量报价不完整或画布已变化，请重新报价。");
        }
        seen.add(detail.nodeId);
        quotedPoints += item.count * detail.pricing.points;
        return { nodeId: detail.nodeId, count: item.count, configRevision: detail.configRevision, rateRevision: detail.pricing.rateRevision, ...(detail.promptFingerprint ? { promptFingerprint: detail.promptFingerprint } : {}) };
    });
    if (!Number.isSafeInteger(quotedPoints) || quotedPoints !== quote.totalPoints) throw new Error("批量报价不完整或画布已变化，请重新报价。");
    return items;
}

export function TeamBatchGenerationDialog({ session, nodes, onQuote, onConfirm, onClose }: {
    session?: string;
    nodes: BatchNode[];
    onQuote: (items: TeamGenerationBatchItem[]) => Promise<TeamGenerationBatchQuote>;
    onConfirm: (quote: TeamGenerationBatchQuote, items: TeamGenerationBatchItem[]) => Promise<void>;
    onClose: () => void;
}) {
    const [counts, setCounts] = useState<Record<string, number | null>>(() => Object.fromEntries(nodes.map(node => [node.id, 1])));
    const [quoted, setQuoted] = useState<{ quote: TeamGenerationBatchQuote; items: TeamGenerationBatchItem[] }>();
    const [error, setError] = useState("");
    const [busy, setBusy] = useState(false);
    const inFlight = useRef(false);
    const items = nodes.map(node => ({ nodeId: node.id, count: counts[node.id] }));
    const validCounts = items.every(item => Number.isSafeInteger(item.count) && (item.count ?? 0) >= 1 && (item.count ?? 0) <= MAX_TEAM_BATCH_RESULTS);
    const total = items.reduce((sum, item) => sum + (item.count ?? 0), 0);
    const getQuote = async () => {
        if (inFlight.current || !validCounts || total > MAX_TEAM_BATCH_RESULTS) return;
        inFlight.current = true; setBusy(true); setError("");
        const request = items.map(item => ({ nodeId: item.nodeId, count: item.count! }));
        try { setQuoted({ quote: await onQuote(request), items: request }); }
        catch (cause) { setError(cause instanceof Error ? cause.message : "批量积分报价失败。"); }
        finally { inFlight.current = false; setBusy(false); }
    };
    const confirm = async () => {
        if (!quoted || inFlight.current) return;
        inFlight.current = true; setBusy(true); setError("");
        try { await onConfirm(quoted.quote, quoted.items); }
        catch (cause) { setError(cause instanceof Error ? cause.message : "无法保存生成操作记录，未提交生成。"); }
        finally { inFlight.current = false; setBusy(false); }
    };
    return <AppModal open title={quoted ? "确认批量生成" : "批量生成"} scrollBody
        onCancel={() => { if (!inFlight.current) onClose(); }} closable={!busy} maskClosable={!busy} keyboard={!busy}
        footer={quoted ? <>
            <Button disabled={busy} onClick={() => setQuoted(undefined)}>重新调整</Button>
            <Button disabled={busy} onClick={onClose}>取消</Button>
            <Button type="primary" loading={busy} onClick={() => void confirm()}>确认生成</Button>
        </> : <>
            <Button disabled={busy} onClick={onClose}>取消</Button>
            <Button type="primary" loading={busy} disabled={!validCounts || total > MAX_TEAM_BATCH_RESULTS} onClick={() => void getQuote()}>查看总积分</Button>
        </>}>
        <div className="team-member-form">
            {error ? <Alert type="error" showIcon title={error} /> : null}
            {quoted ? <>
                <p>共 {quoted.quote.totalTasks} 个结果，将预留 {quoted.quote.totalPoints} 积分。</p>
                <TeamAvailablePoints session={session} required={quoted.quote.totalPoints} />
                {quoted.quote.items.map(item => <div key={item.quote.nodeId}><p>{nodes.find(node => node.id === item.quote.nodeId)?.title || "未命名节点"}：{item.count} 个结果，每个 {item.quote.pricing.points} 积分</p>{item.quote.effectivePrompt ? <details><summary>查看实际发送的提示词</summary><pre style={{ whiteSpace: "pre-wrap", overflowWrap: "anywhere" }}>{item.quote.effectivePrompt}</pre></details> : null}</div>)}
            </> : <>
                {nodes.map(node => <label key={node.id}>{node.title || "未命名节点"}
                    <InputNumber aria-label={`生成数量 ${node.id}`} min={1} max={MAX_TEAM_BATCH_RESULTS} precision={0} value={counts[node.id]} onChange={value => setCounts(current => ({ ...current, [node.id]: value }))} />
                </label>)}
                <p>共 {total} 个结果，最多 {MAX_TEAM_BATCH_RESULTS} 个。</p>
                {total > MAX_TEAM_BATCH_RESULTS ? <Alert type="warning" showIcon title="结果总数不能超过 24 个。" /> : null}
            </>}
        </div>
    </AppModal>;
}
