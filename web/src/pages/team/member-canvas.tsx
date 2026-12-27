import { withTeamAvailablePoints } from "@/components/team/team-available-points";
import { Alert, App, Button, Checkbox, Input, InputNumber, Select } from "antd";
import { useEffect, useMemo, useRef, useState } from "react";
import { createCanvasNode } from "@/lib/canvas/canvas-project-domain";
import { APP_STATE_STORE_NAME, localForageInstance } from "@/lib/localforage-storage";
import { isVideoResolutionMatch, parseVideoBoolean } from "@/lib/video-generation-options";
import { PromptTemplateOperation } from "@/lib/prompts/operations";
import { ApiError } from "@/services/api/request";
import { fetchTeamCanvasModels, teamFixedVideoAudio, teamVideoAudioSetting, type TeamCanvasModel } from "@/services/team-canvas-models";
import { validTeamCanvasIntent, type TeamCanvasGenerationIntent } from "@/services/team-canvas-generation";
import { cancelTeamGeneration, isTeamOriginalMediaRecovery, quoteTeamGeneration, quoteTeamGenerationBatch, recoverTeamDelivery, recoverTeamOriginalMedia, saveTeamCanvas, submitTeamGeneration, submitTeamGenerationBatch, teamAssets, teamAudioPointRates, teamCanvas, teamCanvasRevision, teamGenerationCapabilities, teamImagePointRates, teamPointRates, type TeamAsset, type TeamAudioPointRate, type TeamCanvas, type TeamGenerationStatus, type TeamImagePointRate, type TeamPointRate, type TeamSession } from "@/services/api/team-member";
import { createDraftTaskReader, teamStatusForNode } from "@/services/api/team-task-status";
import { CanvasNodeType, type CanvasNodeData } from "@/types/canvas";

import { TeamImagePreview } from "./member-video";
import { TeamCanvasBoard } from "./member-canvas-board";
import { connectTeamCanvas, deleteTeamCanvasNodes, duplicateTeamCanvasNodes, expandTeamCanvasWorkflow, moveTeamCanvasNodes, reconcileTeamStoryboardDraft, sameTeamCanvasDocument, type TeamCanvasDraft as CanvasDraft } from "./member-canvas-document";
import { TeamStructuredNodeEditor } from "./member-structured-nodes";
import { batchQuoteItems, MAX_TEAM_BATCH_RESULTS, TeamBatchGenerationDialog } from "./member-batch-generation";
import { TeamAudioSettings, teamAudioPointsPerThousand } from "./member-audio-settings";
import { teamVideoFrameSummary } from "../canvas/team-canvas-video-frames";
type GenerationIntent = TeamCanvasGenerationIntent;
const drafts = localForageInstance(APP_STATE_STORE_NAME);

function canvasDraft(canvas: TeamCanvas): CanvasDraft {
    if (!Number.isSafeInteger(canvas.revision) || !canvas.revision || !Array.isArray(canvas.nodes)) throw new Error("画布数据不完整，未加载编辑器。");
    return { revision: canvas.revision, title: canvas.title || "", nodes: canvas.nodes, connections: Array.isArray(canvas.connections) ? canvas.connections : [] };
}

function cancellationPending(status: TeamGenerationStatus) {
    return status.taskStatus === "cancelled" && (status.outcome?.phase !== "failed" || status.outcome.reason === "cancellation_pending");
}

function cancellationNotice(status: TeamGenerationStatus) {
    const points = status.charge.status === "refunded" ? "积分已退还" : status.charge.status === "settled" ? "积分已结算" : "积分结算结果仍在核对";
    if (status.taskStatus === "succeeded") return { text: `生成已完成，本次未取消，${points}。` };
    if (status.taskStatus === "failed") return { text: `任务已失败，本次未取消，${points}。` };
    if (status.taskStatus === "cancelled" && !cancellationPending(status)) return `任务已取消，${points}。`;
    return { text: `取消结果仍在核对，${points}。` };
}

function validDraft(value: CanvasDraft): boolean {
    return Number.isSafeInteger(value.revision) && value.revision > 0 && typeof value.title === "string" && Array.isArray(value.nodes) && value.nodes.every(node => node && typeof node.id === "string" && typeof node.type === "string") && (value.connections === undefined || Array.isArray(value.connections));
}

