import { Alert, App, Button, InputNumber, Select } from "antd";
import { Plus, Trash2 } from "lucide-react";
import { useEffect, useState } from "react";

import { getUpscaleCapabilities, type UpscaleCapabilities, type UpscaleMode } from "@/services/api/media-upscale";
import { ApiError } from "@/services/api/request";
import { getUpscalePointRates, saveUpscalePointRates, type UpscalePointRate } from "@/services/api/upscale-point-rates";

type Draft = Omit<UpscalePointRate, "scale" | "maxSourcePixels" | "pointsPerUnit" | "apiCostMicros"> & {
    scale: number | null;
    maxSourcePixels: number | null;
    pointsPerUnit: number | null;
    apiCostYuan: number | null;
};

function draft(item: UpscalePointRate): Draft {
    return { mediaType: item.mediaType, mode: item.mode, model: item.model, scale: item.scale, outputFormat: item.outputFormat, maxSourcePixels: item.maxSourcePixels, pointsPerUnit: item.pointsPerUnit, apiCostYuan: item.apiCostMicros / 1_000_000 };
}

const modeName: Partial<Record<UpscaleMode, string>> = { precision: "保真增强", generative: "细节重建" };

export function UpscalePointRatesSection() {
    const { message, modal } = App.useApp();
    const [capabilities, setCapabilities] = useState<UpscaleCapabilities>();
    const [revision, setRevision] = useState(0);
    const [items, setItems] = useState<Draft[]>([]);
    const [loading, setLoading] = useState(true);
    const [saving, setSaving] = useState(false);
    const [error, setError] = useState("");
    const [conflict, setConflict] = useState(false);
    const [sequence, setSequence] = useState(0);

    useEffect(() => {
        let active = true;
        void getUpscaleCapabilities().then(value => { if (active) setCapabilities(value); }).catch(() => { if (active) setCapabilities(undefined); });
        return () => { active = false; };
    }, []);
    useEffect(() => {
        const controller = new AbortController();
        setLoading(true);
        setError("");
        void getUpscalePointRates(controller.signal).then(value => {
            if (controller.signal.aborted) return;
            setRevision(value.revision);
            setItems(value.items.map(draft));
            setConflict(false);
        }).catch((reason: unknown) => {
            if (!controller.signal.aborted) setError(reason instanceof Error ? reason.message : "无法读取超分积分定价");
        }).finally(() => { if (!controller.signal.aborted) setLoading(false); });
        return () => controller.abort();
    }, [sequence]);

    const update = (index: number, patch: Partial<Draft>) => setItems(rows => rows.map((row, position) => position === index ? { ...row, ...patch } : row));
    const chooseMode = (mediaType: "image" | "video", mode?: UpscaleMode) => {
        const selected = capabilities?.modes.find(item => item.mediaType === mediaType && item.mode === mode) || capabilities?.modes.find(item => item.mediaType === mediaType);
        return { mediaType, mode: selected?.mode || "precision" as UpscaleMode, model: selected?.models[0] || "", scale: selected?.fixedScale || selected?.scales[0] || null, outputFormat: selected?.outputFormats[0] || "" };
    };
    const reload = () => modal.confirm({
        title: "重新读取服务器价格？",
        content: "确认后会替换当前草稿。请核对最新价格后主动保存。",
        okText: "替换草稿并重新读取",
        cancelText: "保留草稿",
        onOk: () => setSequence(value => value + 1),
    });
    const save = async () => {
        if (loading || saving || conflict) return;
        if (items.some(item => !item.model || !item.outputFormat || item.scale === null || item.maxSourcePixels === null || item.pointsPerUnit === null || item.apiCostYuan === null)) {
            message.error("请完整填写超分参数、像素上限、积分和 API 成本");
            return;
        }
        setSaving(true);
        try {
            const result = await saveUpscalePointRates({ revision, items: items.map(item => ({ mediaType: item.mediaType, mode: item.mode, model: item.model, scale: item.scale!, outputFormat: item.outputFormat, maxSourcePixels: item.maxSourcePixels!, pointsPerUnit: item.pointsPerUnit!, apiCostMicros: Math.round(item.apiCostYuan! * 1_000_000) })) });
            setRevision(result.revision);
            setItems(result.items.map(draft));
            message.success("超分积分定价已保存");
        } catch (reason) {
            if (reason instanceof ApiError && (reason.status === 409 || reason.code === 409)) setConflict(true);
            else message.error(reason instanceof Error ? reason.message : "超分积分定价保存失败");
        } finally { setSaving(false); }
    };
    return <section className="space-y-3" aria-label="超分积分定价">
        <h2>超分积分定价</h2>
        <Alert type="info" showIcon title="按超分模型、倍率、输出格式和源像素上限配置积分；视频按秒计价，未配置的组合不能生成。" />
        {error ? <Alert type="error" showIcon title={error} action={<Button disabled={loading || saving} onClick={reload}>重新加载</Button>} /> : null}
        {conflict ? <Alert type="warning" showIcon title="定价版本冲突，当前草稿已保留" description="请重新读取服务器价格，核对后主动保存。" action={<Button disabled={loading || saving} onClick={reload}>重新读取服务器价格</Button>} /> : null}
        {items.map((item, index) => {
            const selected = capabilities?.modes.find(mode => mode.mediaType === item.mediaType && mode.mode === item.mode);
            const prefix = `第 ${index + 1} 条超分定价`;
            return <div key={index} className="grid min-w-0 gap-3 rounded-lg border border-border p-4 md:grid-cols-3">
                <label className="space-y-2 text-sm"><span>素材类型</span><Select aria-label={`${prefix}素材类型`} className="w-full" value={item.mediaType} disabled={loading || saving || !capabilities} options={[{ value: "image", label: "图片" }, { value: "video", label: "视频" }]} onChange={(value: "image" | "video") => update(index, chooseMode(value))} /></label>
                <label className="space-y-2 text-sm"><span>超分模式</span><Select aria-label={`${prefix}模式`} className="w-full" value={item.mode} disabled={loading || saving || !capabilities} options={capabilities?.modes.filter(value => value.mediaType === item.mediaType).map(value => ({ value: value.mode, label: modeName[value.mode] || value.mode }))} onChange={(value: UpscaleMode) => update(index, chooseMode(item.mediaType, value))} /></label>
                <label className="space-y-2 text-sm"><span>超分模型</span><Select aria-label={`${prefix}模型`} className="w-full" value={item.model || undefined} disabled={loading || saving || !selected} options={selected?.models.map(value => ({ value, label: value }))} onChange={model => update(index, { model })} /></label>
                <label className="space-y-2 text-sm"><span>倍率</span><Select aria-label={`${prefix}倍率`} className="w-full" value={item.scale ?? undefined} disabled={loading || saving || !selected} options={selected?.scales.map(value => ({ value, label: `${value} 倍` }))} onChange={scale => update(index, { scale })} /></label>
                <label className="space-y-2 text-sm"><span>输出格式</span><Select aria-label={`${prefix}输出格式`} className="w-full" value={item.outputFormat || undefined} disabled={loading || saving || !selected} options={selected?.outputFormats.map(value => ({ value, label: value.toUpperCase() }))} onChange={outputFormat => update(index, { outputFormat })} /></label>
                <label className="space-y-2 text-sm"><span>源像素上限</span><InputNumber aria-label={`${prefix}源像素上限`} className="w-full" min={1} max={1_073_741_824} precision={0} value={item.maxSourcePixels} disabled={loading || saving} onChange={maxSourcePixels => update(index, { maxSourcePixels })} /></label>
                <label className="space-y-2 text-sm"><span>{item.mediaType === "image" ? "每张积分" : "每秒积分"}</span><InputNumber aria-label={`${prefix}积分`} className="w-full" min={0} max={10_000_000} precision={0} value={item.pointsPerUnit} disabled={loading || saving} onChange={pointsPerUnit => update(index, { pointsPerUnit })} /></label>
                <label className="space-y-2 text-sm"><span>{item.mediaType === "image" ? "API 成本（元/张）" : "API 成本（元/秒）"}</span><InputNumber aria-label={`${prefix}API 成本`} className="w-full" min={0} max={1_000_000} precision={6} value={item.apiCostYuan} disabled={loading || saving} onChange={apiCostYuan => update(index, { apiCostYuan })} /></label>
                <div className="flex items-end"><Button aria-label={`删除${prefix}`} icon={<Trash2 className="size-4" />} disabled={loading || saving} onClick={() => setItems(rows => rows.filter((_, position) => position !== index))} /></div>
            </div>;
        })}
        {!items.length && !loading && !error ? <p className="text-sm text-muted-foreground">尚未设置超分积分定价。</p> : null}
        <div className="flex flex-wrap gap-3"><Button icon={<Plus className="size-4" />} disabled={loading || saving || !!error || !capabilities} onClick={() => setItems(rows => [...rows, { ...chooseMode("image"), maxSourcePixels: null, pointsPerUnit: null, apiCostYuan: null }])}>添加超分定价</Button><Button aria-label="保存超分定价" loading={saving} disabled={loading || saving || !!error || conflict} onClick={() => void save()}>保存超分定价</Button></div>
    </section>;
}
