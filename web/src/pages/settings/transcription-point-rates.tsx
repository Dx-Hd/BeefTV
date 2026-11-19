import { Alert, App, Button, InputNumber, Select } from "antd";
import { Plus, Trash2 } from "lucide-react";
import { useEffect, useState } from "react";

import { ApiError, http } from "@/services/api/request";

type TranscriptionModel = { id: string; displayName: string };
type TranscriptionRate = { modelId: string; pointsPerMinute: number };
type RateDraft = { modelId: string; pointsPerMinute: number | null };
type TranscriptionRates = { revision: number; items: TranscriptionRate[] };

export function TranscriptionPointRatesSection() {
    const { message, modal } = App.useApp();
    const [revision, setRevision] = useState(0);
    const [items, setItems] = useState<RateDraft[]>([]);
    const [models, setModels] = useState<TranscriptionModel[]>([]);
    const [loading, setLoading] = useState(true);
    const [busy, setBusy] = useState(false);
    const [error, setError] = useState("");
    const [conflict, setConflict] = useState(false);
    const [loadSequence, setLoadSequence] = useState(0);

    useEffect(() => {
        const controller = new AbortController();
        setLoading(true);
        setError("");
        void http.get<TranscriptionRates>("/settings/transcription-point-rates", { signal: controller.signal }).then(data => {
            if (controller.signal.aborted) return;
            setRevision(data.revision);
            setItems(data.items);
            setConflict(false);
        }).catch((reason: unknown) => {
            if (!controller.signal.aborted) setError(reason instanceof Error ? reason.message : "无法读取字幕积分定价");
        }).finally(() => { if (!controller.signal.aborted) setLoading(false); });
        return () => controller.abort();
    }, [loadSequence]);

    const refreshModels = async () => {
        if (loading || busy) return;
        setBusy(true);
        try {
            const result = await http.post<{ models: TranscriptionModel[] }>("/settings/transcription-models/refresh", {});
            setModels(result.models);
            message.success("已读取云端转写模型");
        } catch (reason) {
            message.error(reason instanceof Error ? reason.message : "读取模型失败");
        } finally { setBusy(false); }
    };

    const save = async () => {
        if (loading || busy || conflict) return;
        if (items.some(item => !item.modelId || item.pointsPerMinute === null || !Number.isSafeInteger(item.pointsPerMinute) || item.pointsPerMinute < 1) || new Set(items.map(item => item.modelId)).size !== items.length) {
            message.error("请选择不同的模型并填写正整数积分");
            return;
        }
        setBusy(true);
        try {
            const data = await http.put<TranscriptionRates>("/settings/transcription-point-rates", { revision, items });
            setRevision(data.revision);
            setItems(data.items);
            message.success("字幕积分定价已保存");
        } catch (reason) {
            if (reason instanceof ApiError && (reason.status === 409 || reason.code === 409)) setConflict(true);
            else message.error(reason instanceof Error ? reason.message : "保存字幕积分定价失败");
        } finally { setBusy(false); }
    };

    const reload = () => modal.confirm({
        title: "重新读取字幕定价？",
        content: "重新读取会替换当前未保存的草稿，读取后请核对并主动保存。",
        okText: "重新读取",
        cancelText: "保留草稿",
        onOk: () => setLoadSequence(value => value + 1),
    });
    const options = Array.from(new Map([...items.filter(item => item.modelId).map(item => [item.modelId, { value: item.modelId, label: item.modelId }] as const), ...models.map(item => [item.id, { value: item.id, label: item.displayName || item.id }] as const)]).values());
    const update = (index: number, patch: Partial<RateDraft>) => setItems(rows => rows.map((row, position) => position === index ? { ...row, ...patch } : row));

    return <section className="space-y-3" aria-label="字幕转写积分定价">
        <h2>字幕转写积分定价</h2>
        <Alert type="info" showIcon title="由工作区所有者设置每分钟积分，未配置的模型不可用；实际积分按音频采样时长计算并向上取整。" description="模型目录仅在点击读取按钮时刷新。常用音视频需使用可用的受限解码器处理。" />
        {error ? <Alert type="error" showIcon title={error} action={<Button disabled={loading || busy} onClick={reload}>重新读取</Button>} /> : null}
        {conflict ? <Alert type="warning" showIcon title="定价版本已变化，当前草稿已保留" action={<Button disabled={loading || busy} onClick={reload}>重新读取</Button>} /> : null}
        <Button disabled={loading || busy} loading={busy} onClick={() => void refreshModels()}>读取云端转写模型</Button>
        {items.map((item, index) => <div key={index} className="grid min-w-0 gap-3 rounded-lg border border-border p-4 md:grid-cols-[minmax(0,2fr)_minmax(110px,1fr)_auto] md:items-end">
            <label className="min-w-0 space-y-2 text-sm"><span>转写模型</span><Select aria-label={`第 ${index + 1} 条转写模型`} className="w-full" showSearch optionFilterProp="label" value={item.modelId || undefined} options={options} placeholder="先读取模型" disabled={loading || busy} onChange={modelId => update(index, { modelId })} /></label>
            <label className="min-w-0 space-y-2 text-sm"><span>每分钟积分</span><InputNumber aria-label={`第 ${index + 1} 条转写积分`} className="w-full" min={1} max={10000000} precision={0} value={item.pointsPerMinute} disabled={loading || busy} onChange={pointsPerMinute => update(index, { pointsPerMinute })} /></label>
            <Button aria-label={`删除第 ${index + 1} 条转写定价`} icon={<Trash2 className="size-4" />} disabled={loading || busy} onClick={() => setItems(rows => rows.filter((_, position) => position !== index))} />
        </div>)}
        {!items.length && !loading && !error ? <p className="text-sm text-muted-foreground">尚未设置字幕转写积分定价。</p> : null}
        <div className="flex flex-wrap gap-3"><Button icon={<Plus className="size-4" />} disabled={loading || busy || !!error} onClick={() => setItems(rows => [...rows, { modelId: "", pointsPerMinute: null }])}>添加转写定价</Button><Button aria-label="保存转写定价" loading={busy} disabled={loading || busy || !!error || conflict} onClick={() => void save()}>保存转写定价</Button></div>
    </section>;
}
