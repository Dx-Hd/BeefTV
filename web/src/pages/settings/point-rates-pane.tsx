import { Alert, App, Button, Checkbox, Input, InputNumber, Select } from "antd";
import { Plus, Trash2 } from "lucide-react";
import { useCallback, useEffect, useMemo, useState } from "react";

import { PageHeader } from "@/components/layout/workspace-page";
import { ArtCritiquePointRatesSection } from "./art-critique-point-rates-section";
import { TranscriptionPointRatesSection } from "./transcription-point-rates";
import { UpscalePointRatesSection } from "./upscale-point-rates-section";
import { getAudioPointRates, getImagePointRates, getPointRates, getTextPointRates, saveAudioPointRates, saveImagePointRates, savePointRates, saveTextPointRates, type AudioPointRate, type ImagePointRate, type PointRate, type PointRates, type TextPointRate } from "@/services/api/point-rates";
import { ApiError } from "@/services/api/request";
import { channelModelProfile, decodeChannelModel, modelOptionLabel, useEffectiveConfig } from "@/stores/use-config-store";
import "./point-rates-pane.css";

function usePointRateConflict(busy: boolean) {
    const { modal } = App.useApp();
    const [loadSequence, setLoadSequence] = useState(0);
    const [notice, setNotice] = useState<"conflict" | "reloaded">();
    const loaded = useCallback(() => setNotice(current => current ? "reloaded" : undefined), []);
    const saved = () => setNotice(undefined);
    const handleSaveError = (reason: unknown) => {
        if (!(reason instanceof ApiError) || (reason.code !== 409 && reason.status !== 409)) return false;
        setNotice("conflict");
        return true;
    };
    const reload = () => modal.confirm({
        title: "重新读取服务器价格？",
        content: "确认后会用服务器最新价格替换当前草稿，未保存的修改将丢失。取消会保留草稿；读取后请核对并主动保存，不会自动提交。",
        okText: "替换草稿并重新读取",
        cancelText: "保留草稿",
        okButtonProps: { danger: true },
        onOk: () => setLoadSequence(value => value + 1),
    });
    return {
        loadSequence, loaded, saved, handleSaveError, reload,
        conflict: notice === "conflict",
        notice: notice === "conflict" ? <Alert type="warning" showIcon title="定价版本冲突，当前草稿已保留" description="服务器价格已变化。请重新读取并核对最新价格后再主动保存。" action={<Button disabled={busy} onClick={reload}>重新读取服务器价格</Button>} />
            : notice === "reloaded" ? <Alert type="info" showIcon title="已读取服务器最新价格，请核对后主动保存" /> : null,
    };
}

type VideoReferenceDraft = { frameRoles: string; operation: string; referenceImages: number | null; referenceVideos: number | null; referenceAudios: number | null; generateAudio: boolean; pointsPerSecond: number | null; apiCostYuan: number | null };

const videoFrameRoleOptions = [
    { value: "", label: "普通参考" },
    { value: "first", label: "首帧" },
    { value: "last", label: "尾帧" },
    { value: "middle", label: "中间帧" },
    { value: "first,last", label: "首帧与尾帧" },
    { value: "first,middle", label: "首帧与中间帧" },
    { value: "last,middle", label: "尾帧与中间帧" },
    { value: "first,last,middle", label: "首帧、尾帧与中间帧" },
];

type RateDraft = {
    modelKey: string;
    resolution: string;
    pointsPerSecond: number | null;
    apiCostYuan: number | null;
    allowPortrait: boolean;
    allowGenerateAudio: boolean;
    allowImageReferences: boolean;
    allowVideoReferences: boolean;
    allowAudioReferences: boolean;
    referenceRates: VideoReferenceDraft[];
};

function toDraft(rate: PointRate): RateDraft {
    return { modelKey: rate.modelKey, resolution: rate.resolution, pointsPerSecond: rate.pointsPerSecond, apiCostYuan: rate.apiCostMicros / 1000000, allowPortrait: rate.allowPortrait === true, allowGenerateAudio: rate.allowGenerateAudio === true, allowImageReferences: rate.allowImageReferences === true, allowVideoReferences: rate.allowVideoReferences === true, allowAudioReferences: rate.allowAudioReferences === true, referenceRates: (rate.referenceRates || []).map(reference => ({ frameRoles: reference.frameRoles || "", operation: reference.operation || "", referenceImages: reference.referenceImages, referenceVideos: reference.referenceVideos, referenceAudios: reference.referenceAudios, generateAudio: reference.generateAudio, pointsPerSecond: reference.pointsPerSecond, apiCostYuan: reference.apiCostMicros / 1000000 })) };
}

