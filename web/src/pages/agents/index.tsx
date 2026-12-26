import { useQuery } from "@tanstack/react-query";
import { App, Button, Popconfirm } from "antd";
import { Plug } from "lucide-react";
import { useState } from "react";

import { PageHeader, WorkspacePage } from "@/components/layout/workspace-page";
import { EmptyState } from "@/components/ui/product/empty-state";
import { useCopyText } from "@/hooks/use-copy-text";
import { isNativeDesktopRuntime } from "@/lib/runtime-mode";
import { connectAgentIntegration, disconnectAgentIntegration, listAgentClients, revokeAgentClient, type AgentClientKind, type AgentIntegration, type AgentIntegrationKind } from "@/services/api/agent-clients";
import { ApiError, personalAccountId } from "@/services/api/request";
import { hasSystemConfigPermission, useTeamAccountSession } from "@/services/team-account-session";

import { agentClientDisplayLabel, agentClientKindLabel, agentClientKinds, agentClientLastUsedLabel, agentClientModeLabel, agentClientVerified, agentIntegrationAction, agentIntegrationHint, agentIntegrationStatusLabel } from "./agent-client-presentation";
import { AgentConnectPanel } from "./agent-connect-panel";

export default function AgentsPage() {
    const account = useTeamAccountSession();
    const accessDenied = Boolean(account?.user && !hasSystemConfigPermission(account, "agents"));
    const scope = account?.user.id || personalAccountId() || "local";
    // 切换账号时销毁仅显示一次的凭据，查询也按账号分区。
    return <AgentsSettings key={scope} scope={scope} accessDenied={accessDenied} />;
}

