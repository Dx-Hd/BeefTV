import { App, Button } from "antd";
import copy from "copy-to-clipboard";
import { Copy } from "lucide-react";
import { useEffect, useRef, useState } from "react";

import { SegmentedControl } from "@/components/ui/base/segmented-control";
import { createAgentClient, type AgentClientKind, type AgentClientMode } from "@/services/api/agent-clients";
import { apiBaseURL } from "@/services/api/request";

import { agentClientKindLabel, agentClientModeSummary, agentClientSetupBlock, hostedAgentSetup, type AgentClientSetupBlock } from "./agent-client-presentation";

type Props = {
    kind: AgentClientKind | null;
    hosted?: boolean;
    onClose: () => void;
    onConfigured: () => void;
    verifiedClientIds: string[];
    onBusyChange: (busy: boolean) => void;
};

const permissions: Array<{ value: AgentClientMode; label: string }> = [
    { value: "read-only", label: "只读" },
    { value: "read-write", label: "读写" },
];

export function AgentConnectPanel({ kind, hosted = false, onClose, onConfigured, verifiedClientIds, onBusyChange }: Props) {
    const { message } = App.useApp();
    const pending = useRef<AbortController | null>(null);
    const [mode, setMode] = useState<AgentClientMode>("read-only");
    const [registration, setRegistration] = useState<{ id: string; setup: AgentClientSetupBlock | null } | null>(null);
    const [submitting, setSubmitting] = useState(false);

    useEffect(() => () => pending.current?.abort(), []);

    const connect = async () => {
        if (!kind || pending.current || registration) return;
        const controller = new AbortController();
        pending.current = controller;
        setSubmitting(true);
        onBusyChange(true);
        try {
            const result = await createAgentClient(hosted ? { kind, mode } : { kind }, controller.signal);
            if (controller.signal.aborted) return;
            const setup = hosted
                ? hostedAgentSetup(result, kind, mode, window.location.href, apiBaseURL)
                : agentClientSetupBlock(result.setup);
            setRegistration({ id: result.client?.id || "", setup });
            onConfigured();
        } catch (error) {
            if (controller.signal.aborted) return;
            if (hosted) {
                message.error("未能确认登记结果，请先刷新连接列表核对。");
                onConfigured();
            } else {
                message.error(error instanceof Error ? error.message : "连接失败，请稍后重试");
            }
        } finally {
            pending.current = null;
            if (!controller.signal.aborted) {
                setSubmitting(false);
                onBusyChange(false);
            }
        }
    };

    const setup = registration?.setup;
    const verified = Boolean(registration?.id && verifiedClientIds.includes(registration.id));
    const waiting = hosted ? "等待工具连接。保存配置后，在外部工具中启用 BeefTV 并读取工具列表。" : "等待工具连接。请运行下方命令或添加配置，再在工具中启用 BeefTV。";

    const copySetup = async (text: string) => {
        const copied = await copy(text).catch(() => false);
        if (copied) message.success("已复制");
        else message.warning("复制失败，请手动选中并复制接入内容。");
    };

    return (
        <div className="agent-connect-panel" aria-label={`连接 ${agentClientKindLabel(kind || "other")}`}>
            {registration && setup ? (
                <div className="flex flex-col gap-3 py-1">
                    <p role="status" className="text-sm">{verified ? "已检测到该工具访问 BeefTV，连接验证成功。" : waiting}</p>
                    <p className="text-xs leading-5 text-[var(--user-ink-muted)]">{setup.instruction}</p>
                    <pre className="max-h-64 overflow-auto rounded-md bg-surface-active px-3.5 py-3 text-xs leading-5 font-mono whitespace-pre-wrap break-all">{setup.text}</pre>
                    <div className="flex items-center justify-between gap-3">
                        <p className="min-w-0 text-xs leading-5 text-[var(--user-ink-muted)]">
                            {hosted ? "配置含访问令牌，仅显示一次。请勿发送给他人或提交到代码仓库。" : "这段内容只显示一次，关掉后需要重新连接。"}
                        </p>
                        <Button size="small" icon={<Copy className="size-3.5" />} onClick={() => void copySetup(setup.text)}>复制</Button>
                    </div>
                </div>
            ) : registration ? (
                <p role="alert" className="py-2 text-sm">无法核验接入配置，请在连接列表中断开该连接后重新登记。</p>
            ) : (
                <div className="flex flex-col gap-3 py-1">
                    {hosted ? (
                        <>
                            <div className="flex flex-wrap items-center gap-3">
                                <span className="text-sm">访问权限</span>
                                <SegmentedControl<AgentClientMode> ariaLabel="访问权限" options={permissions} value={mode} disabled={submitting} onChange={setMode} />
                            </div>
                            <p className="text-sm">{agentClientModeSummary(mode, true)}</p>
                        </>
                    ) : (
                        <p className="text-xs leading-5 text-foreground/60">连接后可使用 BeefTV 的全部创作工具。每次操作的审批由 {agentClientKindLabel(kind || "other")} 负责。</p>
                    )}
                </div>
            )}
            <div className="mt-4 flex justify-end gap-2">
                <Button disabled={submitting} onClick={onClose}>{registration ? "收起" : "取消"}</Button>
                {!registration && <Button type="primary" loading={submitting} onClick={() => void connect()}>生成连接配置</Button>}
            </div>
        </div>
    );
}