export function PointRatesPane() {
    const { message } = App.useApp();
    const config = useEffectiveConfig();
    const [revision, setRevision] = useState(0);
    const [referencePricingVersion, setReferencePricingVersion] = useState(0);
    const [items, setItems] = useState<RateDraft[]>([]);
    const [referenceModel, setReferenceModel] = useState<string>();
    const [loading, setLoading] = useState(true);
    const [saving, setSaving] = useState(false);
    const [error, setError] = useState("");
    const { loadSequence, loaded, saved, handleSaveError, reload, conflict, notice } = usePointRateConflict(loading || saving);
    const models = useMemo(() => config.videoModels.map((value) => ({ value, label: modelOptionLabel(config, value) })), [config]);

    useEffect(() => {
        const controller = new AbortController();
        setLoading(true);
        setError("");
        void getPointRates(controller.signal).then((data) => {
            if (controller.signal.aborted) return;
            setRevision(data.revision);
            setReferencePricingVersion(data.referencePricingVersion || 0);
            setItems(data.items.map(toDraft));
            loaded();
        }).catch((reason: unknown) => {
            if (!controller.signal.aborted) setError(reason instanceof Error ? reason.message : "无法读取积分定价");
        }).finally(() => {
            if (!controller.signal.aborted) setLoading(false);
        });
        return () => controller.abort();
    }, [loadSequence, loaded]);

    const update = (index: number, patch: Partial<RateDraft>) => setItems((rows) => rows.map((row, position) => position === index ? { ...row, ...patch } : row));
    const updateReference = (index: number, referenceIndex: number, patch: Partial<VideoReferenceDraft>) => setItems(rows => rows.map((row, position) => position === index ? { ...row, referenceRates: row.referenceRates.map((reference, refPosition) => refPosition === referenceIndex ? { ...reference, ...patch } : reference) } : row));
    const addReference = () => {
        if (!referenceModel) {
            message.warning("请先选择要应用参考方案的视频模型");
            return;
        }
        if (items.some((item) => item.modelKey === referenceModel && ["480", "480p", "720", "720p"].includes(item.resolution.toLowerCase().trim()))) {
            message.warning("该模型已有 480P 或 720P 定价，请直接编辑已有项目");
            return;
        }
        setItems((rows) => [...rows,
            { modelKey: referenceModel, resolution: "480p", pointsPerSecond: 13, apiCostYuan: 0.25, allowPortrait: false, allowGenerateAudio: false, allowImageReferences: false, allowVideoReferences: false, allowAudioReferences: false, referenceRates: [] },
            { modelKey: referenceModel, resolution: "720p", pointsPerSecond: 27, apiCostYuan: 0.55, allowPortrait: false, allowGenerateAudio: false, allowImageReferences: false, allowVideoReferences: false, allowAudioReferences: false, referenceRates: [] },
        ]);
    };
    const save = async () => {
        if (loading || saving || conflict) return;
        if (items.some((item) => !item.modelKey || !item.resolution.trim() || item.resolution.trim().length > 40 || item.pointsPerSecond === null || item.apiCostYuan === null || item.referenceRates.some(reference => reference.referenceImages === null || reference.referenceVideos === null || reference.referenceAudios === null || reference.pointsPerSecond === null || reference.apiCostYuan === null))) {
            message.error("请完整填写模型、清晰度、参考组合数量、每秒积分和 API 成本");
            return;
        }
        if (items.some(item => item.referenceRates.some(reference => reference.frameRoles && ((reference.referenceImages ?? 0) < reference.frameRoles.split(",").length || !reference.operation)))) {
            message.error("关键帧组合的参考图数量不能少于关键帧数量，并请选择视频操作");
            return;
        }
        const payload: PointRates = {
            revision,
            items: items.map((item) => ({
                modelKey: item.modelKey,
                resolution: item.resolution.trim(),
                pointsPerSecond: item.pointsPerSecond!,
                apiCostMicros: Math.round(item.apiCostYuan! * 1000000),
                allowPortrait: item.allowPortrait,
                allowGenerateAudio: item.allowGenerateAudio,
                allowImageReferences: item.allowImageReferences,
                allowVideoReferences: item.allowVideoReferences,
                allowAudioReferences: item.allowAudioReferences,
                referenceRates: item.referenceRates.length ? item.referenceRates.map(reference => ({ frameRoles: reference.frameRoles || undefined, operation: reference.operation || undefined, referenceImages: reference.referenceImages!, referenceVideos: reference.referenceVideos!, referenceAudios: reference.referenceAudios!, generateAudio: reference.generateAudio, pointsPerSecond: reference.pointsPerSecond!, apiCostMicros: Math.round(reference.apiCostYuan! * 1000000) })) : undefined,
            })),
        };
        setSaving(true);
        try {
            const result = await savePointRates(payload);
            setRevision(result.revision);
            setReferencePricingVersion(result.referencePricingVersion || 0);
            setItems(result.items.map(toDraft));
            saved();
            message.success("积分定价已保存");
        } catch (reason) {
            if (handleSaveError(reason)) return;
            message.error(reason instanceof Error ? reason.message : "积分定价保存失败");
        } finally {
            setSaving(false);
        }
    };

    return <div className="settings-pane point-rates-pane">
        <PageHeader title="积分定价" />
        <div className="settings-section space-y-4">
            <Alert type="info" showIcon title="团队图片、视频和配音按已配置定价预留积分；个人画布显示积分预估。" />
            {error ? <Alert type="error" showIcon title={error} action={<Button disabled={loading || saving} onClick={reload}>重新加载</Button>} /> : null}
            {notice}
            <div className="flex flex-wrap items-end gap-3">
                <label className="flex-1 basis-56 space-y-2 text-sm">
                    <span>选择视频模型</span>
                    <Select aria-label="选择视频模型" className="w-full" showSearch optionFilterProp="label" value={referenceModel} options={models} placeholder="选择要配置的模型" disabled={loading || saving || !!error} onChange={setReferenceModel} />
                </label>
                <Button onClick={addReference} disabled={loading || saving || !!error}>添加 480P / 720P 参考方案</Button>
                <Button icon={<Plus className="size-4" />} disabled={loading || saving || !!error} onClick={() => setItems((rows) => [...rows, { modelKey: referenceModel || "", resolution: "", pointsPerSecond: null, apiCostYuan: null, allowPortrait: false, allowGenerateAudio: false, allowImageReferences: false, allowVideoReferences: false, allowAudioReferences: false, referenceRates: [] }])}>添加定价</Button>
            </div>
            <div className="space-y-3" aria-label="视频积分定价列表">
                {items.map((item, index) => <div key={index} className="grid min-w-0 gap-3 rounded-lg border border-border p-4 md:grid-cols-[minmax(0,2fr)_minmax(90px,1fr)_minmax(110px,1fr)_minmax(130px,1fr)_auto] md:items-end">
                    <label className="min-w-0 space-y-2 text-sm"><span>模型与渠道</span><Select aria-label={`第 ${index + 1} 条模型与渠道`} className="w-full" showSearch optionFilterProp="label" value={item.modelKey || undefined} options={models} placeholder="选择模型" disabled={loading || saving} onChange={(modelKey) => update(index, { modelKey })} /></label>
                    <label className="min-w-0 space-y-2 text-sm"><span>清晰度</span><Input aria-label={`第 ${index + 1} 条清晰度`} value={item.resolution} placeholder="如 720p" disabled={loading || saving} onChange={(event) => update(index, { resolution: event.target.value })} /></label>
                    <label className="min-w-0 space-y-2 text-sm"><span>每秒积分</span><InputNumber aria-label={`第 ${index + 1} 条每秒积分`} className="w-full" min={0} max={10000000} precision={0} value={item.pointsPerSecond} disabled={loading || saving} onChange={(value) => update(index, { pointsPerSecond: value })} /></label>
                    <label className="min-w-0 space-y-2 text-sm"><span>API 成本（元/秒）</span><InputNumber aria-label={`第 ${index + 1} 条 API 成本`} className="w-full" min={0} max={1000000} precision={6} value={item.apiCostYuan} disabled={loading || saving} onChange={(value) => update(index, { apiCostYuan: value })} /></label>
                    <Button aria-label={`删除第 ${index + 1} 条定价`} icon={<Trash2 className="size-4" />} disabled={loading || saving} onClick={() => setItems((rows) => rows.filter((_, position) => position !== index))} />
                    <div className="md:col-span-full flex flex-wrap gap-4">
                        <Checkbox checked={item.allowPortrait} disabled={loading || saving} onChange={event => update(index, { allowPortrait: event.target.checked })}>9:16 竖屏视频使用相同积分及 API 成本</Checkbox>
                        <Checkbox checked={item.allowGenerateAudio} disabled={loading || saving} onChange={event => update(index, { allowGenerateAudio: event.target.checked })}>无参考素材的有声视频使用相同积分及 API 成本（含已启用比例）</Checkbox>
                        <Checkbox checked={item.allowImageReferences} disabled={loading || saving} onChange={event => update(index, { allowImageReferences: event.target.checked })}>参考图视频使用相同积分及 API 成本</Checkbox>
                        <Checkbox checked={item.allowVideoReferences} disabled={loading || saving} onChange={event => update(index, { allowVideoReferences: event.target.checked })}>参考视频使用相同积分及 API 成本</Checkbox>
                        <Checkbox checked={item.allowAudioReferences} disabled={loading || saving} onChange={event => update(index, { allowAudioReferences: event.target.checked })}>参考音频使用相同积分及 API 成本</Checkbox>
                    </div>
                    {referencePricingVersion ? <div className="md:col-span-full space-y-3">
                        <p className="text-sm text-muted-foreground">有声参考视频和关键帧组合按素材数量单独定价。同一图片用于多个关键帧时，每个关键帧各计一次。</p>
                        {item.referenceRates.map((reference, referenceIndex) => {
                            const prefix = `第 ${index + 1} 条视频定价的第 ${referenceIndex + 1} 项`;
                            const change = (patch: Partial<VideoReferenceDraft>) => updateReference(index, referenceIndex, patch);
                            return <div key={referenceIndex} className="grid min-w-0 gap-3 md:grid-cols-3 md:items-end">
                                <label className="min-w-0 space-y-2 text-sm"><span>关键帧组合</span><Select aria-label={`${prefix}关键帧组合`} className="w-full" value={reference.frameRoles} options={videoFrameRoleOptions} disabled={loading || saving} onChange={(frameRoles: string) => change({ frameRoles, operation: frameRoles ? reference.operation || "image_to_video" : reference.operation === "reference_to_video" ? reference.operation : "" })} /></label>
                                <label className="min-w-0 space-y-2 text-sm"><span>视频操作</span><Select aria-label={`${prefix}视频操作`} className="w-full" value={reference.operation} options={reference.frameRoles ? [{ value: "image_to_video", label: "图片生成视频" }, { value: "reference_to_video", label: "参考生成视频" }] : [{ value: "", label: "通用参考" }, { value: "reference_to_video", label: "参考生成视频" }]} disabled={loading || saving} onChange={(operation: string) => change({ operation })} /></label>
                                {([['referenceImages', '参考图数量'], ['referenceVideos', '参考视频数量'], ['referenceAudios', '参考音频数量']] as const).map(([key, label]) => <label key={key} className="min-w-0 space-y-2 text-sm"><span>{label}</span><InputNumber aria-label={`${prefix}${label}`} className="w-full" min={0} max={16} precision={0} value={reference[key]} disabled={loading || saving} onChange={value => change({ [key]: value })} /></label>)}
                                <label className="min-w-0 space-y-2 text-sm"><span>组合每秒积分</span><InputNumber aria-label={`${prefix}组合每秒积分`} className="w-full" min={0} max={10000000} precision={0} value={reference.pointsPerSecond} disabled={loading || saving} onChange={value => change({ pointsPerSecond: value })} /></label>
                                <label className="min-w-0 space-y-2 text-sm"><span>组合 API 成本（元/秒）</span><InputNumber aria-label={`${prefix}组合 API 成本`} className="w-full" min={0} max={1000000} precision={6} value={reference.apiCostYuan} disabled={loading || saving} onChange={value => change({ apiCostYuan: value })} /></label>
                                <div className="flex flex-wrap items-center gap-3"><Checkbox aria-label={`${prefix}生成声音`} checked={reference.generateAudio} disabled={loading || saving} onChange={event => change({ generateAudio: event.target.checked })}>生成声音</Checkbox><Button aria-label={`${prefix}删除参考组合定价`} icon={<Trash2 className="size-4" />} disabled={loading || saving} onClick={() => update(index, { referenceRates: item.referenceRates.filter((_, position) => position !== referenceIndex) })} /></div>
                            </div>;
                        })}
                        <Button disabled={loading || saving || item.referenceRates.length >= 128} onClick={() => update(index, { referenceRates: [...item.referenceRates, { frameRoles: "", operation: "", referenceImages: 1, referenceVideos: 0, referenceAudios: 0, generateAudio: true, pointsPerSecond: null, apiCostYuan: null }] })}>添加视频参考组合定价</Button>
                    </div> : null}
                </div>)}
                {!items.length && !loading && !error ? <p className="text-sm text-muted-foreground">尚未设置积分定价。</p> : null}
            </div>
            <Button type="primary" aria-label="保存定价" aria-busy={saving} loading={saving} disabled={loading || saving || !!error || conflict} onClick={() => void save()}>保存定价</Button>
            <ImagePointRatesSection />
            <AudioPointRatesSection />
            <TextPointRatesSection />
            <UpscalePointRatesSection />
            <TranscriptionPointRatesSection />
            <ArtCritiquePointRatesSection />
        </div>
    </div>;
}

