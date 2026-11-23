import { Alert, App, Button, InputNumber, Select } from "antd";
import { Plus, Trash2 } from "lucide-react";
import { useEffect, useMemo, useState } from "react";

import { getArtCritiquePointRates, saveArtCritiquePointRates, type ArtCritiquePointRate, type ArtCritiqueStage } from "@/services/api/art-critique-point-rates";
import { ApiError } from "@/services/api/request";
import { channelModelProfile, decodeChannelModel, modelOptionLabel, useEffectiveConfig } from "@/stores/use-config-store";

type Draft = Omit<ArtCritiquePointRate, "stage" | "pointsPerCall" | "apiCostMicros" | "maxOutputTokens" | "maxRequestBytes" | "maxImageBytes" | "maxImagePixels"> & {
    stage: ArtCritiqueStage | "";
    pointsPerCall: number | null;
    apiCostYuan: number | null;
    maxOutputTokens: number | null;
    maxRequestBytes: number | null;
    maxImageBytes: number | null;
    maxImagePixels: number | null;
};

const stageOptions: Array<{ value: ArtCritiqueStage; label: string }> = [
    { value: "analyze_art_scene", label: "场景理解" },
    { value: "review_art_composition", label: "构图检查" },
    { value: "review_art_color", label: "色彩检查" },
    { value: "review_art_lighting", label: "光线检查" },
    { value: "review_art_structure", label: "结构检查" },
    { value: "aggregate_art_critique", label: "问题整理" },
    { value: "ground_art_critique_issues", label: "问题定位" },
    { value: "verify_art_critique", label: "独立复核" },
    { value: "generate_art_edit_prompts", label: "修改提示词" },
];

function toDraft(rate: ArtCritiquePointRate): Draft {
    const { apiCostMicros, ...rest } = rate;
    return { ...rest, apiCostYuan: apiCostMicros / 1_000_000 };
}

function validInteger(value: number | null, minimum: number, maximum: number): value is number {
    return value !== null && Number.isSafeInteger(value) && value >= minimum && value <= maximum;
}

