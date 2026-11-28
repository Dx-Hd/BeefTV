import { Alert, Button, InputNumber } from "antd";
import { useEffect, useRef, useState } from "react";

import { AppModal } from "@/components/ui/product/app-modal";
import type { StoryboardVideoSettings } from "@/lib/canvas/storyboard-import-document";
import { findStoryboardImportSheets, readStoryboardImportAssets, readStoryboardImportParts, type StoryboardImportSheet } from "@/lib/canvas/storyboard-import";
import { readStoryboardWorkbook, type StoryboardSheet } from "@/lib/canvas/storyboard-import-workbook";
import { confirmTeamCanvasSaved, type TeamCanvasEditorAccess } from "@/services/team-canvas-management";
import { useTeamCanvasCatalog } from "@/services/team-canvas-models";
import type { TeamCanvasSession } from "@/services/team-canvas-session";
import { prepareTeamStoryboardImport, submitTeamStoryboardImport, type TeamStoryboardImportPlan } from "@/services/team-storyboard-import";

import "./team-storyboard-import-dialog.css";

export type TeamStoryboardImportDialogProps = {
    session: TeamCanvasSession;
    projectId: string;
    defaults: StoryboardVideoSettings;
    access: TeamCanvasEditorAccess;
    onClose: () => void;
    onComplete: (result: { id: string; existed: boolean }) => void;
};

const fieldClass = "flex min-w-0 flex-col gap-1.5 text-[13px] leading-5";

function ImportChoice({ label, value, options, placeholder, disabled, onChange }: {
    label: string;
    value?: string;
    options: { value: string; label?: string }[];
    placeholder?: string;
    disabled: boolean;
    onChange: (value: string) => void;
}) {
    return <label className={fieldClass}>
        {label}
        <select aria-label={label} disabled={disabled} value={value ?? ""} onChange={event => onChange(event.target.value)}
            className="h-8 w-full min-w-0 rounded-md border border-[var(--user-border)] bg-background px-2 text-foreground focus-visible:outline-2 focus-visible:outline-offset-1">
            {placeholder ? <option value="">{placeholder}</option> : null}
            {options.map(option => <option key={option.value} value={option.value}>{option.label ?? option.value}</option>)}
        </select>
    </label>;
}