type ImageReferenceDraft = { referenceImages: number | null; pointsPerImage: number | null; apiCostYuan: number | null };
type ImageAdvancedDraft = ImageReferenceDraft & { hasMask: boolean; transparentBackground: boolean };
type ImageRateDraft = Omit<ImagePointRate, "pointsPerImage" | "apiCostMicros" | "referenceRates" | "advancedRates"> & { pointsPerImage: number | null; apiCostYuan: number | null; referenceRates: ImageReferenceDraft[]; advancedRates: ImageAdvancedDraft[] };

function toImageRateDraft(item: ImagePointRate): ImageRateDraft {
    return { modelKey: item.modelKey, size: item.size, quality: item.quality, pointsPerImage: item.pointsPerImage, apiCostYuan: item.apiCostMicros / 1000000, allowReferenceImage: item.allowReferenceImage === true, referenceRates: (item.referenceRates || []).map(reference => ({ referenceImages: reference.referenceImages, pointsPerImage: reference.pointsPerImage, apiCostYuan: reference.apiCostMicros / 1000000 })), advancedRates: (item.advancedRates || []).map(variant => ({ referenceImages: variant.referenceImages, hasMask: variant.hasMask, transparentBackground: variant.transparentBackground, pointsPerImage: variant.pointsPerImage, apiCostYuan: variant.apiCostMicros / 1000000 })) };
}

