import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Alert, Button, Form, Input, Popconfirm, Select, Spin, Tabs } from "antd";
import { ChevronLeft, Pencil, Plus } from "lucide-react";

import { AppDrawer } from "@/components/ui/product/app-drawer/app-drawer";
import { createClientId } from "@/lib/client-id";
import { characterFields } from "@/lib/project-character-fields";
import { canvasProjectQueryKey, type ProjectCharacterDetail } from "@/services/api/projects";
import { ApiError } from "@/services/api/request";
import { resourceIdFromStorageKey } from "@/services/api/resources";
import { teamAssets, uploadTeamMedia } from "@/services/api/team-member";
import { teamProjectCharacters, type ProjectCharacterInput, type ProjectCharacterRepresentationInput, type ProjectCharacterVoiceInput } from "@/services/api/team-project-characters";
import { getTeamCanvasSession, requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";

const imageRoles = [
    ["primary", "主图"], ["front", "正面"], ["side", "侧面"], ["back", "背面"],
    ["turnaround_sheet", "三视图"], ["expression_sheet", "表情图"],
] as const;
type MediaOption = { value: string; label: string };

export function TeamProjectCharacters({ session, projectId, onClose }: { session: TeamCanvasSession; projectId: string; onClose: () => void }) {
    const [selection, setSelection] = useState<string | null>(null);
    const [creating, setCreating] = useState(false);
    const [tab, setTab] = useState("details");
    const client = useQueryClient();
    const editable = session.auth.member.active && session.auth.member.role !== "viewer";
    const api = teamProjectCharacters(session, projectId);
    const projectKey = canvasProjectQueryKey(projectId, session);
    const characters = useQuery({ queryKey: [...projectKey, "characters"], queryFn: ({ signal }) => api.list(signal) });
    const selected = useQuery({ queryKey: [...projectKey, "character", selection], queryFn: ({ signal }) => api.get(selection!, undefined, signal), enabled: Boolean(selection) });
    const voices = useQuery({ queryKey: [...projectKey, "voices"], queryFn: ({ signal }) => api.voices(signal), enabled: Boolean(selection && editable && tab === "voice") });
    const media = useQuery({ queryKey: [...projectKey, "character-media"], queryFn: ({ signal }) => teamAssets(session.auth.session, signal), enabled: Boolean(selection && editable && tab !== "details") });
    const saving = useMutation({
        mutationFn: (commit: () => Promise<ProjectCharacterDetail>) => commit(),
        onSuccess: (saved) => {
            if (getTeamCanvasSession() !== session) return;
            const id = saved.asset.id;
            client.setQueryData([...projectKey, "character", id], saved);
            client.setQueryData([...projectKey, "characters"], (previous: { items: ProjectCharacterDetail[] } | undefined) => {
                const items = previous?.items || [];
                return { items: items.some((item) => item.asset.id === id) ? items.map((item) => item.asset.id === id ? saved : item) : [...items, saved] };
            });
            setCreating(false);
            setSelection(id);
            void client.invalidateQueries({ queryKey: projectKey, exact: true });
        },
    });
    const returnToList = () => { setCreating(false); setSelection(null); setTab("details"); saving.reset(); };
    const options = (kind: "image" | "audio") => (media.data || []).flatMap((asset) => {
        const id = asset.kind === kind ? resourceIdFromStorageKey(asset.data?.storageKey) : "";
        return id ? [{ value: id, label: asset.title }] : [];
    });
    const current = selected.data;
    const currentId = current?.asset.id;
    const currentVersion = current?.character.versionId;
    const error = saving.error;
    const title = creating ? "新建角色" : current?.asset.title || "角色与声音";
    const submit = (input: ProjectCharacterInput) => {
        if (creating) saving.mutate(() => api.create(input));
        else if (currentId && currentVersion) saving.mutate(() => api.update(currentId, currentVersion, input));
    };
    return (
        <AppDrawer open title={title} size="min(520px, 100vw)" onClose={onClose} closable={!saving.isPending} mask={{ closable: !saving.isPending }} keyboard={!saving.isPending}
            extra={creating || selection ? <Button disabled={saving.isPending} type="text" icon={<ChevronLeft size={16} />} onClick={returnToList}>角色列表</Button> : editable ? <Button type="primary" icon={<Plus size={16} />} onClick={() => setCreating(true)}>新建角色</Button> : null}>
            {error ? <Alert className="mb-4" type="error" title={error.message} action={error instanceof ApiError && error.status === 409 ? <Button size="small" onClick={() => { saving.reset(); void selected.refetch(); }}>重新读取</Button> : undefined} /> : null}
            {!creating && !selection ? <>
                {characters.isPending ? <Spin aria-label="正在读取角色" /> : characters.isError ? <Alert type="error" title="角色读取失败" action={<Button onClick={() => void characters.refetch()}>重试</Button>} /> : null}
                {characters.data?.items.length === 0 ? <p className="text-sm text-[var(--user-ink-muted)]">项目暂无角色</p> : null}
                <ul className="flex flex-col gap-1">
                    {characters.data?.items.map(({ asset }) => <li key={asset.id}><Button block type="text" className="!justify-start" title={asset.title} icon={editable ? <Pencil size={15} /> : undefined} onClick={() => setSelection(asset.id)}>{asset.title}</Button></li>)}
                </ul>
            </> : null}
            {creating ? <CharacterDetails editable pending={saving.isPending} onSave={submit} /> : null}
            {selection && selected.isPending ? <Spin aria-label="正在读取角色版本" /> : null}
            {selection && selected.isError ? <Alert type="error" title={selected.error.message} action={<Button onClick={() => void selected.refetch()}>重试</Button>} /> : null}
            {current && currentId && currentVersion ? <Tabs activeKey={tab} onChange={setTab} items={[
                { key: "details", label: "设定", disabled: saving.isPending && tab !== "details", children: <CharacterDetails key={currentVersion} current={current} editable={editable} pending={saving.isPending} onSave={submit} /> },
                { key: "images", label: "表现图", disabled: saving.isPending && tab !== "images", children: <CharacterImages key={currentVersion} session={session} current={current} options={options("image")} editable={editable} pending={saving.isPending} onSave={(images) => saving.mutate(() => api.replaceImages(currentId, currentVersion, images))} /> },
                { key: "voice", label: "声音", disabled: saving.isPending && tab !== "voice", children: <CharacterVoice key={currentVersion} session={session} current={current} samples={options("audio")} voices={(voices.data?.items || []).filter((voice) => voice.status === "active").map((voice) => ({ value: voice.id, label: voice.name }))} editable={editable} pending={saving.isPending} onSave={(voice) => saving.mutate(() => api.bindVoice(currentId, currentVersion, voice))} onUnbind={() => saving.mutate(() => api.unbindVoice(currentId, currentVersion))} /> },
            ]} /> : null}
            {selection && (voices.isError || media.isError) ? <Alert type="error" title="可用团队素材读取失败" action={<Button onClick={() => { if (voices.isError) void voices.refetch(); if (media.isError) void media.refetch(); }}>重试</Button>} /> : null}
        </AppDrawer>
    );
}

function CharacterDetails({ current, editable, pending, onSave }: { current?: ProjectCharacterDetail; editable: boolean; pending: boolean; onSave: (input: ProjectCharacterInput) => void }) {
    const definition = current?.character.definition || {};
    const values = Object.fromEntries(characterFields.map(([key]) => [key, Array.isArray(definition[key]) ? definition[key].join("，") : definition[key] || ""]));
    return <Form layout="vertical" initialValues={{ name: current?.asset.title || "", ...values }} disabled={!editable || pending} onFinish={({ name, ...fields }) => {
        const aliases = String(fields.aliases || "").split(/[，,]/u).map((value) => value.trim()).filter(Boolean);
        onSave({ name: String(name).trim(), definition: { ...definition, ...fields, aliases } });
    }}>
        <Form.Item name="name" label="角色名称" rules={[{ required: true, whitespace: true, message: "请输入角色名称" }]}><Input /></Form.Item>
        {characterFields.map(([key, label]) => <Form.Item key={key} name={key} label={label}>{["appearance", "consistencyPrompt", "multiViewPrompt", "personality"].includes(key) ? <Input.TextArea rows={2} /> : <Input />}</Form.Item>)}
        {editable ? <Button htmlType="submit" type="primary" loading={pending}>{current ? "保存设定" : "创建角色"}</Button> : null}
    </Form>;
}

function CharacterImages({ session, current, options, editable, pending, onSave }: { session: TeamCanvasSession; current: ProjectCharacterDetail; options: MediaOption[]; editable: boolean; pending: boolean; onSave: (images: ProjectCharacterRepresentationInput[]) => void }) {
    const [images, setImages] = useState<Record<string, string>>(() => Object.fromEntries(current.character.representations.map((item) => [item.role, item.resourceId])));
    return <div className="space-y-4">
        {imageRoles.map(([role, label]) => <MediaChoice key={role} session={session} label={label} kind="image" options={options} value={images[role]} disabled={!editable || pending} onChange={(id) => setImages((previous) => ({ ...previous, [role]: id }))} />)}
        {editable ? <Button type="primary" loading={pending} onClick={() => onSave(imageRoles.flatMap(([role]) => images[role] ? [{ role, resourceId: images[role] }] : []))}>保存表现图</Button> : null}
    </div>;
}

function CharacterVoice({ session, current, samples, voices, editable, pending, onSave, onUnbind }: { session: TeamCanvasSession; current: ProjectCharacterDetail; samples: MediaOption[]; voices: MediaOption[]; editable: boolean; pending: boolean; onSave: (input: ProjectCharacterVoiceInput) => void; onUnbind: () => void }) {
    const [voice, setVoice] = useState("");
    const [sample, setSample] = useState("");
    return <div className="space-y-4">
        <p className="text-sm text-[var(--user-ink)]">当前声音：{current.character.voice?.profile.name || "未绑定"}</p>
        {editable ? <>
            <label className="flex flex-col gap-1.5 text-xs font-medium">团队音色<Select allowClear value={voice || undefined} options={voices} disabled={pending} onChange={(id) => { setVoice(id || ""); if (id) setSample(""); }} /></label>
            <MediaChoice session={session} label="声音样本" kind="audio" options={samples} value={sample} disabled={pending} onChange={(id) => { setSample(id); if (id) setVoice(""); }} />
            <div className="flex flex-wrap gap-2">
                <Button type="primary" loading={pending} disabled={!sample && !voice} onClick={() => onSave(sample ? { sampleResourceId: sample } : { voiceProfileId: voice })}>绑定声音</Button>
                {current.character.voice ? <Popconfirm title="解除当前版本的声音？" description="会创建一个不含声音的新版本，历史版本继续保留。" okText="解除" cancelText="取消" onConfirm={onUnbind}><Button danger disabled={pending}>解除声音</Button></Popconfirm> : null}
            </div>
        </> : null}
    </div>;
}

function MediaChoice({ session, label, kind, options, value, disabled, onChange }: { session: TeamCanvasSession; label: string; kind: "image" | "audio"; options: MediaOption[]; value?: string; disabled: boolean; onChange: (id: string) => void }) {
    const [uploaded, setUploaded] = useState<MediaOption>();
    const upload = useMutation({ mutationFn: async (file: File) => {
        requireCurrentTeamCanvasSession(session);
        const media = await uploadTeamMedia(session.auth.session, file, createClientId());
        requireCurrentTeamCanvasSession(session);
        if (media.kind !== kind || !media.id) throw new Error("上传的素材类型不匹配");
        return { value: media.id, label: file.name };
    }, onSuccess: (option) => { setUploaded(option); onChange(option.value); } });
    const selectedOptions = value && !options.some((option) => option.value === value) ? [...options, uploaded?.value === value ? uploaded : { value, label: "已绑定素材" }] : options;
    return <div className="space-y-1.5">
        <label className="flex flex-col gap-1.5 text-xs font-medium">{label}<Select options={selectedOptions} allowClear value={value || undefined} disabled={disabled || upload.isPending} onChange={(id) => onChange(id || "")} /></label>
        {!disabled ? <input aria-label={`上传${label}`} type="file" accept={`${kind}/*`} className="max-w-full text-sm" disabled={upload.isPending} onChange={(event) => { const file = event.target.files?.[0]; if (file) upload.mutate(file); event.target.value = ""; }} /> : null}
        {upload.error ? <Alert type="error" title={upload.error.message} /> : null}
    </div>;
}