export function TeamStoryboardImportDialog({ session, projectId, defaults, access, onClose, onComplete }: TeamStoryboardImportDialogProps) {
    const [workbook, setWorkbook] = useState<StoryboardSheet[]>([]);
    const [workbookName, setWorkbookName] = useState("");
    const [sheets, setSheets] = useState<StoryboardImportSheet[]>([]);
    const [sheetName, setSheetName] = useState("");
    const [episodeKey, setEpisodeKey] = useState<string>();
    const [assetFile, setAssetFile] = useState<File>();
    const [images, setImages] = useState<File[]>([]);
    const [settings, setSettings] = useState(defaults);
    const [plan, setPlan] = useState<TeamStoryboardImportPlan>();
    const [busy, setBusy] = useState(false);
    const [error, setError] = useState("");
    const operation = useRef<AbortController>(null);
    const catalog = useTeamCanvasCatalog(session);
    const models = catalog.models.filter(model => model.capability === "video");
    const selectedModel = models.find(model => model.modelKey === settings.model);
    const video = selectedModel?.capabilityConfig?.video;
    const ratios = video?.ratios?.length ? video.ratios : ["16:9", "9:16", "1:1", "4:3", "3:4"];
    const resolutions = video?.resolutions?.length ? video.resolutions : ["480p", "720p", "1080p"];
    const size = ratios.includes(settings.size) ? settings.size : video?.defaultRatio || ratios[0];
    const resolution = resolutions.includes(settings.resolution) ? settings.resolution : video?.defaultResolution || resolutions[0];
    const sheet = sheets.find(item => item.name === sheetName);
    const episode = sheet?.episodes.find(item => item.key === episodeKey);

    useEffect(() => () => operation.current?.abort(), []);

    async function run(task: (signal: AbortSignal) => Promise<void>) {
        if (operation.current) return;
        const controller = new AbortController();
        operation.current = controller;
        setBusy(true);
        setError("");
        try {
            await task(controller.signal);
        } catch (cause) {
            if (!controller.signal.aborted) setError(cause instanceof Error ? cause.message : "分镜导入失败");
        } finally {
            if (operation.current === controller) operation.current = null;
            if (!controller.signal.aborted) setBusy(false);
        }
    }

    function selectSheet(next: StoryboardImportSheet | undefined) {
        setSheetName(next?.name ?? "");
        setEpisodeKey(next?.episodes.length === 1 ? next.episodes[0].key : undefined);
    }

    function selectWorkbook(file: File | undefined) {
        setWorkbook([]);
        setWorkbookName("");
        setSheets([]);
        selectSheet(undefined);
        if (!file) return;
        void run(async signal => {
            const next = await readStoryboardWorkbook(file);
            signal.throwIfAborted();
            const candidates = findStoryboardImportSheets(next);
            if (!candidates.length) throw new Error("找不到同时包含 PART、原镜号、时长和完整提示词的工作表");
            setWorkbook(next);
            setWorkbookName(file.name);
            setSheets(candidates);
            selectSheet(candidates[0]);
        });
    }

    function preview() {
        if (!sheet || !episode) return;
        void run(async signal => {
            const parts = readStoryboardImportParts(sheet, episode);
            const assetSheets = assetFile ? await readStoryboardWorkbook(assetFile) : workbook.filter(item => !sheets.some(candidate => candidate.name === item.name));
            const records = readStoryboardImportAssets(assetSheets);
            if (assetFile && !records.length) throw new Error("素材清单没有可读取的资产编号，请检查工作表表头");
            const data = await prepareTeamStoryboardImport(session, {
                parts, episode: episode.key, records, files: images, projectId,
                title: (episode.label + " · 分镜（" + parts.length + " 个 PART）").slice(0, 120),
                settings: { model: selectedModel?.modelKey ?? "", size, resolution },
            }, signal);
            setPlan(data);
        });
    }

    function submit() {
        if (!plan) return;
        void run(async signal => {
            await confirmTeamCanvasSaved(session, access, signal);
            const result = await submitTeamStoryboardImport(session, plan, signal);
            signal.throwIfAborted();
            onComplete(result);
        });
    }

    function updateOutput(index: number, outputDuration: number | null) {
        setPlan(current => current && ({
            ...current,
            parts: current.parts.map((item, i) => i === index ? {
                ...item, part: { ...item.part, outputDuration: outputDuration ?? undefined },
            } : item),
        }));
    }

    return (
        <AppModal title="导入分镜表" open width={720} okText={plan ? "创建画布" : "预览匹配"} cancelText="取消"
            onOk={plan ? submit : preview} onCancel={() => { if (!operation.current) onClose(); }}
            confirmLoading={busy} closable={!busy} maskClosable={!busy} keyboard={!busy}
            okButtonProps={{ disabled: !episode }} cancelButtonProps={{ disabled: busy }}>
            {error ? <Alert className="mb-3" type="error" showIcon title={error} /> : null}
            <div data-canvas-no-zoom data-canvas-wheel-scroll className="flex max-h-[61vh] flex-col gap-4 overflow-y-auto pr-1">
                {plan ? <>
                    <div className="flex flex-wrap items-center justify-between gap-2">
                        <strong className="text-sm font-medium">{plan.title}</strong>
                        <Button size="small" disabled={busy} onClick={() => { setPlan(undefined); setError(""); }}>返回修改</Button>
                    </div>
                    <table className="team-storyboard-preview text-left text-[13px] leading-5" role="table">
                        <thead className="text-muted-foreground" role="rowgroup">
                            <tr role="row">
                                <th scope="col" role="columnheader">PART / <span className="whitespace-nowrap">原镜号</span></th>
                                <th scope="col" role="columnheader">分镜时长</th>
                                <th scope="col" role="columnheader">视频输出</th>
                                <th scope="col" role="columnheader" className="max-[540px]:sr-only">参考图</th>
                            </tr>
                        </thead>
                        <tbody role="rowgroup">
                            {plan.parts.map(({ part, references }, index) => {
                                const missing = references.filter(reference => "issue" in reference);
                                const existing = references.filter(reference => "image" in reference).length;
                                const upload = references.filter(reference => "file" in reference).length;
                                const codes = references.filter(reference => !("issue" in reference)).map(reference => reference.code);
                                return <tr key={part.part} role="row">
                                    <td role="cell">
                                        <div className="font-medium leading-6">{part.part}</div>
                                        <div className="text-muted-foreground">{part.shots}</div>
                                    </td>
                                    <td role="cell" className="whitespace-nowrap leading-6 tabular-nums">{part.duration} 秒</td>
                                    <td role="cell">
                                        <InputNumber aria-label={part.part + " 视频输出时长"} size="small" className="w-full"
                                            min={1} max={60} step={1} suffix="秒" disabled={busy}
                                            value={part.outputDuration ?? part.duration} onChange={value => updateOutput(index, value)} />
                                    </td>
                                    <td role="cell" className="team-storyboard-preview-references">
                                        <div className="flex flex-wrap items-baseline gap-x-2 leading-6">
                                            <span className="hidden font-medium max-[540px]:inline" aria-hidden="true">参考图</span>
                                            <span>{existing} 张已匹配{upload ? "，" + upload + " 张待上传" : ""}</span>
                                        </div>
                                        {codes.length ? <div className="flex flex-wrap gap-x-1 text-muted-foreground">
                                            {codes.map((code, index) => <span key={code}>{code}{index < codes.length - 1 ? "、" : ""}</span>)}
                                        </div> : null}
                                        {missing.map(reference => "issue" in reference ? <div key={reference.code} className="text-muted-foreground">{reference.code} · {reference.issue}</div> : null)}
                                    </td>
                                </tr>;
                            })}
                        </tbody>
                    </table>
                    <p className="m-0 text-xs leading-[18px] text-[var(--user-ink-muted)]">确认后新建可编辑画布。待确认的素材留空，视频生成由你发起。</p>
                </> : <>
                    <label className={fieldClass}>
                        分镜表（.xlsx）
                        <input type="file" accept=".xlsx" disabled={busy} onChange={event => selectWorkbook(event.target.files?.[0])} />
                        {workbookName ? <span className="break-words text-xs text-[var(--user-ink-muted)]">{workbookName}</span> : null}
                    </label>
                    {sheets.length > 1 ? <ImportChoice label="工作表" value={sheetName} disabled={busy}
                        options={sheets.map(item => ({ value: item.name }))}
                        onChange={name => selectSheet(sheets.find(item => item.name === name))} /> : null}
                    {sheet && sheet.episodes.length > 1 ? <ImportChoice label="剧集" placeholder="选择一集" value={episodeKey} disabled={busy}
                        options={sheet.episodes.map(item => ({ label: item.label, value: item.key }))}
                        onChange={value => setEpisodeKey(value || undefined)} /> : null}
                    <label className={fieldClass}>
                        素材清单（可选 .xlsx）
                        <input type="file" accept=".xlsx" disabled={busy} onChange={event => setAssetFile(event.target.files?.[0])} />
                    </label>
                    {assetFile ? <div className="flex items-center gap-2 text-xs"><span className="break-words">{assetFile.name}</span><Button size="small" type="text" disabled={busy} onClick={() => setAssetFile(undefined)}>移除清单</Button></div> : null}
                    <label className={fieldClass}>
                        待入库参考图（可选，按资产编号命名）
                        <input type="file" accept="image/*" multiple disabled={busy} onChange={event => setImages(Array.from(event.target.files ?? []))} />
                    </label>
                    {images.length ? <div className="flex items-center gap-2 text-xs"><span>已选择 {images.length} 张</span><Button size="small" type="text" disabled={busy} onClick={() => setImages([])}>移除参考图</Button></div> : null}
                    <div className="grid grid-cols-[minmax(0,2fr)_minmax(0,1fr)_minmax(0,1fr)] gap-3">
                        <ImportChoice label="视频模型" placeholder="使用画布默认设置" disabled={busy}
                            value={selectedModel?.modelKey} onChange={model => setSettings(old => ({ ...old, model }))}
                            options={models.map(model => ({ label: model.displayName, value: model.modelKey }))} />
                        <ImportChoice label="画幅" value={size} disabled={busy} options={ratios.map(value => ({ value }))}
                            onChange={next => setSettings(old => ({ ...old, size: next }))} />
                        <ImportChoice label="分辨率" value={resolution} disabled={busy} options={resolutions.map(value => ({ value }))}
                            onChange={next => setSettings(old => ({ ...old, resolution: next }))} />
                    </div>
                </>}
            </div>
        </AppModal>
    );
}