function ImagePointRatesSection() {
    const { message } = App.useApp();
    const config = useEffectiveConfig();
    const models = useMemo(() => config.imageModels.map(value => ({ value, label: modelOptionLabel(config, value) })), [config]);
    const [revision, setRevision] = useState(0);
    const [items, setItems] = useState<ImageRateDraft[]>([]);
    const [referencePricingVersion, setReferencePricingVersion] = useState(0);
    const [advancedPricingVersion, setAdvancedPricingVersion] = useState(0);
    const [loading, setLoading] = useState(true);
    const [saving, setSaving] = useState(false);
    const [error, setError] = useState("");
    const { loadSequence, loaded, saved, handleSaveError, reload, conflict, notice } = usePointRateConflict(loading || saving);
    useEffect(() => {
        const controller = new AbortController();
        setLoading(true); setError("");
        void getImagePointRates(controller.signal).then(data => {
            if (controller.signal.aborted) return;
            setRevision(data.revision);
            setItems(data.items.map(toImageRateDraft));
            loaded();
            setReferencePricingVersion(data.referencePricingVersion || 0);
            setAdvancedPricingVersion(data.advancedPricingVersion || 0);
        }).catch((reason: unknown) => { if (!controller.signal.aborted) setError(reason instanceof Error ? reason.message : "无法读取图片积分定价"); })
            .finally(() => { if (!controller.signal.aborted) setLoading(false); });
        return () => controller.abort();
    }, [loadSequence, loaded]);
    const update = (index: number, patch: Partial<ImageRateDraft>) => setItems(rows => rows.map((row, position) => position === index ? { ...row, ...patch } : row));
    const updateReference = (index: number, referenceIndex: number, patch: Partial<ImageReferenceDraft>) => setItems(rows => rows.map((row, position) => position === index ? { ...row, referenceRates: row.referenceRates.map((reference, referencePosition) => referencePosition === referenceIndex ? { ...reference, ...patch } : reference) } : row));
    const updateAdvanced = (index: number, variantIndex: number, patch: Partial<ImageAdvancedDraft>) => setItems(rows => rows.map((row, position) => position === index ? { ...row, advancedRates: row.advancedRates.map((variant, varPosition) => varPosition === variantIndex ? { ...variant, ...patch } : variant) } : row));
    const save = async () => {
        if (loading || saving || conflict) return;
        if (items.some(item => !item.modelKey || !item.size.trim() || !item.quality.trim() || item.pointsPerImage === null || item.apiCostYuan === null || [...item.referenceRates, ...item.advancedRates].some(reference => reference.referenceImages === null || reference.pointsPerImage === null || reference.apiCostYuan === null))) {
            message.error("请完整填写图片模型、尺寸、质量、积分和 API 成本");
            return;
        }
        setSaving(true);
        try {
            const result = await saveImagePointRates({ revision, items: items.map(item => ({
                modelKey: item.modelKey, size: item.size.trim(), quality: item.quality.trim(), pointsPerImage: item.pointsPerImage!, apiCostMicros: Math.round(item.apiCostYuan! * 1000000), allowReferenceImage: item.allowReferenceImage === true,
                referenceRates: item.referenceRates.map(reference => ({ referenceImages: reference.referenceImages!, pointsPerImage: reference.pointsPerImage!, apiCostMicros: Math.round(reference.apiCostYuan! * 1000000) })),
                advancedRates: item.advancedRates.length ? item.advancedRates.map(variant => ({ referenceImages: variant.referenceImages!, hasMask: variant.hasMask, transparentBackground: variant.transparentBackground, pointsPerImage: variant.pointsPerImage!, apiCostMicros: Math.round(variant.apiCostYuan! * 1000000) })) : undefined,
            })) });
            setRevision(result.revision);
            setItems(result.items.map(toImageRateDraft));
            setReferencePricingVersion(result.referencePricingVersion || 0);
            setAdvancedPricingVersion(result.advancedPricingVersion || 0);
            saved();
            message.success("图片积分定价已保存");
        } catch (reason) {
            if (handleSaveError(reason)) return;
            message.error(reason instanceof Error ? reason.message : "图片积分定价保存失败");
        } finally { setSaving(false); }
    };
    return <section className="space-y-3" aria-label="图片积分定价">
        <h2>图片积分定价</h2>
        <Alert type="info" showIcon title="按模型、尺寸和质量设置每张积分及 API 成本；单张参考图可确认相同定价，多参考图按数量单独设置。" />
        {!loading && !referencePricingVersion ? <Alert type="info" showIcon title="多参考图定价需要更新后端后配置。" /> : null}
        {error ? <Alert type="error" showIcon title={error} action={<Button disabled={loading || saving} onClick={reload}>重新加载</Button>} /> : null}
        {notice}
        {items.map((item, index) => <div key={index} className="grid min-w-0 gap-3 rounded-lg border border-border p-4 md:grid-cols-[minmax(0,2fr)_repeat(4,minmax(100px,1fr))_auto] md:items-end">
            <label className="min-w-0 space-y-2 text-sm"><span>图片模型与渠道</span><Select aria-label={`第 ${index + 1} 条图片模型`} className="w-full" showSearch optionFilterProp="label" value={item.modelKey || undefined} options={models} placeholder="选择模型" disabled={loading || saving} onChange={modelKey => update(index, { modelKey })} /></label>
            <label className="min-w-0 space-y-2 text-sm"><span>尺寸</span><Input aria-label={`第 ${index + 1} 条图片尺寸`} value={item.size} placeholder="1024x1024" disabled={loading || saving} onChange={event => update(index, { size: event.target.value })} /></label>
            <label className="min-w-0 space-y-2 text-sm"><span>质量</span><Input aria-label={`第 ${index + 1} 条图片质量`} value={item.quality} placeholder="standard" disabled={loading || saving} onChange={event => update(index, { quality: event.target.value })} /></label>
            <label className="min-w-0 space-y-2 text-sm"><span>每张积分</span><InputNumber aria-label={`第 ${index + 1} 条每张积分`} className="w-full" min={0} max={10000000} precision={0} value={item.pointsPerImage} disabled={loading || saving} onChange={pointsPerImage => update(index, { pointsPerImage })} /></label>
            <label className="min-w-0 space-y-2 text-sm"><span>API 成本（元/张）</span><InputNumber aria-label={`第 ${index + 1} 条图片 API 成本`} className="w-full" min={0} max={1000000} precision={6} value={item.apiCostYuan} disabled={loading || saving} onChange={apiCostYuan => update(index, { apiCostYuan })} /></label>
            <Button aria-label={`删除第 ${index + 1} 条图片定价`} icon={<Trash2 className="size-4" />} disabled={loading || saving} onClick={() => setItems(rows => rows.filter((_, position) => position !== index))} />
            <Checkbox className="md:col-span-full" checked={item.allowReferenceImage === true} disabled={loading || saving} onChange={event => update(index, { allowReferenceImage: event.target.checked })}>单张参考图生图使用相同积分及 API 成本</Checkbox>
            {referencePricingVersion ? <div className="md:col-span-full space-y-3">
                {item.referenceRates.map((reference, referenceIndex) => <div key={referenceIndex} className="grid min-w-0 gap-3 md:grid-cols-[repeat(3,minmax(100px,1fr))_auto] md:items-end">
                    <label className="min-w-0 space-y-2 text-sm"><span>参考图数量</span><InputNumber aria-label={`第 ${index + 1} 条图片定价的第 ${referenceIndex + 1} 项参考图数量`} className="w-full" min={2} max={16} precision={0} value={reference.referenceImages} disabled={loading || saving} onChange={referenceImages => updateReference(index, referenceIndex, { referenceImages })} /></label>
                    <label className="min-w-0 space-y-2 text-sm"><span>每张输出积分</span><InputNumber aria-label={`第 ${index + 1} 条图片定价的第 ${referenceIndex + 1} 项多参考图积分`} className="w-full" min={0} max={10000000} precision={0} value={reference.pointsPerImage} disabled={loading || saving} onChange={pointsPerImage => updateReference(index, referenceIndex, { pointsPerImage })} /></label>
                    <label className="min-w-0 space-y-2 text-sm"><span>API 成本（元/张输出）</span><InputNumber aria-label={`第 ${index + 1} 条图片定价的第 ${referenceIndex + 1} 项多参考图 API 成本`} className="w-full" min={0} max={1000000} precision={6} value={reference.apiCostYuan} disabled={loading || saving} onChange={apiCostYuan => updateReference(index, referenceIndex, { apiCostYuan })} /></label>
                    <Button aria-label={`删除第 ${index + 1} 条图片定价的第 ${referenceIndex + 1} 项多参考图定价`} icon={<Trash2 className="size-4" />} disabled={loading || saving} onClick={() => update(index, { referenceRates: item.referenceRates.filter((_, position) => position !== referenceIndex) })} />
                </div>)}
                <Button disabled={loading || saving || item.referenceRates.length >= 15} onClick={() => { const referenceImages = Array.from({ length: 15 }, (_, position) => position + 2).find(count => !item.referenceRates.some(reference => reference.referenceImages === count)); if (referenceImages !== undefined) update(index, { referenceRates: [...item.referenceRates, { referenceImages, pointsPerImage: null, apiCostYuan: null }] }); }}>添加多参考图定价</Button>
            </div> : null}
            {advancedPricingVersion ? <div className="md:col-span-full space-y-3">
                <p className="text-sm text-muted-foreground">蒙版、透明背景及参考图数量按组合单独定价；蒙版不计入源图片数量。</p>
                {item.advancedRates.map((variant, variantIndex) => {
                    const prefix = `第 ${index + 1} 条图片定价的第 ${variantIndex + 1} 项高级参数`;
                    const change = (patch: Partial<ImageAdvancedDraft>) => updateAdvanced(index, variantIndex, patch);
                    return <div key={variantIndex} className="grid min-w-0 gap-3 md:grid-cols-3 md:items-end">
                        <label className="min-w-0 space-y-2 text-sm"><span>源图片数量</span><InputNumber aria-label={`${prefix}源图片数量`} className="w-full" min={variant.hasMask ? 1 : 0} max={16} precision={0} value={variant.referenceImages} disabled={loading || saving} onChange={referenceImages => change({ referenceImages })} /></label>
                        <label className="min-w-0 space-y-2 text-sm"><span>每张输出积分</span><InputNumber aria-label={`${prefix}积分`} className="w-full" min={0} max={10000000} precision={0} value={variant.pointsPerImage} disabled={loading || saving} onChange={pointsPerImage => change({ pointsPerImage })} /></label>
                        <label className="min-w-0 space-y-2 text-sm"><span>API 成本（元/张输出）</span><InputNumber aria-label={`${prefix}API 成本`} className="w-full" min={0} max={1000000} precision={6} value={variant.apiCostYuan} disabled={loading || saving} onChange={apiCostYuan => change({ apiCostYuan })} /></label>
                        <div className="md:col-span-full flex flex-wrap items-center gap-3"><Checkbox aria-label={`${prefix}局部重绘蒙版`} checked={variant.hasMask} disabled={loading || saving} onChange={event => change({ hasMask: event.target.checked })}>使用局部重绘蒙版</Checkbox><Checkbox aria-label={`${prefix}透明背景`} checked={variant.transparentBackground} disabled={loading || saving} onChange={event => change({ transparentBackground: event.target.checked })}>透明背景</Checkbox><Button aria-label={`${prefix}删除定价`} icon={<Trash2 className="size-4" />} disabled={loading || saving} onClick={() => update(index, { advancedRates: item.advancedRates.filter((_, position) => position !== variantIndex) })} /></div>
                    </div>;
                })}
                <Button disabled={loading || saving || item.advancedRates.length >= 64} onClick={() => update(index, { advancedRates: [...item.advancedRates, { referenceImages: 1, hasMask: true, transparentBackground: false, pointsPerImage: null, apiCostYuan: null }] })}>添加蒙版或透明背景定价</Button>
            </div> : null}
        </div>)}
        {!items.length && !loading && !error ? <p className="text-sm text-muted-foreground">尚未设置图片积分定价。</p> : null}
        <div className="flex flex-wrap gap-3"><Button icon={<Plus className="size-4" />} disabled={loading || saving || !!error} onClick={() => setItems(rows => [...rows, { modelKey: "", size: "", quality: "", pointsPerImage: null, apiCostYuan: null, allowReferenceImage: false, referenceRates: [], advancedRates: [] }])}>添加图片定价</Button><Button aria-label="保存图片定价" aria-busy={saving} loading={saving} disabled={loading || saving || !!error || conflict} onClick={() => void save()}>保存图片定价</Button></div>
    </section>;
}