export function TeamCanvasEditor({ auth, id, onClose, onExpired }: { auth: TeamSession; id: string; onClose: () => void; onExpired: () => void }) {
    const { modal } = App.useApp();
    const editable = auth.member.role !== "viewer";
    const key = `team-canvas-draft:${auth.member.teamId}:${auth.member.id}:${id}`;
    const intentKey = `team-generation-intent:${auth.member.teamId}:${auth.member.id}:${id}`;
    const textIntentKey = `team-text-generation-intent:${auth.member.teamId}:${auth.member.id}:${id}`;
    const requireNoPendingText = async () => {
        if (await drafts.getItem(textIntentKey) != null) throw new Error("存在未决文本生成，请先保存草稿并重新打开画布核对原操作。");
    };
    const [draft, setDraft] = useState<CanvasDraft>();
    const draftRef = useRef<CanvasDraft | undefined>(undefined);
    const savedDraftRef = useRef<CanvasDraft | undefined>(undefined);
    const history = useRef<{ past: CanvasDraft[]; future: CanvasDraft[] }>({ past: [], future: [] });
    const [selectedIds, setSelectedIds] = useState<string[]>([]);
    const [dirty, setDirty] = useState(false);
    const dirtyRef = useRef(false);
    const [rates, setRates] = useState<TeamPointRate[]>([]);
    const [videoModels, setVideoModels] = useState<TeamCanvasModel[]>();
    const [imageRates, setImageRates] = useState<TeamImagePointRate[]>([]);
    const [audioRates, setAudioRates] = useState<TeamAudioPointRate[]>([]);
    const [assets, setAssets] = useState<TeamAsset[]>([]);
    const [assetRefresh, setAssetRefresh] = useState(0);
    const [assetsLoading, setAssetsLoading] = useState(false);
    const [assetsError, setAssetsError] = useState("");
    const [textAsset, setTextAsset] = useState<string>();
    const [imageAsset, setImageAsset] = useState<string>();
    const [mediaAsset, setMediaAsset] = useState<string>();
    const [pending, setPending] = useState<GenerationIntent>();
    const [batchAvailable, setBatchAvailable] = useState(false);
    const [advancedAudioAvailable, setAdvancedAudioAvailable] = useState(false);
    const [advancedImageAvailable, setAdvancedImageAvailable] = useState(false);
    const [batchNodes, setBatchNodes] = useState<CanvasNodeData[]>();
    const [intentInvalid, setIntentInvalid] = useState(false);
    const [taskStatuses, setTaskStatuses] = useState<Record<string, TeamGenerationStatus>>({});
    const [unavailableTasks, setUnavailableTasks] = useState<string[]>([]);
    const [localStatus, setLocalStatus] = useState<"ready" | "saving" | "error">("ready");
    const [conflict, setConflict] = useState(false);
    const [latest, setLatest] = useState<CanvasDraft>();
    const [busy, setBusy] = useState(false);
    const [error, setError] = useState("");
    const [notice, setNotice] = useState<string | { text: string }>("");
    const writes = useRef<Promise<void>>(Promise.resolve());
    const action = useRef(false);
    const mounted = useRef(false);
    const nodeElements = useRef(new Map<string, HTMLElement>());
    const adoptRemote = (current: CanvasDraft, preserveHistory = false) => {
        if (!preserveHistory) history.current = { past: [], future: [] };
        savedDraftRef.current = current;
        draftRef.current = current; setDraft(current); dirtyRef.current = false; setDirty(false);
        setSelectedIds(ids => ids.filter(nodeId => current.nodes.some(node => node.id === nodeId)));
    };

    useEffect(() => {
        const controller = new AbortController();
        let release: (() => void) | undefined;
        mounted.current = true;
        const load = async () => {
            try {
                const [remote, stored, savedIntent] = await Promise.all([teamCanvas(auth.session, id, controller.signal), editable ? drafts.getItem<CanvasDraft>(key) : Promise.resolve(null), editable ? drafts.getItem<GenerationIntent>(intentKey) : Promise.resolve(null)]);
                if (controller.signal.aborted) return;
                const current = canvasDraft(remote);
                if (stored && !validDraft(stored)) throw new Error("本地草稿格式异常，已保留原数据，请联系管理员处理。");
                if (savedIntent && !validTeamCanvasIntent(savedIntent, id)) { setIntentInvalid(true); throw new Error("生成操作记录异常，已保留原记录，请联系管理员核对。"); }
                if (savedIntent) setPending(savedIntent);
                const restored = stored ? { ...stored, connections: stored.connections ?? current.connections } : current;
                const initial = stored && stored.revision === current.revision ? reconcileTeamStoryboardDraft(current, restored) : restored;
                savedDraftRef.current = current; history.current = { past: [], future: [] }; setSelectedIds([]);
                draftRef.current = initial; setDraft(initial); dirtyRef.current = Boolean(stored); setDirty(Boolean(stored));
                if (stored) {
                    setNotice("已恢复本地草稿。");
                    if (stored.revision !== current.revision) { setLatest(current); setConflict(true); }
                }
            } catch (cause) {
                if (controller.signal.aborted) return;
                if (cause instanceof ApiError && cause.status === 401) onExpired();
                else setError(cause instanceof Error ? cause.message : "画布读取失败");
            }
        };
        if (!editable) void load();
        else if (!navigator.locks) setError("当前浏览器不支持安全草稿锁，无法编辑团队画布。");
        else void navigator.locks.request(key, { signal: controller.signal }, async () => {
            if (controller.signal.aborted) return;
            await load();
            await new Promise<void>(resolve => { release = resolve; if (controller.signal.aborted) resolve(); });
        }).catch(() => { if (!controller.signal.aborted) setError("无法获取本地草稿锁，请重新打开画布。"); });
        return () => {
            mounted.current = false; controller.abort();
            void writes.current.catch(() => undefined).then(() => release?.());
        };
    }, [auth.session, editable, id, intentKey, key, onExpired]);

    useEffect(() => {
        if (!editable) return;
        const controller = new AbortController();
        setVideoModels(undefined);
        void fetchTeamCanvasModels(auth.session, controller.signal).then(({ models }) => {
            if (!controller.signal.aborted && Array.isArray(models)) setVideoModels(models.filter(model => model.capability === "video"));
        }).catch((cause: unknown) => {
            if (!controller.signal.aborted && cause instanceof ApiError && cause.status === 401) onExpired();
        });
        void teamPointRates(auth.session, controller.signal).then(setRates).catch((cause: unknown) => {
            if (!controller.signal.aborted && cause instanceof ApiError && cause.status === 401) onExpired();
        });
        void teamImagePointRates(auth.session, controller.signal).then(setImageRates).catch((cause: unknown) => {
            if (!controller.signal.aborted && cause instanceof ApiError && cause.status === 401) onExpired();
        });
        void teamAudioPointRates(auth.session, controller.signal).then(setAudioRates).catch((cause: unknown) => {
            if (!controller.signal.aborted && cause instanceof ApiError && cause.status === 401) onExpired();
        });
        setBatchAvailable(false); setAdvancedAudioAvailable(false); setAdvancedImageAvailable(false);
        void teamGenerationCapabilities(auth.session, controller.signal).then(capabilities => {
            if (!controller.signal.aborted) { setBatchAvailable(capabilities?.batch === true); setAdvancedAudioAvailable(capabilities?.advancedAudio === true); setAdvancedImageAvailable(capabilities?.advancedImage === true); }
        }).catch((cause: unknown) => {
            if (!controller.signal.aborted && cause instanceof ApiError && cause.status === 401) onExpired();
        });
        return () => controller.abort();
    }, [auth.session, editable, onExpired]);

    useEffect(() => {
        if (!editable) return;
        const controller = new AbortController();
        setAssetsLoading(true); setAssetsError("");
        void teamAssets(auth.session, controller.signal).then(items => {
            if (!controller.signal.aborted) setAssets(items);
        }).catch((cause: unknown) => {
            if (controller.signal.aborted) return;
            if (cause instanceof ApiError && cause.status === 401) onExpired();
            else setAssetsError("团队素材读取失败，请重试。");
        }).finally(() => { if (!controller.signal.aborted) setAssetsLoading(false); });
        return () => controller.abort();
    }, [auth.session, editable, onExpired, assetRefresh]);

    useEffect(() => {
        if (pending) return;
        const controller = new AbortController();
        let timer: ReturnType<typeof setTimeout>;
        const poll = async () => {
            const before = draftRef.current;
            try {
                if (before && !action.current) {
                    const version = await teamCanvasRevision(auth.session, id, controller.signal);
                    if (version.revision > before.revision) {
                        const current = canvasDraft(await teamCanvas(auth.session, id, controller.signal));
                        if (!controller.signal.aborted && before === draftRef.current && !action.current && current.revision > before.revision) {
                            if (dirtyRef.current) { setLatest(current); setConflict(true); }
                            else { adoptRemote(current); setLatest(undefined); setConflict(false); setNotice("已同步团队成员保存的更改。"); }
                        }
                    }
                }
            } catch (cause) {
                if (!controller.signal.aborted && cause instanceof ApiError && cause.status === 401) onExpired();
            } finally {
                if (!controller.signal.aborted) timer = setTimeout(() => void poll(), 3000);
            }
        };
        timer = setTimeout(() => void poll(), 3000);
        return () => { controller.abort(); clearTimeout(timer); };
    }, [auth.session, id, onExpired, pending]);

    const taskReader = useMemo(() => createDraftTaskReader(auth, id), [auth, id]);
    const [taskRefresh, setTaskRefresh] = useState(0);
    const refreshTask = (taskId: string) => {
        taskReader.changed(taskId);
        setTaskRefresh(current => current + 1);
    };
    const generationTasks = JSON.stringify((draft?.nodes || []).flatMap(node => {
        const taskId = node.metadata?.taskId;
        return taskId && ["video", "image", "audio"].includes(node.type)
            ? [[taskId, node.id, node.type, node.metadata?.taskStatus, node.metadata?.storageKey]] : [];
    }));
    useEffect(() => {
        if (generationTasks === "[]") return;
        const controller = new AbortController();
        let timer: ReturnType<typeof setTimeout> | undefined;
        const poll = async () => {
            let delay = 30_000;
            try {
                const before = draftRef.current;
                if (!before) return;
                const batch = await taskReader.update(before.nodes, controller.signal);
                if (controller.signal.aborted) return;
                setTaskStatuses(batch.items);
                setUnavailableTasks(batch.unavailable);
                delay = batch.delay;
                if (batch.revision > before.revision && !dirtyRef.current && !action.current && !pending) {
                    const remote = canvasDraft(await teamCanvas(auth.session, id, controller.signal));
                    if (!controller.signal.aborted && before === draftRef.current && !dirtyRef.current && !action.current && remote.revision > before.revision) {
                        adoptRemote(remote);
                    }
                }
            } catch (cause) {
                if (controller.signal.aborted) return;
                if (cause instanceof ApiError && cause.status === 401) {
                    delay = 0;
                    onExpired();
                } else {
                    setUnavailableTasks((JSON.parse(generationTasks) as string[][]).map(task => task[0]));
                }
            } finally {
                if (delay && !controller.signal.aborted) timer = setTimeout(() => void poll(), delay);
            }
        };
        void poll();
        return () => { controller.abort(); if (timer) clearTimeout(timer); };
    }, [auth.session, id, onExpired, pending, generationTasks, taskReader, taskRefresh]);

    const update = (transform: (current: CanvasDraft) => CanvasDraft, record = true) => {
        if (!draftRef.current || action.current || !editable || pending || intentInvalid) return;
        const before = draftRef.current;
        const next = transform(before);
        if (next === before || sameTeamCanvasDocument(before, next)) return;
        if (record) { history.current.past = [...history.current.past.slice(-59), before]; history.current.future = []; }
        const changed = !savedDraftRef.current || !sameTeamCanvasDocument(next, savedDraftRef.current);
        draftRef.current = next; setDraft(next); dirtyRef.current = changed; setDirty(changed); setNotice(""); setLocalStatus("saving");
        const write = writes.current.catch(() => undefined).then(async () => { if (changed) await drafts.setItem(key, next); else await drafts.removeItem(key); });
        writes.current = write;
        void write.then(() => {
            if (mounted.current && draftRef.current === next) setLocalStatus("ready");
        }).catch(() => {
            if (mounted.current && draftRef.current === next) { setLocalStatus("error"); setError("本地草稿保存失败，请检查浏览器存储并重试。"); }
        });
    };
    const historyStep = (direction: "past" | "future") => update(current => {
        const previous = history.current[direction].pop();
        if (!previous) return current;
        history.current[direction === "past" ? "future" : "past"].push(current);
        const snapshot = { ...previous, revision: current.revision };
        // History must be reconciled against the saved baseline.
        return savedDraftRef.current ? reconcileTeamStoryboardDraft(savedDraftRef.current, snapshot) : snapshot;
    }, false);
    const save = async () => {
        if (!draftRef.current || action.current || conflict || !editable) return;
        const snapshot = draftRef.current;
        action.current = true; setBusy(true); setError(""); setNotice("");
        try {
            await writes.current.catch(() => undefined);
            await drafts.setItem(key, snapshot);
            const result = await saveTeamCanvas(auth.session, id, snapshot.revision, { title: snapshot.title, nodes: snapshot.nodes, connections: snapshot.connections || [] });
            const saved = canvasDraft(result.document);
            adoptRemote(saved, true); setLocalStatus("ready");
            try { await drafts.removeItem(key); setNotice("画布已保存。"); }
            catch { setError("画布已保存，但本地草稿清理失败；重新打开时请核对版本。"); }
        } catch (cause) {
            if (cause instanceof ApiError && cause.status === 401) onExpired();
            else if (cause instanceof ApiError && cause.status === 409) {
                setConflict(true); setError("画布已被其他成员修改。本地草稿仍保留，请先核对最新版本。");
                try { setLatest(canvasDraft(await teamCanvas(auth.session, id))); } catch { /* Keep the local draft even if the latest version is unavailable. */ }
            } else setError(cause instanceof Error ? cause.message : "保存结果未确认，本地草稿已保留。");
        } finally { action.current = false; setBusy(false); }
    };
    const useLatest = () => {
        modal.confirm({
            title: "放弃本地草稿？",
            content: "此操作会删除当前浏览器中的草稿并加载最新画布。请先复制需要保留的内容。",
            okText: "放弃草稿并加载", cancelText: "继续保留草稿",
            onOk: async () => {
                try {
                    const current = canvasDraft(await teamCanvas(auth.session, id));
                    await writes.current.catch(() => undefined);
                    await drafts.removeItem(key);
                    adoptRemote(current); setLatest(undefined); setConflict(false); setLocalStatus("ready"); setError(""); setNotice("已加载最新画布。");
                } catch (cause) { setError(cause instanceof Error ? cause.message : "最新画布读取失败，本地草稿仍保留。"); }
            },
        });
    };
    const close = () => {
        if (dirty && localStatus === "error") {
            modal.confirm({ title: "本地草稿尚未保存", content: "返回后可能丢失尚未保存的修改，请先复制需要保留的内容。", okText: "返回团队", cancelText: "继续编辑", onOk: onClose });
            return;
        }
        onClose();
    };
    const addText = (asset?: TeamAsset) => update(current => {
        const index = current.nodes.length;
        const node = createCanvasNode(CanvasNodeType.Text, { x: 180 + (index % 4) * 300, y: 180 + Math.floor(index / 4) * 220 }, { content: asset?.data?.content || "", status: "idle" });
        return { ...current, nodes: [...current.nodes, { ...node, id: crypto.randomUUID(), title: asset?.title || node.title }] };
    });
    const addTextAsset = () => {
        const asset = assets.find(item => item.id === textAsset && item.kind === "text");
        if (!asset) return;
        addText(asset);
        setTextAsset(undefined);
    };
    const generatedNode = (kind: CanvasNodeType.Image | CanvasNodeType.Video | CanvasNodeType.Audio, prompt: string, position: { x: number; y: number }, parameters: Record<string, string> = {}) => {
        const model = parameters.model;
        if (kind === CanvasNodeType.Video && !videoModels) throw new Error("视频模型目录尚未就绪，请稍后重试。");
        const rate = (kind === CanvasNodeType.Image ? imageRates : kind === CanvasNodeType.Audio ? audioRates : rates).find(item => (!model || item.modelKey === model) && (kind !== CanvasNodeType.Video || videoModels?.some(video => video.modelKey === item.modelKey)));
        if (!rate) throw new Error("暂无可用的模型积分定价，请联系工作区管理员设置。");
        const videoModel = kind === CanvasNodeType.Video ? videoModels?.find(item => item.modelKey === rate.modelKey) : undefined;
        if (kind === CanvasNodeType.Video && !videoModel) throw new Error("视频模型目录尚未就绪，请稍后重试。");
        const fixedAudio = teamFixedVideoAudio(videoModel);
        const defaults = "pointsPerImage" in rate ? { size: rate.size, quality: rate.quality, count: 1 } : "pointsPerThousand" in rate ? { audioVoice: rate.voice, audioFormat: rate.format, audioSpeed: "1" } : { vquality: rate.resolution, seconds: "15", generateAudio: teamVideoAudioSetting(videoModel, rate), size: "16:9" };
        return { ...createCanvasNode(kind, position, { ...defaults, ...parameters, ...(fixedAudio === undefined ? {} : { generateAudio: String(fixedAudio) }), status: "idle", model: rate.modelKey, prompt, composerContent: prompt }), id: crypto.randomUUID() };
    };
    const addGenerated = (kind: CanvasNodeType.Image | CanvasNodeType.Video | CanvasNodeType.Audio) => {
        try {
            update(current => {
                const index = current.nodes.length;
                return { ...current, nodes: [...current.nodes, generatedNode(kind, "", { x: 180 + (index % 4) * 300, y: 180 + Math.floor(index / 4) * 220 })] };
            });
        } catch (cause) { setError(cause instanceof Error ? cause.message : "无法添加生成节点。"); }
    };
    const addStructured = (type: CanvasNodeType.Script | CanvasNodeType.Workflow) => update(current => {
        const index = current.nodes.length;
        const metadata = type === CanvasNodeType.Workflow ? { reusableWorkflow: { templateId: "", definition: { version: 1 as const, nodes: [], edges: [], outputNodeIds: [] } } } : undefined;
        const position = { x: 60 + (index % 4) * 300, y: 80 + Math.floor(index / 4) * 280 };
        const node = createCanvasNode(type, position, metadata);
        return { ...current, nodes: [...current.nodes, { ...node, id: crypto.randomUUID(), position }] };
    });
    const materializeShot = (sourceId: string, rowId: string, kind: "image" | "video") => {
        const row = draftRef.current?.nodes.find(node => node.id === sourceId)?.metadata?.storyboard?.rows.find(item => item.id === rowId);
        const existing = kind === "image" ? row?.imageNodeId : row?.videoNodeId;
        if (existing && draftRef.current?.nodes.some(node => node.id === existing)) { setSelectedIds([existing]); nodeElements.current.get(existing)?.scrollIntoView({ behavior: "smooth", block: "center" }); return; }
        try {
            update(current => {
                const source = current.nodes.find(node => node.id === sourceId)!;
                const storyboard = source.metadata!.storyboard!;
                const shot = storyboard.rows.find(item => item.id === rowId)!;
                const type = kind === "image" ? CanvasNodeType.Image : CanvasNodeType.Video;
                const node = generatedNode(type, (kind === "image" ? shot.imageGenerationPrompt : shot.videoMotionPrompt) || shot.plotDescription, { x: source.position.x + 600, y: source.position.y + shot.shotNumber * 280 }, kind === "video" ? { seconds: String(shot.durationSeconds) } : {});
                node.title = `镜头 ${shot.shotNumber} ${kind === "image" ? "图片" : "视频"}`;
                const references = [...new Set([...storyboard.referenceNodeIds, ...shot.assetBindings.map(binding => binding.nodeId)])].filter(id => current.nodes.some(item => item.id === id && (item.type === CanvasNodeType.Text || item.type === CanvasNodeType.Image || kind === "video" && (item.type === CanvasNodeType.Video || item.type === CanvasNodeType.Audio))));
                return { ...current, nodes: [...current.nodes.map(item => item.id === sourceId ? { ...item, metadata: { ...item.metadata, storyboard: { ...storyboard, rows: storyboard.rows.map(value => value.id === rowId ? { ...value, [kind === "image" ? "imageNodeId" : "videoNodeId"]: node.id } : value) } } } : item), node], connections: [...(current.connections || []), ...references.map(fromNodeId => ({ id: crypto.randomUUID(), fromNodeId, toNodeId: node.id }))] };
            });
        } catch (cause) { setError(cause instanceof Error ? cause.message : "无法创建镜头节点。"); }
    };
    const expandWorkflow = (nodeId: string) => {
        try { update(current => expandTeamCanvasWorkflow(current, nodeId, generatedNode)); }
        catch (cause) { setError(cause instanceof Error ? cause.message : "无法展开工作流。"); }
    };
    const addImage = () => {
        const asset = assets.find(item => item.id === imageAsset && item.kind === "image" && item.data?.storageKey?.startsWith("resource:"));
        if (!asset?.data?.storageKey) return;
        update(current => {
            const index = current.nodes.length;
            const node = createCanvasNode(CanvasNodeType.Image, { x: 180 + (index % 4) * 300, y: 180 + Math.floor(index / 4) * 220 }, { status: "success", storageKey: asset.data!.storageKey, assetId: asset.id, naturalWidth: asset.data?.width, naturalHeight: asset.data?.height, mimeType: asset.data?.mimeType });
            return { ...current, nodes: [...current.nodes, { ...node, id: crypto.randomUUID(), title: asset.title || node.title }] };
        });
        setImageAsset(undefined);
    };
    const addMedia = () => {
        const asset = assets.find(item => item.id === mediaAsset && (item.kind === "video" || item.kind === "audio") && item.data?.storageKey?.startsWith("resource:"));
        if (!asset?.data?.storageKey) return;
        update(current => {
            const index = current.nodes.length;
            const type = asset.kind === "video" ? CanvasNodeType.Video : CanvasNodeType.Audio;
            const node = createCanvasNode(type, { x: 180 + (index % 4) * 300, y: 180 + Math.floor(index / 4) * 220 }, { status: "success", storageKey: asset.data!.storageKey, assetId: asset.id, naturalWidth: asset.data?.width, naturalHeight: asset.data?.height, mimeType: asset.data?.mimeType });
            return { ...current, nodes: [...current.nodes, { ...node, id: crypto.randomUUID(), title: asset.title || node.title }] };
        });
        setMediaAsset(undefined);
    };
    const submitIntent = async (intent: GenerationIntent, replaying = false) => {
        let points: number;
        let receiptTasks: { taskId: string; nodeId: string }[];
        try {
            if (intent.kind === "batch") {
                const result = await submitTeamGenerationBatch(auth.session, intent.request);
                const count = intent.request.items.reduce((sum, item) => sum + item.count, 0);
                if (!result || result.points !== intent.points || typeof result.replayed !== "boolean" ||
                    !Array.isArray(result.charges) || result.charges.length !== count ||
                    result.charges.some(charge => !charge || charge.canvasId !== id || typeof charge.taskId !== "string" || !charge.taskId || typeof charge.nodeId !== "string" || !charge.nodeId)) {
                    throw new Error("批量生成回执不完整。");
                }
                receiptTasks = result.charges.map(charge => ({ taskId: charge.taskId, nodeId: charge.nodeId }));
                if (new Set(receiptTasks.map(task => task.taskId)).size !== count || new Set(receiptTasks.map(task => task.nodeId)).size !== count) throw new Error("批量生成回执不完整。");
                if (intent.expectedItems?.some(item => {
                    const charge = result.charges.find(candidate => candidate.nodeId === item.nodeId) as (typeof result.charges[number] & { kind?: string; modelKey?: string }) | undefined;
                    return !charge || !charge.id || charge.memberId !== auth.member.id || charge.points !== item.points || charge.kind !== item.kind || charge.modelKey !== item.modelKey;
                })) throw new Error("批量生成回执与报价不一致。");
                points = result.points;
            } else {
                const result = await submitTeamGeneration(auth.session, intent.request);
                const charge = result?.charge;
                if (!charge || typeof result.replayed !== "boolean" || charge.points !== intent.points || charge.canvasId !== id || charge.nodeId !== intent.request.nodeId || typeof charge.taskId !== "string" || !charge.taskId) throw new Error("生成回执不完整。");
                receiptTasks = [{ taskId: charge.taskId, nodeId: charge.nodeId }];
                points = charge.points;
            }
        } catch (cause) {
            const changed = cause instanceof ApiError && cause.status === 409 && cause.reason === "team_generation_changed";
            if (changed || (!replaying && cause instanceof ApiError && cause.status === 400)) {
                try {
                    // Admission checks for an existing receipt before revision conflicts.
                    const current = changed ? canvasDraft(await teamCanvas(auth.session, id)) : undefined;
                    if (!mounted.current) return;
                    await drafts.removeItem(intentKey);
                    if (!mounted.current) return;
                    const hasLocalChanges = dirtyRef.current;
                    if (current) {
                        if (hasLocalChanges) { setLatest(current); setConflict(true); }
                        else { adoptRemote(current); setLatest(undefined); setConflict(false); }
                    }
                    setPending(undefined);
                    setError(changed ? (hasLocalChanges ? "原生成操作未受理；请先核对本地草稿与最新画布。" : "原生成操作未受理，画布已刷新；请核对画布后重新报价。") : cause.message);
                } catch (failure) {
                    if (failure instanceof ApiError && failure.status === 401) onExpired();
                    else setError("生成操作记录尚未清理或画布刷新失败，请使用“核对生成”重试；不要重复提交。");
                }
            } else if (cause instanceof ApiError && cause.status === 401) onExpired();
            else setError("生成结果尚未确认，请使用“核对生成”查看原操作，不要重复提交。");
            return;
        }
        try {
            const current = canvasDraft(await teamCanvas(auth.session, id));
            if (receiptTasks.some(task => !current.nodes.some(node => node.id === task.nodeId && node.metadata?.taskId === task.taskId))) throw new Error("生成结果尚未同步到画布。");
            if (!mounted.current) return;
            await drafts.removeItem(intentKey);
            if (!mounted.current) return;
            setPending(undefined); adoptRemote(current); setError("");
            setNotice(intent.kind === "batch" ? `生成任务已提交，共 ${points} 积分；请查看各任务状态。` : `生成任务已提交，预留 ${points} 积分。`);
        } catch (cause) {
            if (cause instanceof ApiError && cause.status === 401) onExpired();
            else setError("生成结果尚未确认，请使用“核对生成”查看原操作，不要重复提交。");
        }
    };
    const retryGeneration = async () => {
        if (!pending || action.current) return;
        action.current = true; setBusy(true); setError("");
        try { await submitIntent(pending, true); } finally { action.current = false; setBusy(false); }
    };
    const generateMedia = async (nodeId: string) => {
        if (!draftRef.current || dirtyRef.current || action.current || conflict || pending || intentInvalid) return;
        action.current = true; setBusy(true); setError(""); setNotice("");
        try {
            await requireNoPendingText();
            const quote = await quoteTeamGeneration(auth.session, id, nodeId);
            if (quote.canvasRevision !== draftRef.current.revision) throw new Error("画布已变化，请重新打开画布后确认生成。");
            const selectedMetadata = draftRef.current.nodes.find(node => node.id === nodeId)?.metadata;
            const template = selectedMetadata?.promptTemplateOperation === PromptTemplateOperation.StoryboardFirstFrame;
            const hasCompiledPrompt = quote.promptFingerprint !== undefined || quote.effectivePrompt !== undefined;
            const authoredPrompt = selectedMetadata?.composerContent || selectedMetadata?.prompt || "";
            if (((template || /@\[skill:/u.test(authoredPrompt)) && !hasCompiledPrompt) || (hasCompiledPrompt && (!quote.promptFingerprint || !/^[a-f0-9]{64}$/u.test(quote.promptFingerprint) || typeof quote.effectivePrompt !== "string" || !quote.effectivePrompt.trim() || new TextEncoder().encode(quote.effectivePrompt).length > 1 << 20))) throw new Error("提示词尚未确认，请重新报价。");
            const emotion = Boolean(selectedMetadata?.emotionEdit);
            if (emotion ? !quote.emotionSourceSha256 || !/^[a-f0-9]{64}$/.test(quote.emotionSourceSha256) : quote.emotionSourceSha256 !== undefined) throw new Error("表情原图尚未确认，请重新报价。");
            const references = [[quote.pricing.referenceImages || 0, "张图片"], [quote.pricing.referenceVideos || 0, "个参考视频"], [quote.pricing.referenceAudios || 0, "个参考音频"]].map(([count, label]) => count ? `${count} ${label}` : "").filter(Boolean).join("，");
            const frameSummary = teamVideoFrameSummary(quote, draftRef.current.nodes);
            const referenceOrder = (quote.referenceNodeIds || []).map((referenceId, index) => `${index + 1}. ${draftRef.current?.nodes.find(node => node.id === referenceId)?.title || "未命名素材"}`).join("、");
            const image = quote.pricing.kind === "image";
            const audio = quote.pricing.kind === "audio";
            const imageOptions = [quote.pricing.hasMask ? `局部重绘，蒙版：${draftRef.current?.nodes.find(node => node.id === quote.maskNodeId)?.title || "未命名蒙版"}` : "", quote.pricing.transparentBackground ? "透明背景" : ""].filter(Boolean).join("，");
            const summary = image ? `本次生成将预留 ${quote.pricing.points} 积分（${quote.pricing.size}，${quote.pricing.quality}，1 张${quote.pricing.referenceImages ? `，${quote.pricing.referenceImages} 张参考图${referenceOrder ? `：${referenceOrder}` : ""}` : "，无参考图"}${imageOptions ? `，${imageOptions}` : ""}）。` : audio ? `本次生成将预留 ${quote.pricing.points} 积分（${quote.pricing.textCharacters} 字符，按 Unicode 码点计数；音色 ${quote.pricing.audioVoice}，${quote.pricing.audioFormat}，语速 ${quote.pricing.audioSpeed || "1"}，音高 ${quote.pricing.audioPitch || "0"}，音量 ${quote.pricing.audioVolume || "1"}，${quote.pricing.referenceAudios || 0} 个参考音频${referenceOrder ? `：${referenceOrder}` : ""}）。` : `本次生成将预留 ${quote.pricing.points} 积分（${quote.pricing.durationMs / 1000} 秒，${quote.pricing.resolution}，${quote.pricing.aspectRatio || "16:9"}，${quote.pricing.generateAudio ? "生成声音" : "无声音"}${references ? `，${references}` : ""}${frameSummary ? `，${frameSummary}` : ""}）。`;
            modal.confirm({
                title: image ? "确认生成图片？" : audio ? "确认生成配音？" : "确认生成视频？",
                content: withTeamAvailablePoints(quote.effectivePrompt ? <div>{summary}<details><summary>查看实际发送的提示词</summary><pre style={{ whiteSpace: "pre-wrap", overflowWrap: "anywhere", maxHeight: 240, overflowY: "auto" }}>{quote.effectivePrompt}</pre></details></div> : summary, quote.pricing.points, auth.session),
                okText: "确认生成", cancelText: "取消",
                onCancel: () => { action.current = false; setBusy(false); },
                onOk: async () => {
                    const intent: GenerationIntent = { request: { operationId: crypto.randomUUID(), canvasId: quote.canvasId, nodeId: quote.nodeId, canvasRevision: quote.canvasRevision, configRevision: quote.configRevision, rateRevision: quote.pricing.rateRevision, ...(quote.emotionSourceSha256 ? { emotionSourceSha256: quote.emotionSourceSha256 } : {}), ...(quote.promptFingerprint ? { promptFingerprint: quote.promptFingerprint } : {}) }, points: quote.pricing.points };
                    try {
                        await requireNoPendingText();
                        await drafts.setItem(intentKey, intent);
                        setPending(intent);
                        await submitIntent(intent);
                    } catch (cause) { setError(cause instanceof Error ? cause.message : "无法保存生成操作记录，未提交生成。请检查本地存储。"); }
                    finally { action.current = false; setBusy(false); }
                },
            });
        } catch (cause) {
            if (cause instanceof ApiError && cause.status === 401) onExpired();
            else setError(cause instanceof Error ? cause.message : "积分报价失败。");
            action.current = false; setBusy(false);
        }
    };
    const openBatch = (ids: string[]) => {
        if (!batchAvailable || !editable || !draftRef.current || dirtyRef.current || action.current || conflict || pending || intentInvalid) return;
        const nodes = draftRef.current.nodes.filter(node => ids.includes(node.id));
        if (!nodes.length || nodes.length !== ids.length || nodes.length > MAX_TEAM_BATCH_RESULTS ||
            nodes.some(node => ![CanvasNodeType.Image, CanvasNodeType.Video, CanvasNodeType.Audio].includes(node.type as CanvasNodeType) || node.metadata?.taskId || node.metadata?.storageKey)) {
            setError("请选择最多 24 个尚未生成的图片、视频或配音节点。");
            return;
        }
        if (nodes.some(node => {
            if (node.type !== CanvasNodeType.Video) return false;
            const model = videoModels?.find(item => item.modelKey === node.metadata?.model);
            const fixed = teamFixedVideoAudio(model);
            return !model || (fixed !== undefined && (parseVideoBoolean(node.metadata?.generateAudio) === true) !== fixed);
        })) {
            setError("请先核对视频模型及声音设置，保存后再批量生成。");
            return;
        }
        action.current = true; setBusy(true); setError(""); setNotice(""); setBatchNodes(nodes);
    };
    const closeBatch = () => { setBatchNodes(undefined); action.current = false; setBusy(false); };
    const statusFor = (node: CanvasNodeData) => {
        const taskId = node.metadata?.taskId;
        if (!taskId || unavailableTasks.includes(taskId)) return;
        return teamStatusForNode({ auth, canvasId: id }, node, taskStatuses[taskId]);
    };
    const acceptTaskAction = (taskId: string, result: TeamGenerationStatus) => {
        const expected = taskStatuses[taskId]?.charge;
        const node = draftRef.current?.nodes.find((candidate) => candidate.id === expected?.nodeId);
        const confirmed = teamStatusForNode({ auth, canvasId: id }, node, result);
        if (!expected || !confirmed || confirmed.charge.id !== expected.id || confirmed.charge.memberId !== expected.memberId
            || confirmed.charge.kind !== expected.kind || confirmed.charge.taskId !== taskId) throw new Error("团队任务回执不匹配");
        setTaskStatuses(current => ({ ...current, [taskId]: confirmed }));
    };
    const cancelGeneration = (taskId: string) => {
        if (action.current) return;
        modal.confirm({
            title: "取消生成？",
            content: "任务发送后取消，预留积分仍可能结算，最终结果会根据任务状态核对。",
            okText: "取消生成", cancelText: "继续生成",
            onOk: async () => {
                if (action.current) return;
                action.current = true; setBusy(true); setError(""); setNotice("");
                try {
                    const result = await cancelTeamGeneration(auth.session, taskId);
                    acceptTaskAction(taskId, result);
                    setNotice(cancellationNotice(result));
                } catch (cause) {
                    if (cause instanceof ApiError && cause.status === 401) onExpired();
                    else setError("取消结果暂未确认，请刷新任务状态后再操作。");
                } finally { action.current = false; setBusy(false); refreshTask(taskId); }
            },
        });
    };
    const recoverDelivery = (taskId: string) => {
        if (action.current) return;
        const status = taskStatuses[taskId];
        const originalMedia = status ? isTeamOriginalMediaRecovery(status) : false;
        modal.confirm({
            title: "继续取回原结果？",
            content: originalMedia ? "将核对上次任务；如服务端未收到原请求，会使用原操作编号和参数继续处理，不再预留一笔积分。" : "只尝试保存原任务已生成的结果，不会创建新的生成任务。",
            okText: "继续取回", cancelText: "暂不取回",
            onOk: async () => {
                if (action.current) return;
                action.current = true; setBusy(true); setError(""); setNotice("");
                try {
                    const result = originalMedia ? await recoverTeamOriginalMedia(auth.session, taskId) : await recoverTeamDelivery(auth.session, taskId);
                    refreshTask(taskId);
                    acceptTaskAction(taskId, result);
                    setNotice(result.outcome?.phase === "ready" ? "原结果已保存，正在同步画布。" : "已尝试取回原结果，请稍后核对状态。");
                } catch (cause) {
                    if (cause instanceof ApiError && cause.status === 401) onExpired();
                    else setError("原结果取回状态未确认，请稍后查询原任务。");
                } finally { action.current = false; setBusy(false); }
            },
        });
    };
    const changeNode = (nodeId: string, change: (node: CanvasNodeData) => CanvasNodeData) => update(current => ({ ...current, nodes: current.nodes.map(node => node.id === nodeId ? change(node) : node) }));
    const changeReferences = (nodeId: string, selected: string[], type: CanvasNodeType.Image | CanvasNodeType.Video | CanvasNodeType.Audio) => update(current => {
        const mediaIds = new Set(current.nodes.filter(node => node.type === type && node.id !== nodeId).map(node => node.id));
        const currentConnections = current.connections || [];
        const oldConnections = currentConnections.filter(connection => connection.toNodeId === nodeId && mediaIds.has(connection.fromNodeId));
        const remaining = currentConnections.filter(connection => connection.toNodeId !== nodeId || !mediaIds.has(connection.fromNodeId));
        const references = selected.map(fromNodeId => oldConnections.find(connection => connection.fromNodeId === fromNodeId) || { id: crypto.randomUUID(), fromNodeId, toNodeId: nodeId });
        return { ...current, connections: [...remaining, ...references] };
    });
    const copyAudio = (nodeId: string) => update(current => {
        const source = current.nodes.find(node => node.id === nodeId && node.type === CanvasNodeType.Audio);
        if (!source) return current;
        const metadata = source.metadata;
        const id = crypto.randomUUID();
        const node = createCanvasNode(CanvasNodeType.Audio, { x: (source.position?.x || 0) + 300, y: source.position?.y || 0 }, { status: "idle", model: metadata?.model, prompt: metadata?.prompt, composerContent: metadata?.composerContent, audioVoice: metadata?.audioVoice, audioFormat: metadata?.audioFormat, audioSpeed: metadata?.audioSpeed || "1", audioPitch: metadata?.audioPitch, audioVolume: metadata?.audioVolume });
        const audioIds = new Set(current.nodes.filter(item => item.id !== nodeId && item.type === CanvasNodeType.Audio).map(item => item.id));
        const references = (current.connections || []).filter(connection => connection.toNodeId === nodeId && audioIds.has(connection.fromNodeId)).map(connection => ({ id: crypto.randomUUID(), fromNodeId: connection.fromNodeId, toNodeId: id }));
        return { ...current, nodes: [...current.nodes, { ...node, id, title: `${source.title || "配音"} 副本` }], connections: [...(current.connections || []), ...references] };
    });
    const copyImage = (nodeId: string) => update(current => {
        const source = current.nodes.find(node => node.id === nodeId && node.type === CanvasNodeType.Image);
        if (!source) return current;
        const metadata = source.metadata;
        const id = crypto.randomUUID();
        const node = createCanvasNode(CanvasNodeType.Image, { x: (source.position?.x || 0) + 300, y: source.position?.y || 0 }, { status: "idle", model: metadata?.model, prompt: metadata?.prompt, composerContent: metadata?.composerContent, size: metadata?.size, quality: metadata?.quality, count: 1, imageMaskNodeId: metadata?.imageMaskNodeId, transparentBackground: metadata?.transparentBackground });
        const imageIds = new Set(current.nodes.filter(item => item.id !== nodeId && item.type === CanvasNodeType.Image).map(item => item.id));
        const references = (current.connections || []).filter(connection => connection.toNodeId === nodeId && imageIds.has(connection.fromNodeId)).map(connection => ({ id: crypto.randomUUID(), fromNodeId: connection.fromNodeId, toNodeId: id }));
        return { ...current, nodes: [...current.nodes, { ...node, id, title: `${source.title || "图片"} 副本` }], connections: [...(current.connections || []), ...references] };
    });
    const copyVideo = (nodeId: string) => update(current => {
        const source = current.nodes.find(node => node.id === nodeId && node.type === CanvasNodeType.Video);
        if (!source) return current;
        const id = crypto.randomUUID();
        const metadata = source.metadata;
        const model = videoModels?.find((item) => item.modelKey === metadata?.model);
        const rate = rates.find((item) => item.modelKey === metadata?.model && isVideoResolutionMatch(item.resolution, metadata?.vquality));
        const node = createCanvasNode(CanvasNodeType.Video, { x: (source.position?.x || 0) + 300, y: source.position?.y || 0 }, { status: "idle", model: metadata?.model, prompt: metadata?.prompt, composerContent: metadata?.composerContent, size: metadata?.size, seconds: metadata?.seconds, vquality: metadata?.vquality, generateAudio: teamVideoAudioSetting(model, rate, metadata?.generateAudio) });
        const mediaIds = new Set(current.nodes.filter(item => item.id !== nodeId && (item.type === CanvasNodeType.Image || item.type === CanvasNodeType.Video || item.type === CanvasNodeType.Audio)).map(item => item.id));
        const references = (current.connections || []).filter(connection => connection.toNodeId === nodeId && mediaIds.has(connection.fromNodeId)).map(connection => ({ id: crypto.randomUUID(), fromNodeId: connection.fromNodeId, toNodeId: id }));
        return { ...current, nodes: [...current.nodes, { ...node, id, title: `${source.title || "视频"} 副本` }], connections: [...(current.connections || []), ...references] };
    });
    const canManage = (node: CanvasNodeData) => {
        if (!node.metadata?.taskId) return !node.metadata?.reusableWorkflow?.intent && !["queued", "running"].includes(node.metadata?.reusableWorkflow?.run?.status || "");
        const status = statusFor(node);
        return Boolean(status && status.charge.status !== "reserved" && (status.outcome?.phase === "ready" || (status.outcome?.phase === "failed" && (status.outcome.regenerate === "allowed" || status.outcome.regenerate === "confirm"))));
    };
    const checkManageable = (ids: string[]) => {
        if ((draftRef.current?.nodes || []).some(node => ids.includes(node.id) && !canManage(node))) { setError("所选节点仍有生成任务或积分待核对，暂不能复制或删除。"); return false; }
        return true;
    };
    const removeNodes = (ids: string[]) => {
        if (!ids.length || !checkManageable(ids)) return;
        modal.confirm({
            title: ids.length > 1 ? `删除 ${ids.length} 个节点？` : "删除节点？",
            content: "节点和相关连线会从画布移除，已保存的团队素材会保留。",
            okText: "删除节点", cancelText: "取消",
            onOk: () => { if (checkManageable(ids)) { update(current => deleteTeamCanvasNodes(current, new Set(ids))); setSelectedIds([]); } },
        });
    };
    const duplicateSelection = () => {
        if (!selectedIds.length || !checkManageable(selectedIds)) return;
        update(current => {
            const next = duplicateTeamCanvasNodes(current, new Set(selectedIds));
            setSelectedIds(next.nodes.slice(current.nodes.length).map(node => node.id));
            return next;
        });
    };
    const connect = (from: string, to: string) => {
        try { update(current => connectTeamCanvas(current, from, to)); } catch (cause) { setError(cause instanceof Error ? cause.message : "无法创建连线。"); }
    };
    const controlsDisabled = busy || Boolean(pending) || intentInvalid;
    const rateOptions = rates.map(rate => ({ value: JSON.stringify([rate.modelKey, rate.resolution]), label: `${rate.modelKey} · ${rate.resolution} · ${rate.pointsPerSecond} 积分/秒` }));
    const imageRateOptions = imageRates.map(rate => ({ value: JSON.stringify([rate.modelKey, rate.size, rate.quality]), label: `${rate.modelKey} · ${rate.size} · ${rate.quality}` }));
    const audioRateOptions = audioRates.map(rate => ({ value: JSON.stringify([rate.modelKey, rate.voice, rate.format]), label: `${rate.modelKey} · ${rate.voice} · ${rate.format} · ${rate.pointsPerThousand} 积分/千字符` }));
    const workflowModels = { image: [...new Set(imageRates.map(rate => rate.modelKey))].map(value => ({ value, label: value })), video: [...new Set(rates.map(rate => rate.modelKey))].map(value => ({ value, label: value })), audio: [...new Set(audioRates.map(rate => rate.modelKey))].map(value => ({ value, label: value })) };

    return <main className="team-member-page" onKeyDown={event => {
        if (!editable || controlsDisabled || (event.target instanceof Element && event.target.closest('input,textarea,select,[contenteditable="true"],[role="combobox"],.ant-modal,.ant-dropdown,.ant-popover,.ant-select-dropdown,svg'))) return;
        const modifier = event.ctrlKey || event.metaKey;
        if (modifier && event.key.toLowerCase() === "z") { event.preventDefault(); historyStep(event.shiftKey ? "future" : "past"); }
        else if (modifier && event.key.toLowerCase() === "y") { event.preventDefault(); historyStep("future"); }
        else if (modifier && event.key.toLowerCase() === "a") { event.preventDefault(); setSelectedIds((draftRef.current?.nodes || []).map(node => node.id)); }
        else if (modifier && event.key.toLowerCase() === "d") { event.preventDefault(); duplicateSelection(); }
        else if ((event.key === "Delete" || event.key === "Backspace") && selectedIds.length) { event.preventDefault(); removeNodes(selectedIds); }
    }}>
        <header className="team-member-header"><div><div className="team-member-brand">DXTV <span>团队画布</span></div><p className="team-member-muted">{auth.member.displayName} · {editable ? "可编辑" : "只读"}</p></div><Button disabled={busy || localStatus === "saving"} onClick={close}>返回团队</Button></header>
        <div className="team-member-content">
            <Alert type="info" showIcon title={editable ? "可使用团队素材并生成图片、视频和配音；团队成员保存后自动同步。" : "当前为只读模式，团队成员保存后自动同步。"} />
            {pending ? <Alert type="warning" showIcon title={`上次生成结果待确认（${pending.points} 积分），请核对原操作。`} action={<Button disabled={busy} onClick={() => void retryGeneration()}>核对生成</Button>} /> : null}
            {error ? <Alert type="error" showIcon title={error} /> : null}
            {notice ? <Alert type={typeof notice === "string" ? "success" : "info"} showIcon title={typeof notice === "string" ? notice : notice.text} /> : null}
            {!draft && !error ? <p className="team-member-muted">正在读取画布；如果同一账号已在其他标签页打开，请先关闭那个页面。</p> : null}
            {conflict ? <Alert type="warning" showIcon title="有其他成员保存了新版本，本地草稿未被覆盖。" description={<div className="team-member-form">{latest ? <><span>最新画布：{latest.title || "未命名"}，版本 {latest.revision}；本地草稿基于版本 {draft?.revision}。</span><details><summary>查看最新文字内容</summary>{latest.nodes.filter(node => node.type === CanvasNodeType.Text).map(node => <div key={node.id}><strong>{node.title}</strong><p className="team-member-text">{node.metadata?.content || ""}</p></div>)}</details></> : <span>最新版本暂时无法读取。</span>}<Button disabled={busy || localStatus === "saving"} onClick={useLatest}>放弃草稿并加载最新</Button></div>} /> : null}
            {draft ? <section className="team-member-card team-member-form">
                <label>画布名称<Input aria-label="画布名称" value={draft.title} disabled={!editable || controlsDisabled} onChange={event => update(current => ({ ...current, title: event.target.value }))} /></label>
                {editable ? <div className="team-member-actions" role="toolbar" aria-label="团队画布编辑操作"><Button disabled={controlsDisabled || !history.current.past.length} onClick={() => historyStep("past")}>撤销</Button><Button disabled={controlsDisabled || !history.current.future.length} onClick={() => historyStep("future")}>重做</Button><Button disabled={controlsDisabled || !draft.nodes.length} onClick={() => setSelectedIds(draft.nodes.map(node => node.id))}>全选节点</Button><Button disabled={controlsDisabled || !selectedIds.length} onClick={() => setSelectedIds([])}>取消选择</Button><span className="team-member-muted">已选择 {selectedIds.length} 个节点</span>{batchAvailable ? <Button disabled={controlsDisabled || dirty || conflict || !selectedIds.length} onClick={() => openBatch(selectedIds)}>生成所选节点</Button> : null}<Button disabled={controlsDisabled || !selectedIds.length} onClick={duplicateSelection}>复制所选节点</Button><Button disabled={controlsDisabled || !selectedIds.length} onClick={() => removeNodes(selectedIds)}>删除所选节点</Button></div> : null}
                <div className="team-member-actions"><span className="team-member-muted">版本 {draft.revision} · {dirty ? localStatus === "saving" ? "正在保存本地草稿" : localStatus === "error" ? "本地草稿保存失败" : "本地草稿已保存" : "无未保存修改"}</span>{editable ? <><Button disabled={controlsDisabled} onClick={() => addText()}>添加文字节点</Button><Button disabled={controlsDisabled} onClick={() => addStructured(CanvasNodeType.Script)}>添加分镜节点</Button><Button disabled={controlsDisabled} onClick={() => addStructured(CanvasNodeType.Workflow)}>添加工作流节点</Button><Button disabled={controlsDisabled} onClick={() => addGenerated(CanvasNodeType.Image)}>添加生成图片节点</Button><Button disabled={controlsDisabled} onClick={() => addGenerated(CanvasNodeType.Audio)}>添加配音节点</Button><Button disabled={controlsDisabled} onClick={() => addGenerated(CanvasNodeType.Video)}>添加视频节点</Button><Button type="primary" loading={busy} disabled={controlsDisabled || !dirty || conflict || localStatus === "saving"} onClick={() => void save()}>保存画布</Button></> : null}</div>
                {editable ? <div className="team-member-actions"><Select aria-label="选择团队文字" className="team-member-group-name" value={textAsset} placeholder="选择团队文字素材" options={assets.filter(asset => asset.kind === "text").map(asset => ({ value: asset.id, label: asset.title || "未命名文字" }))} disabled={controlsDisabled} onChange={setTextAsset} /><Button disabled={controlsDisabled || !textAsset} onClick={addTextAsset}>添加文字素材</Button><Select aria-label="选择团队图片" className="team-member-group-name" value={imageAsset} placeholder="选择团队图片素材" options={assets.filter(asset => asset.kind === "image" && asset.data?.storageKey?.startsWith("resource:")).map(asset => ({ value: asset.id, label: asset.title || "未命名图片" }))} disabled={controlsDisabled} onChange={setImageAsset} /><Button disabled={controlsDisabled || !imageAsset} onClick={addImage}>添加图片节点</Button><Select aria-label="选择团队音视频" className="team-member-group-name" value={mediaAsset} placeholder="选择团队音视频素材" options={assets.filter(asset => (asset.kind === "video" || asset.kind === "audio") && asset.data?.storageKey?.startsWith("resource:")).map(asset => ({ value: asset.id, label: asset.title || "未命名素材" }))} disabled={controlsDisabled} onChange={setMediaAsset} /><Button disabled={controlsDisabled || !mediaAsset} onClick={addMedia}>添加音视频节点</Button><Button disabled={controlsDisabled} loading={assetsLoading} onClick={() => setAssetRefresh(value => value + 1)}>刷新团队素材</Button></div> : null}
                {assetsError ? <Alert type="warning" showIcon title={assetsError} /> : null}
                <TeamCanvasBoard session={auth.session} onExpired={onExpired} nodes={draft.nodes} connections={draft.connections || []} editable={editable && !controlsDisabled} selectedIds={selectedIds} onSelection={setSelectedIds} onMove={positions => update(current => moveTeamCanvasNodes(current, positions))} onConnect={connect} onDisconnect={connectionId => update(current => ({ ...current, connections: (current.connections || []).filter(edge => edge.id !== connectionId) }))} onInspect={nodeId => nodeElements.current.get(nodeId)?.scrollIntoView({ behavior: "smooth", block: "center" })} />
                {!draft.nodes.length ? <p className="team-member-muted">画布中暂无节点</p> : draft.nodes.map(node => {
                    const isText = node.type === CanvasNodeType.Text;
                    const isImage = node.type === CanvasNodeType.Image;
                    const isVideo = node.type === CanvasNodeType.Video;
                    const isAudio = node.type === CanvasNodeType.Audio;
                    const isStructured = node.type === CanvasNodeType.Script || Boolean(node.metadata?.reusableWorkflow);
                    const images = draft.nodes.filter(item => item.id !== node.id && item.type === CanvasNodeType.Image && item.metadata?.storageKey?.startsWith("resource:"));
                    const videos = draft.nodes.filter(item => item.id !== node.id && item.type === CanvasNodeType.Video && item.metadata?.storageKey?.startsWith("resource:"));
                    const audios = draft.nodes.filter(item => item.type === CanvasNodeType.Audio && item.metadata?.storageKey?.startsWith("resource:"));
                    const referencesFor = (items: CanvasNodeData[]) => (draft.connections || []).filter(connection => connection.toNodeId === node.id && items.some(item => item.id === connection.fromNodeId)).map(connection => connection.fromNodeId);
                    const references = referencesFor(images), videoReferences = referencesFor(videos), audioReferences = referencesFor(audios);
                    const rate = rates.find(item => item.modelKey === node.metadata?.model && item.resolution === node.metadata?.vquality);
                    const aspectRatio = node.metadata?.size || "16:9";
                    const aspectUnpriced = aspectRatio !== "16:9" && (aspectRatio !== "9:16" || !rate?.allowPortrait);
                    const generateAudio = parseVideoBoolean(node.metadata?.generateAudio) === true;
                    const videoModel = videoModels?.find(item => item.modelKey === node.metadata?.model);
                    const fixedAudio = teamFixedVideoAudio(videoModel);
                    const audioMismatch = fixedAudio !== undefined && generateAudio !== fixedAudio;
                    const hasReferences = references.length > 0 || videoReferences.length > 0 || audioReferences.length > 0;
                    const referenceRate = rate?.referenceRates?.find(item => !item.frameRoles && !item.operation && item.referenceImages === references.length && item.referenceVideos === videoReferences.length && item.referenceAudios === audioReferences.length && item.generateAudio === generateAudio);
                    const audioUnpriced = generateAudio && (hasReferences ? !referenceRate : !rate?.allowGenerateAudio);
                    const referenceUnpriced = hasReferences && !referenceRate && ((references.length > 0 && !rate?.allowImageReferences) || (videoReferences.length > 0 && !rate?.allowVideoReferences) || (audioReferences.length > 0 && !rate?.allowAudioReferences));
                    const soundAvailable = rate?.allowGenerateAudio || rate?.referenceRates?.some(item => !item.frameRoles && !item.operation && item.generateAudio);
                    const taskId = node.metadata?.taskId;
                    const status = statusFor(node);
                    const canManageTask = Boolean(editable && status && status.charge.memberId === auth.member.id);
                    const unavailable = Boolean(taskId && !status && (unavailableTasks.includes(taskId) || taskStatuses[taskId]));
                    const canRecover = Boolean(canManageTask && status?.outcome?.phase === "retrievable" && ((status.taskStatus === "succeeded" && status.outcome.reason === "delivery_pending") || (isVideo && status.charge.kind === "video" && ["reserved", "settled"].includes(status.charge.status) && status.taskStatus === "failed" && status.outcome.reason === "provider_result_pending")));
                    const canCopy = Boolean(status && status.charge.status !== "reserved" && (status.outcome?.phase === "ready" || (status.outcome?.phase === "failed" && (status.outcome.regenerate === "allowed" || status.outcome.regenerate === "confirm"))));
                    const canManageNode = (isText || isImage || isVideo || isAudio || node.type === CanvasNodeType.Script || node.type === CanvasNodeType.Workflow || node.type === CanvasNodeType.WorkflowControl) && canManage(node);
                    const canEditVideo = editable && !controlsDisabled && !taskId && !node.metadata?.storageKey;
                    const canEditImage = editable && !controlsDisabled && !taskId && !node.metadata?.storageKey;
                    const canEditAudio = editable && !controlsDisabled && !taskId && !node.metadata?.storageKey;
                    const rateValue = JSON.stringify([node.metadata?.model || "", node.metadata?.vquality || ""]);
                    const imageRateValue = JSON.stringify([node.metadata?.model || "", node.metadata?.size || "", node.metadata?.quality || ""]);
                    const imageRate = imageRates.find(item => JSON.stringify([item.modelKey, item.size, item.quality]) === imageRateValue);
                    const maskNodeId = node.metadata?.imageMaskNodeId || "";
                    const transparentBackground = String(node.metadata?.transparentBackground) === "true";
                    const imagePrice = maskNodeId || transparentBackground ? imageRate?.advancedRates?.find(variant => variant.referenceImages === references.length && variant.hasMask === Boolean(maskNodeId) && variant.transparentBackground === transparentBackground)?.pointsPerImage : references.length === 0 ? imageRate?.pointsPerImage : references.length === 1 ? imageRate?.allowReferenceImage ? imageRate.pointsPerImage : undefined : imageRate?.referenceRates?.find(reference => reference.referenceImages === references.length)?.pointsPerImage;
                    const audioRateValue = JSON.stringify([node.metadata?.model || "", node.metadata?.audioVoice || "", node.metadata?.audioFormat || ""]);
                    const audioRate = audioRates.find(item => JSON.stringify([item.modelKey, item.voice, item.format]) === audioRateValue);
                    const audioPrice = teamAudioPointsPerThousand(node, audioRate, audioReferences.length);
                    return <article className="team-member-node" key={node.id} ref={element => { if (element) nodeElements.current.set(node.id, element); else nodeElements.current.delete(node.id); }}>
                        {editable ? <Checkbox aria-label={`选择节点 ${node.id}`} checked={selectedIds.includes(node.id)} disabled={controlsDisabled} onChange={event => setSelectedIds(ids => event.target.checked ? [...new Set([...ids, node.id])] : ids.filter(id => id !== node.id))}>选择节点</Checkbox> : null}
                        <label>节点名称<Input aria-label={`节点名称 ${node.id}`} value={node.title} disabled={!editable || controlsDisabled || !canManageNode} onChange={event => changeNode(node.id, current => ({ ...current, title: event.target.value }))} /></label>
                        {isText ? <label>文字内容<Input.TextArea aria-label={`文字内容 ${node.id}`} rows={4} value={node.metadata?.content || ""} readOnly={!editable} disabled={controlsDisabled} onChange={event => changeNode(node.id, current => ({ ...current, metadata: { ...current.metadata, content: event.target.value } }))} /></label> : null}
                        {isStructured ? <TeamStructuredNodeEditor node={node} nodes={draft.nodes} disabled={!editable || controlsDisabled || !canManageNode} models={workflowModels} onMetadata={metadata => update(current => reconcileTeamStoryboardDraft(current, { ...current, nodes: current.nodes.map(item => item.id === node.id ? { ...item, metadata } : item) }))} onMaterializeShot={(rowId, kind) => materializeShot(node.id, rowId, kind)} onExpandWorkflow={() => expandWorkflow(node.id)} /> : null}
                        {isImage && node.metadata?.storageKey ? <TeamImagePreview session={auth.session} storageKey={node.metadata.storageKey} onExpired={onExpired} /> : null}
                        {isImage && (node.metadata?.model || !node.metadata?.storageKey) ? <>
                            <label>图片提示词<Input.TextArea aria-label={`图片提示词 ${node.id}`} rows={3} value={node.metadata?.composerContent || node.metadata?.prompt || ""} readOnly={!canEditImage} onChange={event => changeNode(node.id, current => ({ ...current, metadata: { ...current.metadata, prompt: event.target.value, composerContent: event.target.value } }))} /></label>
                            {canEditImage ? <label>模型、尺寸和质量<Select aria-label={`图片模型和定价 ${node.id}`} value={imageRateOptions.some(option => option.value === imageRateValue) ? imageRateValue : undefined} options={imageRateOptions} onChange={value => { const rate = imageRates.find(item => JSON.stringify([item.modelKey, item.size, item.quality]) === value); if (rate) changeNode(node.id, current => ({ ...current, metadata: { ...current.metadata, model: rate.modelKey, size: rate.size, quality: rate.quality, count: 1 } })); }} /></label> : null}
                            {canEditImage && images.length ? <label>参考图片<Select mode="multiple" allowClear aria-label={`图片参考图 ${node.id}`} value={references} options={images.map(image => ({ value: image.id, label: image.title || "未命名图片" }))} onChange={value => changeReferences(node.id, value, CanvasNodeType.Image)} /></label> : null}
                            {canEditImage && advancedImageAvailable ? <><label>局部重绘蒙版<Select allowClear aria-label={`图片蒙版 ${node.id}`} value={maskNodeId || undefined} placeholder="选择已保存的 PNG 蒙版" options={images.map(image => ({ value: image.id, label: image.title || "未命名图片" }))} onChange={value => changeNode(node.id, current => ({ ...current, metadata: { ...current.metadata, imageMaskNodeId: value } }))} /></label><Checkbox aria-label={`透明背景 ${node.id}`} checked={transparentBackground} onChange={event => changeNode(node.id, current => ({ ...current, metadata: { ...current.metadata, transparentBackground: String(event.target.checked) } }))}>透明背景</Checkbox>{maskNodeId ? <p className="team-member-muted">请在参考图片中选择源图片；PNG 蒙版的透明区域参与局部重绘。</p> : null}</> : null}
                            {canEditImage ? imagePrice === undefined ? <p className="team-member-muted">{maskNodeId || transparentBackground ? "该模型尚未配置当前参考图、蒙版和透明背景组合的积分，请联系管理员。" : "该模型尚未配置当前参考图数量的生图积分，请联系管理员。"}</p> : <p className="team-member-muted">{references.length ? `${references.length} 张参考图` : "无参考图"}{maskNodeId ? " · 局部重绘" : ""}{transparentBackground ? " · 透明背景" : ""} · {imagePrice} 积分/张输出</p> : null}
                            <TeamGenerationDetails taskId={taskId} status={status} hasMedia={Boolean(node.metadata?.storageKey)} canRecover={canRecover} unavailable={unavailable} />
                            {taskId && canRecover ? <Button disabled={controlsDisabled} onClick={() => recoverDelivery(taskId)}>继续取回</Button> : null}
                            {taskId && status && canManageTask && (status.taskStatus === "queued" || status.taskStatus === "running") ? <Button disabled={controlsDisabled} onClick={() => cancelGeneration(taskId)}>取消生成</Button> : null}
                            {editable && canCopy && node.metadata?.model && (node.metadata?.prompt || node.metadata?.composerContent) ? <Button disabled={controlsDisabled} onClick={() => copyImage(node.id)}>复制图片配置</Button> : null}
                            {canEditImage ? <Button disabled={dirty || conflict || imagePrice === undefined || !node.metadata?.prompt?.trim()} onClick={() => void generateMedia(node.id)}>查看积分并生成</Button> : null}
                        </> : null}
                        {isAudio && (node.metadata?.model || !node.metadata?.storageKey) ? <>
                            <label>配音文字<Input.TextArea aria-label={`配音文字 ${node.id}`} rows={3} value={node.metadata?.composerContent || node.metadata?.prompt || ""} readOnly={!canEditAudio} onChange={event => changeNode(node.id, current => ({ ...current, metadata: { ...current.metadata, prompt: event.target.value, composerContent: event.target.value } }))} /></label>
                            {canEditAudio ? <label>模型和音色<Select aria-label={`配音模型和定价 ${node.id}`} value={audioRateOptions.some(option => option.value === audioRateValue) ? audioRateValue : undefined} options={audioRateOptions} onChange={value => { const rate = audioRates.find(item => JSON.stringify([item.modelKey, item.voice, item.format]) === value); if (rate) changeNode(node.id, current => ({ ...current, metadata: { ...current.metadata, model: rate.modelKey, audioVoice: rate.voice, audioFormat: rate.format, audioSpeed: "1", audioPitch: "0", audioVolume: "1" } })); }} /></label> : null}
                            {canEditAudio && advancedAudioAvailable ? <TeamAudioSettings node={node} rate={audioRate} audios={audios.filter(audio => audio.id !== node.id)} references={audioReferences} onParameters={patch => changeNode(node.id, current => ({ ...current, metadata: { ...current.metadata, ...patch } }))} onReferences={ids => changeReferences(node.id, ids, CanvasNodeType.Audio)} /> : null}
                            {canEditAudio ? audioPrice === undefined ? <p className="team-member-muted">该配音参数与参考音频组合尚未配置积分，请联系管理员。</p> : <p className="team-member-muted">{audioReferences.length} 个参考音频 · {audioPrice} 积分/千字符</p> : null}
                            <TeamGenerationDetails taskId={taskId} status={status} hasMedia={Boolean(node.metadata?.storageKey)} canRecover={canRecover} unavailable={unavailable} />
                            {taskId && canRecover ? <Button disabled={controlsDisabled} onClick={() => recoverDelivery(taskId)}>继续取回</Button> : null}
                            {taskId && status && canManageTask && (status.taskStatus === "queued" || status.taskStatus === "running") ? <Button disabled={controlsDisabled} onClick={() => cancelGeneration(taskId)}>取消生成</Button> : null}
                            {editable && canCopy && node.metadata?.model && (node.metadata?.prompt || node.metadata?.composerContent) ? <Button disabled={controlsDisabled} onClick={() => copyAudio(node.id)}>复制配音配置</Button> : null}
                            {canEditAudio ? <Button disabled={dirty || conflict || audioPrice === undefined || !node.metadata?.prompt?.trim()} onClick={() => void generateMedia(node.id)}>查看积分并生成</Button> : null}
                        </> : null}
                        {(isVideo || isAudio) && node.metadata?.storageKey ? <span className="team-member-muted">可在上方画布节点中播放</span> : null}
                        {isVideo ? <>
                            {!node.metadata?.storageKey || node.metadata?.prompt || node.metadata?.composerContent ? <label>视频提示词<Input.TextArea aria-label={`视频提示词 ${node.id}`} rows={3} value={node.metadata?.composerContent || node.metadata?.prompt || ""} readOnly={!canEditVideo} onChange={event => changeNode(node.id, current => ({ ...current, metadata: { ...current.metadata, prompt: event.target.value, composerContent: event.target.value } }))} /></label> : null}
                            {canEditVideo ? <div className="team-member-actions"><label>模型和清晰度<Select aria-label={`模型和清晰度 ${node.id}`} value={rateOptions.some(option => option.value === rateValue) ? rateValue : undefined} options={rateOptions} onChange={value => { const rate = rates.find(item => JSON.stringify([item.modelKey, item.resolution]) === value); if (rate) { const audio = teamFixedVideoAudio(videoModels?.find(item => item.modelKey === rate.modelKey)); changeNode(node.id, current => ({ ...current, metadata: { ...current.metadata, model: rate.modelKey, vquality: rate.resolution, ...(audio === undefined ? {} : { generateAudio: String(audio) }) } })); } }} /></label><label>画面比例<Select aria-label={`画面比例 ${node.id}`} value={aspectRatio} options={[{ value: "16:9", label: "16:9 横屏" }, { value: "9:16", label: "9:16 竖屏", disabled: !rate?.allowPortrait }]} onChange={value => changeNode(node.id, current => ({ ...current, metadata: { ...current.metadata, size: value } }))} /></label><label>时长（秒）<InputNumber aria-label={`时长 ${node.id}`} min={1} max={3600} precision={0} value={Number(node.metadata?.seconds) || null} onChange={value => changeNode(node.id, current => ({ ...current, metadata: { ...current.metadata, seconds: value === null ? "" : String(value) } }))} /></label></div> : null}
                            {canEditVideo ? <label>视频声音<Select aria-label={`视频声音 ${node.id}`} disabled={!videoModel || fixedAudio !== undefined} value={generateAudio ? "true" : "false"} options={[{ value: "false", label: "无声音" }, { value: "true", label: "生成声音", disabled: !soundAvailable }]} onChange={value => changeNode(node.id, current => ({ ...current, metadata: { ...current.metadata, generateAudio: value } }))} /></label> : null}
                            {canEditVideo && !videoModel ? <p className="team-member-muted">视频模型目录尚未就绪，请稍后重新打开画布。</p> : null}
                            {canEditVideo && audioMismatch ? <p className="team-member-muted">该模型固定为{fixedAudio ? "生成声音" : "无声音"}。<Button disabled={controlsDisabled} onClick={() => changeNode(node.id, current => ({ ...current, metadata: { ...current.metadata, generateAudio: String(fixedAudio) } }))}>应用模型声音</Button></p> : null}
                            {canEditVideo && aspectUnpriced ? <p className="team-member-muted">该画面比例尚未配置视频积分，请联系管理员。</p> : null}
                            {canEditVideo && audioUnpriced ? <p className="team-member-muted">{hasReferences ? "该模型尚未配置当前声音与参考素材组合的积分，请联系管理员。" : "该模型尚未配置有声视频积分，请联系管理员。"}</p> : null}
                            {canEditVideo && referenceRate ? <p className="team-member-muted">{referenceRate.referenceImages} 张参考图 · {referenceRate.referenceVideos} 个参考视频 · {referenceRate.referenceAudios} 个参考音频 · {referenceRate.generateAudio ? "生成声音" : "无声音"} · {referenceRate.pointsPerSecond} 积分/秒</p> : null}
                            {canEditVideo && images.length ? <><label>参考图片<Select mode="multiple" aria-label={`参考图片 ${node.id}`} value={references} options={images.map(image => ({ value: image.id, label: image.title || "未命名图片" }))} onChange={value => changeReferences(node.id, value, CanvasNodeType.Image)} /></label>{references.length && !referenceRate && !rate?.allowImageReferences ? <p className="team-member-muted">该模型尚未配置参考图视频积分，请联系管理员。</p> : null}</> : null}
                            {canEditVideo && videos.length ? <><label>参考视频<Select mode="multiple" aria-label={`参考视频 ${node.id}`} value={videoReferences} options={videos.map(video => ({ value: video.id, label: video.title || "未命名视频" }))} onChange={value => changeReferences(node.id, value, CanvasNodeType.Video)} /></label>{videoReferences.length && !referenceRate && !rate?.allowVideoReferences ? <p className="team-member-muted">该模型尚未配置参考视频积分，请联系管理员。</p> : null}</> : null}
                            {canEditVideo && audios.length ? <><label>参考音频<Select mode="multiple" aria-label={`参考音频 ${node.id}`} value={audioReferences} options={audios.map(audio => ({ value: audio.id, label: audio.title || "未命名音频" }))} onChange={value => changeReferences(node.id, value, CanvasNodeType.Audio)} /></label>{audioReferences.length && !referenceRate && !rate?.allowAudioReferences ? <p className="team-member-muted">该模型尚未配置参考音频积分，请联系管理员。</p> : null}</> : null}
                            <TeamGenerationDetails taskId={taskId} status={status} hasMedia={Boolean(node.metadata?.storageKey)} canRecover={canRecover} unavailable={unavailable} />
                            {taskId && canRecover ? <Button disabled={controlsDisabled} onClick={() => recoverDelivery(taskId)}>继续取回</Button> : null}
                            {taskId && status && canManageTask && (status.taskStatus === "queued" || status.taskStatus === "running") ? <Button disabled={controlsDisabled} onClick={() => cancelGeneration(taskId)}>取消生成</Button> : null}
                            {editable && canCopy && node.metadata?.model && (node.metadata?.prompt || node.metadata?.composerContent) ? <Button disabled={controlsDisabled} onClick={() => copyVideo(node.id)}>复制视频配置</Button> : null}
                            {canEditVideo ? <Button disabled={dirty || conflict || !videoModel || audioMismatch || aspectUnpriced || audioUnpriced || referenceUnpriced || !node.metadata?.prompt?.trim()} onClick={() => void generateMedia(node.id)}>查看积分并生成</Button> : null}
                        </> : null}
                        {!isText && !isImage && !isVideo && !isAudio && !isStructured ? <p className="team-member-muted">{node.type} 节点 · 只读</p> : null}
                        {batchAvailable && (canEditImage || canEditVideo || canEditAudio) ? <Button disabled={dirty || conflict} onClick={() => openBatch([node.id])}>生成多个结果</Button> : null}
                        {editable && canManageNode ? <Button disabled={controlsDisabled} onClick={() => removeNodes([node.id])}>删除节点</Button> : null}
                    </article>;
                })}
            </section> : null}
        </div>
        {batchNodes ? <TeamBatchGenerationDialog session={auth.session} nodes={batchNodes} onClose={closeBatch}
            onQuote={async items => {
                const before = draftRef.current;
                if (!before || dirtyRef.current || conflict) throw new Error("画布已变化，请保存后重新报价。");
                try {
                    await requireNoPendingText();
                    const quote = await quoteTeamGenerationBatch(auth.session, id, items);
                    if (before !== draftRef.current || !mounted.current) throw new Error("画布已变化，请重新报价。");
                    batchQuoteItems(quote, id, before.revision, items);
                    return quote;
                } catch (cause) {
                    if (cause instanceof ApiError && cause.status === 401) onExpired();
                    throw cause;
                }
            }}
            onConfirm={async (quote, items) => {
                const current = draftRef.current;
                if (!current || !mounted.current || dirtyRef.current || conflict) throw new Error("画布已变化，请保存后重新报价。");
                await requireNoPendingText();
                const intent: GenerationIntent = { kind: "batch", points: quote.totalPoints, request: { operationId: crypto.randomUUID(), canvasId: id, canvasRevision: quote.canvasRevision, items: batchQuoteItems(quote, id, current.revision, items) } };
                try { await drafts.setItem(intentKey, intent); }
                catch { throw new Error("无法保存生成操作记录，未提交生成。请检查本地存储。"); }
                setPending(intent);
                try { await submitIntent(intent); } finally { closeBatch(); }
            }} /> : null}
    </main>;
}

function TeamGenerationDetails({ taskId, status, hasMedia, canRecover, unavailable }: { taskId?: string; status?: TeamGenerationStatus; hasMedia: boolean; canRecover: boolean; unavailable: boolean }) {
    if (!taskId) return null;
    if (!status) return <p>{unavailable ? "生成状态暂时无法确认，请核对原任务。" : "正在查询生成状态"}</p>;
    const phase = status.outcome?.phase;
    const message = cancellationPending(status) ? "取消结果仍在核对"
        : phase === "running" ? `生成中 · ${status.progress}%`
        : phase === "fetching" ? "生成完成，正在取回结果"
        : phase === "ready" ? hasMedia ? "生成完成" : "结果已生成，正在同步画布"
        : phase === "retrievable" ? canRecover ? "生成结果尚未取回，可继续取回原结果，避免重复生成" : "生成结果尚未确认，请联系管理员核对原任务，避免重复生成"
        : phase === "failed" ? status.taskStatus === "cancelled" ? "任务已取消" : "生成未完成"
        : "生成状态暂时无法确认";
    const points = status.charge.status === "refunded" ? "积分已退还" : status.charge.status === "settled" ? "积分已结算" : phase === "running" || phase === "fetching" ? "积分已预留" : "积分正在核对";
    return <div role="status"><p>{message} · {points}</p>{status.error ? <p>原因：{status.error}</p> : null}{phase === "failed" && status.outcome?.regenerate === "blocked" ? <p>请联系管理员核对原任务，避免重复生成。</p> : null}</div>;
}