export function ArtCritiquePointRatesSection() {
    const { message, modal } = App.useApp();
    const config = useEffectiveConfig();
    const models = useMemo(() => config.textModels.filter(value => {
        const selected = decodeChannelModel(value);
        const channel = config.channels.find(item => item.id === selected?.channelId);
        const profile = selected && channelModelProfile(channel, selected.model);
        return profile?.capability === "text" && profile.protocol === "chat-completion";
    }).map(value => ({ value, label: modelOptionLabel(config, value) })), [config]);
    const [revision, setRevision] = useState(0);
    const [items, setItems] = useState<Draft[]>([]);
    const [loading, setLoading] = useState(true);
    const [saving, setSaving] = useState(false);
    const [error, setError] = useState("");
    const [conflict, setConflict] = useState(false);
    const [sequence, setSequence] = useState(0);
    useEffect(() => {
        const controller = new AbortController();
        setLoading(true);
        setError("");
        void getArtCritiquePointRates(controller.signal).then(result => {
            if (controller.signal.aborted) return;
            setRevision(result.revision);
            setItems(result.items.map(toDraft));
            setConflict(false);
        }).catch((reason: unknown) => {
            if (!controller.signal.aborted) setError(reason instanceof Error ? reason.message : "无法读取审美批改积分定价");
        }).finally(() => { if (!controller.signal.aborted) setLoading(false); });
        return () => controller.abort();
    }, [sequence]);
    const update = (index: number, patch: Partial<Draft>) => setItems(rows => rows.map((row, position) => position === index ? { ...row, ...patch } : row));
    const reload = () => modal.confirm({
        title: "重新读取服务器价格？",
        content: "确认后会替换当前草稿。请核对最新价格后主动保存。",
        okText: "替换草稿并重新读取",
        cancelText: "保留草稿",
        onOk: () => setSequence(value => value + 1),
    });
    const save = async () => {
        if (loading || saving || conflict) return;
        const duplicates = new Set<string>();
        for (const item of items) {
            const key = `${item.modelKey}\0${item.stage}`;
            if (!item.modelKey || !item.stage || duplicates.has(key) || !validInteger(item.pointsPerCall, 0, 10_000_000) || item.apiCostYuan === null || !Number.isFinite(item.apiCostYuan) || item.apiCostYuan < 0 || item.apiCostYuan > 1_000_000 || !validInteger(item.maxOutputTokens, 1, 1_000_000) || !validInteger(item.maxRequestBytes, 1, 1 << 20) || !validInteger(item.maxImageBytes, 1, 64 << 20) || !validInteger(item.maxImagePixels, 1, 32768 * 32768)) {
                message.error("请完整填写不同模型和阶段的积分、成本及请求上限");
                return;
            }
            duplicates.add(key);
        }
        setSaving(true);
        try {
            const result = await saveArtCritiquePointRates({ revision, items: items.map(item => ({ modelKey: item.modelKey, stage: item.stage as ArtCritiqueStage, pointsPerCall: item.pointsPerCall!, apiCostMicros: Math.round(item.apiCostYuan! * 1_000_000), maxOutputTokens: item.maxOutputTokens!, maxRequestBytes: item.maxRequestBytes!, maxImageBytes: item.maxImageBytes!, maxImagePixels: item.maxImagePixels! })) });
            setRevision(result.revision);
            setItems(result.items.map(toDraft));
            message.success("审美批改积分定价已保存");
        } catch (reason) {
            if (reason instanceof ApiError && (reason.status === 409 || reason.code === 409)) setConflict(true);
            else message.error(reason instanceof Error ? reason.message : "审美批改积分定价保存失败");
        } finally { setSaving(false); }
    };
    return <section className="space-y-3" aria-label="审美批改积分定价">
        <h2>审美批改积分定价</h2>
        <Alert type="info" showIcon title="每个模型和批改阶段需要单独设置价格；未配置的阶段不能调用。团队多模态发送尚未开放，可先配置价格。" />
        {error ? <Alert type="error" showIcon title={error} action={<Button disabled={loading || saving} onClick={reload}>重新加载</Button>} /> : null}
        {conflict ? <Alert type="warning" showIcon title="定价版本冲突，当前草稿已保留" description="请重新读取服务器价格，核对后主动保存。" action={<Button disabled={loading || saving} onClick={reload}>重新读取服务器价格</Button>} /> : null}
        {items.map((item, index) => {
            const prefix = `第 ${index + 1} 条审美批改定价`;
            return <div key={index} className="grid min-w-0 gap-3 rounded-lg border border-border p-4 md:grid-cols-3">
                <label className="space-y-2 text-sm"><span>视觉模型与渠道</span><Select aria-label={`${prefix}模型`} className="w-full" showSearch optionFilterProp="label" value={item.modelKey || undefined} options={models} disabled={loading || saving} onChange={modelKey => update(index, { modelKey })} /></label>
                <label className="space-y-2 text-sm"><span>批改阶段</span><Select aria-label={`${prefix}阶段`} className="w-full" value={item.stage || undefined} options={stageOptions} disabled={loading || saving} onChange={stage => update(index, { stage })} /></label>
                <label className="space-y-2 text-sm"><span>每次积分</span><InputNumber aria-label={`${prefix}积分`} className="w-full" min={0} max={10_000_000} precision={0} value={item.pointsPerCall} disabled={loading || saving} onChange={pointsPerCall => update(index, { pointsPerCall })} /></label>
                <label className="space-y-2 text-sm"><span>API 成本（元/次）</span><InputNumber aria-label={`${prefix}成本`} className="w-full" min={0} max={1_000_000} precision={6} value={item.apiCostYuan} disabled={loading || saving} onChange={apiCostYuan => update(index, { apiCostYuan })} /></label>
                <label className="space-y-2 text-sm"><span>输出上限（Token）</span><InputNumber aria-label={`${prefix}输出上限`} className="w-full" min={1} max={1_000_000} precision={0} value={item.maxOutputTokens} disabled={loading || saving} onChange={maxOutputTokens => update(index, { maxOutputTokens })} /></label>
                <label className="space-y-2 text-sm"><span>文本及工具请求上限（字节）</span><InputNumber aria-label={`${prefix}请求上限`} className="w-full" min={1} max={1 << 20} precision={0} value={item.maxRequestBytes} disabled={loading || saving} onChange={maxRequestBytes => update(index, { maxRequestBytes })} /></label>
                <label className="space-y-2 text-sm"><span>图片上限（字节）</span><InputNumber aria-label={`${prefix}图片字节上限`} className="w-full" min={1} max={64 << 20} precision={0} value={item.maxImageBytes} disabled={loading || saving} onChange={maxImageBytes => update(index, { maxImageBytes })} /></label>
                <label className="space-y-2 text-sm"><span>图片像素上限</span><InputNumber aria-label={`${prefix}图片像素上限`} className="w-full" min={1} max={32768 * 32768} precision={0} value={item.maxImagePixels} disabled={loading || saving} onChange={maxImagePixels => update(index, { maxImagePixels })} /></label>
                <div className="flex items-end"><Button aria-label={`删除${prefix}`} icon={<Trash2 className="size-4" />} disabled={loading || saving} onClick={() => setItems(rows => rows.filter((_, position) => position !== index))} /></div>
            </div>;
        })}
        {!items.length && !loading && !error ? <p className="text-sm text-muted-foreground">尚未设置审美批改积分定价。</p> : null}
        <div className="flex flex-wrap gap-3"><Button icon={<Plus className="size-4" />} disabled={loading || saving || !!error} onClick={() => setItems(rows => [...rows, { modelKey: "", stage: "", pointsPerCall: null, apiCostYuan: null, maxOutputTokens: null, maxRequestBytes: null, maxImageBytes: null, maxImagePixels: null }])}>添加审美批改定价</Button><Button aria-label="保存审美批改定价" loading={saving} disabled={loading || saving || !!error || conflict} onClick={() => void save()}>保存审美批改定价</Button></div>
    </section>;
}