type TextRateDraft = Omit<TextPointRate, "pointsPerCall" | "maxOutputTokens"> & { pointsPerCall: number | null; maxOutputTokens: number | null };

function TextPointRatesSection() {
    const { message } = App.useApp();
    const config = useEffectiveConfig();
    const models = useMemo(() => config.textModels.filter(value => {
        const selected = decodeChannelModel(value);
        const channel = config.channels.find(item => item.id === selected?.channelId);
        const profile = selected && channelModelProfile(channel, selected.model);
        return profile?.capability === "text" && profile.protocol === "chat-completion";
    }).map(value => ({ value, label: modelOptionLabel(config, value) })), [config]);
    const [revision, setRevision] = useState(0);
    const [items, setItems] = useState<TextRateDraft[]>([]);
    const [loading, setLoading] = useState(true);
    const [saving, setSaving] = useState(false);
    const [error, setError] = useState("");
    const { loadSequence, loaded, saved, handleSaveError, reload, conflict, notice } = usePointRateConflict(loading || saving);
    useEffect(() => {
        const controller = new AbortController();
        setLoading(true); setError("");
        void getTextPointRates(controller.signal).then(data => {
            if (controller.signal.aborted) return;
            setRevision(data.revision);
            setItems(data.items);
            loaded();
        }).catch((reason: unknown) => { if (!controller.signal.aborted) setError(reason instanceof Error ? reason.message : "无法读取文本积分定价"); })
            .finally(() => { if (!controller.signal.aborted) setLoading(false); });
        return () => controller.abort();
    }, [loadSequence, loaded]);
    const update = (index: number, patch: Partial<TextRateDraft>) => setItems(rows => rows.map((row, position) => position === index ? { ...row, ...patch } : row));
    const save = async () => {
        if (loading || saving || conflict) return;
        if (items.some(item => !item.modelKey || item.pointsPerCall === null || item.maxOutputTokens === null)) {
            message.error("请选择文本模型并填写每次积分和输出上限");
            return;
        }
        setSaving(true);
        try {
            const result = await saveTextPointRates({ revision, items: items.map(item => ({ modelKey: item.modelKey, pointsPerCall: item.pointsPerCall!, maxOutputTokens: item.maxOutputTokens! })) });
            setRevision(result.revision);
            setItems(result.items);
            saved();
            message.success("文本积分定价已保存");
        } catch (reason) {
            if (handleSaveError(reason)) return;
            message.error(reason instanceof Error ? reason.message : "文本积分定价保存失败");
        } finally { setSaving(false); }
    };
    return <section className="space-y-3" aria-label="文本积分定价">
        <h2>文本积分定价</h2>
        <Alert type="info" showIcon title="按模型设置每次调用的积分和输出上限；团队文本生成目前支持 Chat Completions 协议，未配置的模型不可用。" />
        {error ? <Alert type="error" showIcon title={error} action={<Button disabled={loading || saving} onClick={reload}>重新加载</Button>} /> : null}
        {notice}
        {items.map((item, index) => <div key={index} className="grid min-w-0 gap-3 rounded-lg border border-border p-4 md:grid-cols-[minmax(0,2fr)_repeat(2,minmax(110px,1fr))_auto] md:items-end">
            <label className="min-w-0 space-y-2 text-sm"><span>文本模型与渠道</span><Select aria-label={`第 ${index + 1} 条文本模型`} className="w-full" showSearch optionFilterProp="label" value={item.modelKey || undefined} options={models} placeholder="选择模型" disabled={loading || saving} onChange={modelKey => update(index, { modelKey })} /></label>
            <label className="min-w-0 space-y-2 text-sm"><span>每次积分</span><InputNumber aria-label={`第 ${index + 1} 条文本积分`} className="w-full" min={0} max={10000000} precision={0} value={item.pointsPerCall} disabled={loading || saving} onChange={pointsPerCall => update(index, { pointsPerCall })} /></label>
            <label className="min-w-0 space-y-2 text-sm"><span>输出上限（Token）</span><InputNumber aria-label={`第 ${index + 1} 条文本输出上限`} className="w-full" min={1} max={1000000} precision={0} value={item.maxOutputTokens} disabled={loading || saving} onChange={maxOutputTokens => update(index, { maxOutputTokens })} /></label>
            <Button aria-label={`删除第 ${index + 1} 条文本定价`} icon={<Trash2 className="size-4" />} disabled={loading || saving} onClick={() => setItems(rows => rows.filter((_, position) => position !== index))} />
        </div>)}
        {!items.length && !loading && !error ? <p className="text-sm text-muted-foreground">尚未设置文本积分定价。</p> : null}
        <div className="flex flex-wrap gap-3"><Button icon={<Plus className="size-4" />} disabled={loading || saving || !!error} onClick={() => setItems(rows => [...rows, { modelKey: "", pointsPerCall: null, maxOutputTokens: null }])}>添加文本定价</Button><Button aria-label="保存文本定价" aria-busy={saving} loading={saving} disabled={loading || saving || !!error || conflict} onClick={() => void save()}>保存文本定价</Button></div>
    </section>;
}

