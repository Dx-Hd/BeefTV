import { TeamAvailablePoints } from "@/components/team/team-available-points";
import { useEffect, useRef, useState } from "react";
import { Button, Select } from "antd";
import { BeefTVConnectionChangedError } from "@/services/api/beeftv-connection";
import { getTranscriptionModels } from "@/services/api/timeline-tasks";
import {
    attachLocalExecutorResult,
    beginLocalExecutorSession,
    isLocalExecutorSessionStop,
    localExecutorFrozenInputKey,
    localExecutorIntentAfterError,
    localExecutorIntentAfterSubmit,
    nextLocalExecutorClientOperationId,
    runOwnedTimelineTranscription,
    type LocalExecutorIntentState,
} from "@/lib/plugins/builtin/editor/local-executor-session";
import { getTeamCanvasSession, isTeamCanvasContext } from "@/services/team-canvas-session";
import { quoteTeamCloudTranscription, runTeamCanvasTranscription, teamCloudTranscriptionModels, teamTranscriptionRecovery, type TeamCloudTranscriptionQuote, type TeamTranscriptionRecovery } from "@/services/team-canvas-transcription";
import type { SrtEntry } from "@/types/timeline";

export function CanvasTranscriptionControls({
    projectId,
    nodeId,
    resourceId,
    disabled,
    onResult,
    onRunningChange,
}: {
    projectId: string;
    nodeId: string;
    resourceId: string | null;
    disabled: boolean;
    onResult: (entries: SrtEntry[]) => void;
    onRunningChange: (running: boolean) => void;
}) {
    const [models, setModels] = useState<Array<{ value: string; label: string }>>([]);
    const [model, setModel] = useState("");
    const [loading, setLoading] = useState(false);
    const [status, setStatus] = useState("");
    const [running, setRunning] = useState(false);
    const [teamRecovery, setTeamRecovery] = useState<TeamTranscriptionRecovery>("none");
    const [teamModels, setTeamModels] = useState<Array<{ value: string; label: string }>>([]);
    const [teamModelHint, setTeamModelHint] = useState("");
    const [teamQuote, setTeamQuote] = useState<{ quote: TeamCloudTranscriptionQuote; startNew: boolean } | null>(null);
    const teamContext = isTeamCanvasContext();
    const teamSession = getTeamCanvasSession();
    const teamReadOnly = teamContext && (!teamSession || !teamSession.auth.member.active || !["admin", "editor"].includes(teamSession.auth.member.role));
    const requestRef = useRef(0);
    const controllerRef = useRef<AbortController | null>(null);
    const intentRef = useRef<LocalExecutorIntentState | null>(null);
    const busyRef = useRef(false);
    const wasTeamContextRef = useRef(teamContext);
    const mountedRef = useRef(true);
    const projectRef = useRef(projectId);
    projectRef.current = projectId;
    useEffect(() => {
        mountedRef.current = true;
        return () => {
            mountedRef.current = false;
            requestRef.current++;
            controllerRef.current?.abort();
            onRunningChange(false);
        };
    }, [onRunningChange]);

    useEffect(() => {
        if (!teamContext) {
            if (wasTeamContextRef.current) setRunning(false);
            wasTeamContextRef.current = false;
            return;
        }
        wasTeamContextRef.current = true;
        setRunning(false);
        setTeamRecovery("none");
        setTeamModels([]);
        setTeamModelHint("");
        setTeamQuote(null);
        setModel("");
        if (!teamSession || teamSession.canvasId !== projectId) {
            setStatus("团队画布尚未准备好，请重新进入");
            return;
        }
        if (teamReadOnly) {
            setStatus("当前成员没有字幕转写权限");
            return;
        }
        let cancelled = false;
        const modelsController = new AbortController();
        void teamCloudTranscriptionModels(teamSession, modelsController.signal).then((items) => {
            if (!cancelled) {
                setTeamModels(items.map(item => ({ value: item.id, label: `${item.displayName || item.id} · ${item.pointsPerMinute} 积分/分钟` })));
                setTeamModelHint(items.length ? "" : "暂无已配置积分的云端转写模型，请联系工作区所有者。");
            }
        }).catch(() => { if (!cancelled) setTeamModelHint("无法读取团队云端转写模型，本地转写仍可使用。"); });
        void teamTranscriptionRecovery(teamSession, nodeId).then((recovery) => {
            if (cancelled) return;
            setTeamRecovery(recovery);
            if (recovery === "pending") setStatus("有未完成的字幕转写，可继续核对原任务。");
            if (recovery === "delivered") setStatus("上次转写结果可恢复，也可以重新转写。");
        }).catch((error: unknown) => {
            if (!cancelled) setStatus(error instanceof Error ? error.message : "读取转写恢复记录失败");
        });
        return () => {
            cancelled = true;
            modelsController.abort();
            requestRef.current++;
            controllerRef.current?.abort();
            busyRef.current = false;
            onRunningChange(false);
        };
    }, [teamContext, teamSession, teamReadOnly, projectId, nodeId, resourceId, onRunningChange]);

    const refresh = async () => {
        if (isTeamCanvasContext()) return;
        const request = ++requestRef.current;
        setLoading(true);
        setModels([]);
        setModel("");
        setStatus("");
        try {
            const result = await getTranscriptionModels();
            if (!mountedRef.current || request !== requestRef.current) return;
            setModels(result.map((item) => ({ value: item.id, label: `${item.displayName || item.id} · BeefTV` })));
            if (!result.length) setStatus("当前连接没有可用的云端转写模型");
        } catch (error) {
            if (mountedRef.current && request === requestRef.current && !(error instanceof BeefTVConnectionChangedError)) setStatus(error instanceof Error ? error.message : "读取转写模型失败");
        } finally {
            if (mountedRef.current && request === requestRef.current) setLoading(false);
        }
    };

    const prepareTeamQuote = async (startNew = false) => {
        const session = getTeamCanvasSession();
        if (!session || session.canvasId !== projectId || !resourceId || !model || busyRef.current) return;
        busyRef.current = true;
        const request = ++requestRef.current;
        const controller = new AbortController();
        controllerRef.current = controller;
        setLoading(true);
        setTeamQuote(null);
        setStatus("正在核对云端转写积分…");
        try {
            const quote = await quoteTeamCloudTranscription(session, nodeId, resourceId, model, controller.signal);
            if (mountedRef.current && request === requestRef.current && getTeamCanvasSession() === session) {
                setTeamQuote({ quote, startNew });
                setStatus("请确认本次积分后开始转写。");
            }
        } catch (error) {
            if (mountedRef.current && request === requestRef.current && getTeamCanvasSession() === session && !isLocalExecutorSessionStop(error)) setStatus(error instanceof Error ? error.message : "读取转写积分失败");
        } finally {
            if (request === requestRef.current) {
                busyRef.current = false;
                if (mountedRef.current) setLoading(false);
            }
        }
    };

    const transcribeTeam = async (startNew = false, confirmedCloud?: TeamCloudTranscriptionQuote) => {
        const session = getTeamCanvasSession();
        if (!session || session.canvasId !== projectId) {
            setStatus("团队画布尚未准备好，请重新进入");
            return;
        }
        if (!resourceId || busyRef.current) return;
        busyRef.current = true;
        const request = ++requestRef.current;
        setRunning(true);
        onRunningChange(true);
        setStatus("正在核对转写任务…");
        const controller = new AbortController();
        controllerRef.current = controller;
        try {
            await runTeamCanvasTranscription({
                session,
                nodeId,
                resourceId,
                signal: controller.signal,
                startNew,
                confirmedCloud,
                onProgress: (message) => {
                    if (mountedRef.current && getTeamCanvasSession() === session) setStatus(message);
                },
                onResult: (result) => {
                    const entries = result.segments.filter((segment) => segment.text.trim() && segment.endMs > segment.startMs).map((segment, index) => ({ ...segment, index: index + 1 }));
                    if (!entries.length) {
                        setStatus("没有识别出可用字幕");
                        return;
                    }
                    onResult(entries);
                    setStatus(`已识别 ${entries.length} 条字幕，可编辑后保存或导出 SRT`);
                },
            });
            if (mountedRef.current && getTeamCanvasSession() === session) setTeamRecovery("delivered");
        } catch (error) {
            if (mountedRef.current && getTeamCanvasSession() === session && !isLocalExecutorSessionStop(error)) {
                setStatus(error instanceof Error ? error.message : "转写失败");
                void teamTranscriptionRecovery(session, nodeId).then((recovery) => {
                    if (mountedRef.current && request === requestRef.current && getTeamCanvasSession() === session) setTeamRecovery(recovery);
                }).catch(() => undefined);
            }
        } finally {
            if (request === requestRef.current) {
                busyRef.current = false;
                if (mountedRef.current) {
                    setRunning(false);
                    onRunningChange(false);
                }
            }
        }
    };

    const transcribe = async () => {
        if (isTeamCanvasContext()) {
            if (model && teamRecovery === "none") await prepareTeamQuote();
            else await transcribeTeam();
            return;
        }
        if (!resourceId || busyRef.current) return;
        busyRef.current = true;
        setRunning(true);
        onRunningChange(true);
        setStatus("排队中…");
        const controller = new AbortController();
        controllerRef.current = controller;
        const session = beginLocalExecutorSession(projectId, { controller, getLiveProjectId: () => projectRef.current });
        const frozenInputKey = localExecutorFrozenInputKey([projectId, nodeId, resourceId, model]);
        const clientOperationId = nextLocalExecutorClientOperationId(intentRef.current, frozenInputKey);
        const intent = { clientOperationId, frozenInputKey };
        intentRef.current = intent;
        try {
            const { task, result } = await runOwnedTimelineTranscription({
                session,
                resourceId,
                projectId,
                model: model || undefined,
                clientOperationId,
                onCreated: (task) => {
                    intentRef.current = localExecutorIntentAfterSubmit(clientOperationId, task, intent);
                },
                onTaskUpdate: (task) => {
                    if (mountedRef.current) setStatus(task.stage || "正在转写…");
                },
            });
            intentRef.current = localExecutorIntentAfterSubmit(clientOperationId, task, intent);
            await attachLocalExecutorResult(session, () => {
                const entries = result.segments.filter((segment) => segment.text.trim() && segment.endMs > segment.startMs).map((segment, index) => ({ ...segment, index: index + 1 }));
                if (!entries.length) {
                    setStatus("没有识别出可用字幕");
                    return;
                }
                onResult(entries);
                setStatus(`已识别 ${entries.length} 条字幕，可编辑后保存或导出 SRT`);
            });
        } catch (error) {
            intentRef.current = localExecutorIntentAfterError(intentRef.current || intent, error);
            if (mountedRef.current && !isLocalExecutorSessionStop(error)) setStatus(error instanceof Error ? error.message : "转写失败");
        } finally {
            busyRef.current = false;
            if (mountedRef.current) {
                setRunning(false);
                onRunningChange(false);
            }
        }
    };

    return (
        <div className="media-editor-transcription flex flex-col gap-2" style={{ borderColor: "var(--workspace-border)" }}>
            <div className="flex flex-wrap items-center gap-2">
                <Select aria-label="转写模型" size="small" className="min-w-[200px] flex-1" value={model} onChange={(value) => { setModel(value); setTeamQuote(null); }} disabled={disabled || loading || running || teamReadOnly || (teamContext && teamRecovery === "pending")} options={[{ value: "", label: "本地 whisper.cpp" }, ...(teamContext ? teamModels : models)]} />
                {!teamContext && <Button size="small" disabled={disabled} loading={loading} onClick={() => void refresh()}>
                    刷新转写模型
                </Button>}
                <Button size="small" disabled={disabled || teamReadOnly || !resourceId || loading || !!teamQuote} loading={running} onClick={() => void transcribe()}>
                    {teamContext && teamRecovery === "pending" ? "继续核对转写" : teamContext && teamRecovery === "delivered" ? "恢复上次转写" : teamContext && model ? "核对云端积分" : "自动转写字幕"}
                </Button>
                {teamContext && teamRecovery === "delivered" && <Button size="small" disabled={disabled || teamReadOnly || !resourceId || loading || !!teamQuote} onClick={() => void (model ? prepareTeamQuote(true) : transcribeTeam(true))}>
                    重新转写字幕
                </Button>}
            </div>
            {teamQuote && <div className="flex flex-wrap items-center gap-2" role="group" aria-label="云端转写积分确认">
                <span>音频 {(teamQuote.quote.durationMs / 1000).toFixed(2)} 秒 · {teamQuote.quote.points} 积分</span>
                <TeamAvailablePoints required={teamQuote.quote.points} />
                <Button size="small" type="primary" disabled={disabled || teamReadOnly || running} onClick={() => { const current = teamQuote; setTeamQuote(null); void transcribeTeam(current.startNew, current.quote); }}>确认并转写</Button>
                <Button size="small" disabled={running} onClick={() => { setTeamQuote(null); setStatus("已取消本次云端转写。"); }}>取消</Button>
            </div>}
            <p className="text-xs opacity-60">{!resourceId ? "素材上传完成后即可自动转写。" : teamContext && model ? "确认积分后上传音频；MP4、MOV、WebM、MP3 等素材需要可用的安全解码器，结果会替换当前字幕草稿。" : teamContext ? "需要先配置本机 whisper.cpp 服务，音视频不出本机；转写结果会替换当前字幕草稿。" : model ? "音频将上传到云端识别，并按所选模型计费；转写结果会替换当前字幕草稿。" : "使用本地 whisper.cpp 识别，音视频不出本机；转写结果会替换当前字幕草稿。"}</p>
            {teamContext && teamModelHint && <p className="text-xs opacity-60">{teamModelHint}</p>}
            {status && (
                <p role="status" className="text-xs">
                    {status}
                </p>
            )}
            {running && <p className="text-xs opacity-60">{teamContext ? "关闭窗口后，转写任务仍会继续；重新打开后可继续核对。" : "关闭窗口后，转写任务仍会继续，可在任务中心查看。"}</p>}
        </div>
    );
}