function AgentsSettings({ scope, accessDenied }: { scope: string; accessDenied: boolean }) {
    const { message } = App.useApp();
    const copyText = useCopyText();
    const [connecting, setConnecting] = useState<AgentClientKind | null>(null);
    const [managing, setManaging] = useState<AgentClientKind | null>(null);
    const [setupBusy, setSetupBusy] = useState(false);
    const [revoking, setRevoking] = useState("");
    const [integrationBusy, setIntegrationBusy] = useState<AgentIntegrationKind | null>(null);

    const clientsQuery = useQuery({
        queryKey: ["agent-clients", scope],
        queryFn: ({ signal }) => listAgentClients(signal),
        enabled: !accessDenied,
        retry: false,
        refetchInterval: 5000,
    });

    // 后端还没带上这个能力时（404）不报错，也不留一个坏掉的页面。
    const unsupported = clientsQuery.error instanceof ApiError && clientsQuery.error.status === 404;
    const clients = clientsQuery.data?.clients || [];
    const cli = clientsQuery.data?.cli;
    const hosted = cli?.requiresLocalInstall === true;
    const verifiedIds = clientsQuery.error ? [] : clients.filter(agentClientVerified).map(client => client.id);
    const canConnect = Boolean(cli?.available && !clientsQuery.error && !setupBusy && !revoking);
    // 一键接入只在本机桌面版出现；Web/服务端只保留手动配置。
    const integrations = !hosted && isNativeDesktopRuntime() ? clientsQuery.data?.integrations : undefined;

    const disconnect = async (id: string) => {
        setRevoking(id);
        try {
            await revokeAgentClient(id);
            message.success("已断开");
            await clientsQuery.refetch();
        } catch (error) {
            message.error(error instanceof Error ? error.message : "断开失败，请稍后重试");
        } finally {
            setRevoking("");
        }
    };

    const connectIntegration = async (integration: AgentIntegration) => {
        setIntegrationBusy(integration.kind);
        try {
            await connectAgentIntegration(integration.kind);
            message.success(`已接入 ${integration.name}`);
            await clientsQuery.refetch();
        } catch (error) {
            message.error(error instanceof Error ? error.message : "接入失败，请稍后重试");
        } finally {
            setIntegrationBusy(null);
        }
    };

    const disconnectIntegration = async (integration: AgentIntegration) => {
        setIntegrationBusy(integration.kind);
        try {
            const result = await disconnectAgentIntegration(integration.kind);
            message.success(`已断开 ${integration.name}`);
            if (result.warning) message.info(result.warning);
            await clientsQuery.refetch();
        } catch (error) {
            message.error(error instanceof Error ? error.message : "断开失败，请稍后重试");
        } finally {
            setIntegrationBusy(null);
        }
    };

    return (
        <WorkspacePage>
            <PageHeader title="BeefTV MCP" />

            {accessDenied ? (
                <EmptyState icon={Plug} title="暂无访问权限" description="当前账号无权访问该页面，请联系最高权限账号在「团队管理」中授权。" />
            ) : unsupported ? (
                <EmptyState icon={Plug} title="当前版本还不支持" description="更新到新版本后就能在这里连接 Codex、Claude Code 和 Cursor。" />
            ) : (
                <div className="agents-settings mt-4 pb-6">
                    {hosted && cli?.available ? (
                        <p className="mb-4 text-sm">
                            请在运行外部工具的电脑上单独下载 <code>beeftv-mcp</code>，将程序所在目录加入 PATH，再手动添加连接配置。
                        </p>
                    ) : null}
                    {clientsQuery.isPending ? <p className="text-xs text-foreground/55">正在读取…</p> : null}
                    {clientsQuery.error ? (
                        <div role="alert" className="mb-4 text-sm">
                            无法读取连接状态。
                            <Button type="link" onClick={() => void clientsQuery.refetch()}>
                                重试
                            </Button>
                        </div>
                    ) : null}
                    <div className="agent-tool-list">
                        {agentClientKinds.map((kind) => {
                            const registered = clients.filter((client) => client.kind === kind);
                            const integration = integrations?.find((item) => item.kind === kind);
                            // Only hide one-click credentials from the manual list when the
                            // one-click row is actually rendered and can disconnect them.
                            const manualClients = integration ? registered.filter((client) => !client.desktopIntegration) : registered;
                            const action = integration ? agentIntegrationAction(integration) : null;
                            const expanded = !integration && (connecting === kind || managing === kind);
                            const status = integration
                                ? agentIntegrationStatusLabel(integration)
                                : clientsQuery.isPending || clientsQuery.error
                                  ? "状态未知"
                                  : registered.some(agentClientVerified)
                                    ? "已验证连接"
                                    : registered.length
                                      ? "等待连接"
                                      : "未连接";
                            return (
                                <section key={kind} data-agent-client-kind={kind} className="agent-tool">
                                    <div className="agent-tool-row">
                                        <h2>{agentClientKindLabel(kind)}</h2>
                                        <div className="agent-tool-actions">
                                            <span className="agent-tool-status">{status}</span>
                                            {integration ? (
                                                <>
                                                    {action === "disconnect" ? (
                                                        <Popconfirm
                                                            title={`断开 ${integration.name}？`}
                                                            description="断开后它不能再读取或修改画布，使用说明也会移除。重新接入即可恢复。"
                                                            okText="断开"
                                                            cancelText="取消"
                                                            okButtonProps={{ danger: true }}
                                                            onConfirm={() => void disconnectIntegration(integration)}
                                                        >
                                                            <Button loading={integrationBusy === integration.kind}>断开</Button>
                                                        </Popconfirm>
                                                    ) : (
                                                        <Button
                                                            disabled={action === "unavailable" || integrationBusy === integration.kind || !cli?.available}
                                                            loading={integrationBusy === integration.kind}
                                                            onClick={() => void connectIntegration(integration)}
                                                        >
                                                            接入
                                                        </Button>
                                                    )}
                                                    <Button onClick={() => setManaging(managing === kind ? null : kind)}>{managing === kind ? "收起" : "手动连接"}</Button>
                                                </>
                                            ) : (
                                                <Button
                                                    aria-expanded={expanded}
                                                    disabled={setupBusy || (!expanded && !manualClients.length && !canConnect)}
                                                    onClick={() => {
                                                        if (expanded) {
                                                            setConnecting(null);
                                                            setManaging(null);
                                                            return;
                                                        }
                                                        setConnecting(manualClients.length ? null : kind);
                                                        setManaging(manualClients.length ? kind : null);
                                                    }}
                                                >
                                                    {expanded ? "收起" : manualClients.length ? "管理" : "连接"}
                                                </Button>
                                            )}
                                        </div>
                                    </div>
                                    {integration ? <p className="agent-integration-note">{agentIntegrationHint(integration)}</p> : null}
                                    {managing === kind ? (
                                        <div className="agent-management">
                                            {manualClients.map((client) => (
                                                <div key={client.id} data-agent-client-id={client.id} className="agent-registration">
                                                    <div className="agent-registration-info">
                                                        <p className="text-sm font-medium break-words">{agentClientDisplayLabel(client)}</p>
                                                        <p className="text-xs text-foreground/55">
                                                            {agentClientModeLabel(client.mode, hosted)} · 最近使用：{agentClientLastUsedLabel(agentClientVerified(client) ? client.lastUsedAt : null)}
                                                        </p>
                                                    </div>
                                                    <Popconfirm
                                                        title="断开这个工具？"
                                                        description="断开后它不能再读取或修改画布，需要重新连接。"
                                                        okText="断开"
                                                        cancelText="取消"
                                                        okButtonProps={{ danger: true }}
                                                        onConfirm={() => void disconnect(client.id)}
                                                    >
                                                        <Button disabled={Boolean(revoking || setupBusy || clientsQuery.error)} loading={revoking === client.id}>断开</Button>
                                                    </Popconfirm>
                                                </div>
                                            ))}
                                            <Button
                                                className="agent-add-connection mt-3"
                                                disabled={!canConnect}
                                                onClick={() => {
                                                    setManaging(null);
                                                    setConnecting(kind);
                                                }}
                                            >
                                                新增连接
                                            </Button>
                                        </div>
                                    ) : null}
                                    {connecting === kind ? (
                                        <AgentConnectPanel
                                            key={`${kind}:${hosted}`}
                                            kind={kind}
                                            hosted={hosted}
                                            onClose={() => setConnecting(null)}
                                            onConfigured={() => void clientsQuery.refetch()}
                                            verifiedClientIds={verifiedIds}
                                            onBusyChange={setSetupBusy}
                                        />
                                    ) : null}
                                </section>
                            );
                        })}
                    </div>
                    {cli && !cli.available ? (
                        <p role="alert" className="mt-4 text-sm text-foreground/60">
                            {hosted ? "当前服务暂不支持新建 MCP 连接。" : "安装文件不完整，无法连接外部工具。请重新下载并完整解压 BeefTV。"}
                        </p>
                    ) : null}
                    {cli?.available && cli.installCommand && !hosted ? (
                        <details className="agent-cli-details">
                            <summary>命令行工具</summary>
                            <div className="mt-3 flex flex-wrap items-center justify-between gap-3">
                                <p className="text-xs text-foreground/55">在终端使用 beeftv 命令</p>
                                <Button size="small" onClick={() => copyText(cli.installCommand)}>
                                    复制安装命令
                                </Button>
                            </div>
                        </details>
                    ) : null}
                </div>
            )}
        </WorkspacePage>
    );
}