type AudioAdvancedDraft = { audioSpeed: string; audioPitch: string; audioVolume: string; referenceAudios: number | null; samePrice: boolean; pointsPerThousand: number | null; apiCostYuanPerThousand: number | null };
type AudioRateDraft = Omit<AudioPointRate, "pointsPerThousand" | "apiCostMicrosPerThousand" | "advancedRates"> & { pointsPerThousand: number | null; apiCostYuanPerThousand: number | null; advancedRates: AudioAdvancedDraft[] };

function toAudioRateDraft(item: AudioPointRate): AudioRateDraft {
    return { modelKey: item.modelKey, voice: item.voice, format: item.format, pointsPerThousand: item.pointsPerThousand, apiCostYuanPerThousand: item.apiCostMicrosPerThousand / 1000000, advancedRates: (item.advancedRates || []).map(variant => ({ audioSpeed: variant.audioSpeed, audioPitch: variant.audioPitch, audioVolume: variant.audioVolume, referenceAudios: variant.referenceAudios, samePrice: variant.samePrice, pointsPerThousand: variant.samePrice ? null : variant.pointsPerThousand ?? null, apiCostYuanPerThousand: variant.samePrice || variant.apiCostMicrosPerThousand === undefined ? null : variant.apiCostMicrosPerThousand / 1000000 })) };
}

function AudioPointRatesSection() {
    const { message } = App.useApp();
    const config = useEffectiveConfig();
    const models = useMemo(() => config.audioModels.map(value => ({ value, label: modelOptionLabel(config, value) })), [config]);
    const [revision, setRevision] = useState(0);
    const [advancedPricing, setAdvancedPricing] = useState(false);
    const [items, setItems] = useState<AudioRateDraft[]>([]);
    const [loading, setLoading] = useState(true);
    const [saving, setSaving] = useState(false);
    const [error, setError] = useState("");
    const { loadSequence, loaded, saved, handleSaveError, reload, conflict, notice } = usePointRateConflict(loading || saving);
    useEffect(() => {
        const controller = new AbortController();
        setLoading(true); setError("");
        void getAudioPointRates(controller.signal).then(data => {
            if (controller.signal.aborted) return;
            setRevision(data.revision);
            setAdvancedPricing(data.advancedPricingVersion === 1);
            setItems(data.items.map(toAudioRateDraft));
            loaded();
        }).catch((reason: unknown) => { if (!controller.signal.aborted) setError(reason instanceof Error ? reason.message : "无法读取配音积分定价"); })
            .finally(() => { if (!controller.signal.aborted) setLoading(false); });
        return () => controller.abort();
    }, [loadSequence, loaded]);
    const update = (index: number, patch: Partial<AudioRateDraft>) => setItems(rows => rows.map((row, position) => position === index ? { ...row, ...patch } : row));
    const updateAdvanced = (index: number, variantIndex: number, patch: Partial<AudioAdvancedDraft>) => setItems(rows => rows.map((row, position) => position === index ? { ...row, advancedRates: row.advancedRates.map((variant, variantPosition) => variantPosition === variantIndex ? { ...variant, ...patch } : variant) } : row));
    const save = async () => {
        if (loading || saving || conflict) return;
        if (items.some(item => !item.modelKey || !item.voice.trim() || !item.format || item.pointsPerThousand === null || item.apiCostYuanPerThousand === null || item.advancedRates.some(variant => !variant.audioSpeed.trim() || !variant.audioPitch.trim() || !variant.audioVolume.trim() || variant.referenceAudios === null || (!variant.samePrice && (variant.pointsPerThousand === null || variant.apiCostYuanPerThousand === null))))) {
            message.error("请完整填写配音模型、音色、格式、积分和 API 成本");
            return;
        }
        setSaving(true);
        try {
            const result = await saveAudioPointRates({ revision, items: items.map(item => ({ modelKey: item.modelKey, voice: item.voice.trim(), format: item.format, pointsPerThousand: item.pointsPerThousand!, apiCostMicrosPerThousand: Math.round(item.apiCostYuanPerThousand! * 1000000), advancedRates: item.advancedRates.length ? item.advancedRates.map(variant => ({ audioSpeed: variant.audioSpeed.trim(), audioPitch: variant.audioPitch.trim(), audioVolume: variant.audioVolume.trim(), referenceAudios: variant.referenceAudios!, samePrice: variant.samePrice, ...(!variant.samePrice ? { pointsPerThousand: variant.pointsPerThousand!, apiCostMicrosPerThousand: Math.round(variant.apiCostYuanPerThousand! * 1000000) } : {}) })) : undefined })) });
            setRevision(result.revision);
            setItems(result.items.map(toAudioRateDraft));
            saved();
            message.success("配音积分定价已保存");
        } catch (reason) {
            if (handleSaveError(reason)) return;
            message.error(reason instanceof Error ? reason.message : "配音积分定价保存失败");
        } finally { setSaving(false); }
    };
    return <section className="space-y-3" aria-label="配音积分定价">
        <h2>配音积分定价</h2>
        <Alert type="info" showIcon title="按 Unicode 码点计数，组合表情可能计为多个字符；不足一千字符按比例计算并向上取整。基础定价适用于语速 1、音高 0、音量 1 且无参考音频；其他组合须单独定价或确认同价。" />
        {error ? <Alert type="error" showIcon title={error} action={<Button disabled={loading || saving} onClick={reload}>重新加载</Button>} /> : null}
        {notice}
        {items.map((item, index) => <div key={index} className="grid min-w-0 gap-3 rounded-lg border border-border p-4 md:grid-cols-[minmax(0,2fr)_repeat(4,minmax(100px,1fr))_auto] md:items-end">
            <label className="min-w-0 space-y-2 text-sm"><span>配音模型与渠道</span><Select aria-label={`第 ${index + 1} 条配音模型`} className="w-full" showSearch optionFilterProp="label" value={item.modelKey || undefined} options={models} placeholder="选择模型" disabled={loading || saving} onChange={modelKey => update(index, { modelKey })} /></label>
            <label className="min-w-0 space-y-2 text-sm"><span>音色</span><Input aria-label={`第 ${index + 1} 条配音音色`} value={item.voice} placeholder="alloy" disabled={loading || saving} onChange={event => update(index, { voice: event.target.value })} /></label>
            <label className="min-w-0 space-y-2 text-sm"><span>格式</span><Select aria-label={`第 ${index + 1} 条配音格式`} className="w-full" value={item.format || undefined} options={["mp3", "wav", "opus", "aac", "flac"].map(value => ({ value, label: value }))} disabled={loading || saving} onChange={format => update(index, { format })} /></label>
            <label className="min-w-0 space-y-2 text-sm"><span>每千字符积分</span><InputNumber aria-label={`第 ${index + 1} 条配音积分`} className="w-full" min={0} max={10000000} precision={0} value={item.pointsPerThousand} disabled={loading || saving} onChange={pointsPerThousand => update(index, { pointsPerThousand })} /></label>
            <label className="min-w-0 space-y-2 text-sm"><span>API 成本（元/千字符）</span><InputNumber aria-label={`第 ${index + 1} 条配音 API 成本`} className="w-full" min={0} max={1000000} precision={6} value={item.apiCostYuanPerThousand} disabled={loading || saving} onChange={apiCostYuanPerThousand => update(index, { apiCostYuanPerThousand })} /></label>
            <Button aria-label={`删除第 ${index + 1} 条配音定价`} icon={<Trash2 className="size-4" />} disabled={loading || saving} onClick={() => setItems(rows => rows.filter((_, position) => position !== index))} />
            {advancedPricing ? <div className="md:col-span-full space-y-3">
                {item.advancedRates.map((variant, variantIndex) => {
                    const prefix = `第 ${index + 1} 条配音定价的第 ${variantIndex + 1} 项`;
                    const change = (patch: Partial<AudioAdvancedDraft>) => updateAdvanced(index, variantIndex, patch);
                    return <div key={variantIndex} className="grid min-w-0 gap-3 md:grid-cols-3 md:items-end">
                        {([['audioSpeed', '语速'], ['audioPitch', '音高'], ['audioVolume', '音量']] as const).map(([key, label]) => <label key={key} className="min-w-0 space-y-2 text-sm"><span>{label}</span><Input aria-label={`${prefix}${label}`} value={variant[key]} disabled={loading || saving} onChange={event => change({ [key]: event.target.value })} /></label>)}
                        <label className="min-w-0 space-y-2 text-sm"><span>参考音频数量</span><InputNumber aria-label={`${prefix}参考音频数量`} className="w-full" min={0} max={16} precision={0} value={variant.referenceAudios} disabled={loading || saving} onChange={referenceAudios => change({ referenceAudios })} /></label>
                        {!variant.samePrice ? <><label className="min-w-0 space-y-2 text-sm"><span>每千字符积分</span><InputNumber aria-label={`${prefix}积分`} className="w-full" min={0} max={10000000} precision={0} value={variant.pointsPerThousand} disabled={loading || saving} onChange={pointsPerThousand => change({ pointsPerThousand })} /></label><label className="min-w-0 space-y-2 text-sm"><span>API 成本（元/千字符）</span><InputNumber aria-label={`${prefix}API 成本`} className="w-full" min={0} max={1000000} precision={6} value={variant.apiCostYuanPerThousand} disabled={loading || saving} onChange={apiCostYuanPerThousand => change({ apiCostYuanPerThousand })} /></label></> : null}
                        <div className="md:col-span-full flex flex-wrap items-center gap-3"><Checkbox aria-label={`${prefix}使用基础定价`} checked={variant.samePrice} disabled={loading || saving} onChange={event => change({ samePrice: event.target.checked })}>此组合使用基础积分及 API 成本</Checkbox><Button aria-label={`${prefix}删除定价`} icon={<Trash2 className="size-4" />} disabled={loading || saving} onClick={() => update(index, { advancedRates: item.advancedRates.filter((_, position) => position !== variantIndex) })} /></div>
                    </div>;
                })}
                <Button disabled={loading || saving || item.advancedRates.length >= 128} onClick={() => update(index, { advancedRates: [...item.advancedRates, { audioSpeed: "1", audioPitch: "0", audioVolume: "1", referenceAudios: 1, samePrice: false, pointsPerThousand: null, apiCostYuanPerThousand: null }] })}>添加配音参数组合定价</Button>
            </div> : null}
        </div>)}
        {!items.length && !loading && !error ? <p className="text-sm text-muted-foreground">尚未设置配音积分定价。</p> : null}
        <div className="flex flex-wrap gap-3"><Button icon={<Plus className="size-4" />} disabled={loading || saving || !!error} onClick={() => setItems(rows => [...rows, { modelKey: "", voice: "", format: "mp3", pointsPerThousand: null, apiCostYuanPerThousand: null, advancedRates: [] }])}>添加配音定价</Button><Button aria-label="保存配音定价" aria-busy={saving} loading={saving} disabled={loading || saving || !!error || conflict} onClick={() => void save()}>保存配音定价</Button></div>
    </section>;
}
