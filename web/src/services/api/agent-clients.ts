import { isNativeDesktopRuntime } from "@/lib/runtime-mode";
import { ensureAgentUiSession, resetAgentUiSession } from "./agent-assistant";
import { ApiError, http, type HttpRequestConfig } from "./request";

/** 外部编辑器/CLI 接入 BeefTV 画布的客户端类型。 */
export type AgentClientKind = "codex" | "claude" | "claude-desktop" | "cursor" | "other";

/** 授予外部客户端的画布权限。 */
export type AgentClientMode = "read-only" | "read-write";

export type AgentClient = {
    id: string;
    label: string;
    kind: AgentClientKind;
    mode: AgentClientMode;
    createdAt: string;
    lastUsedAt: string | null;
    /** 桌面版「一键接入」写入的连接；手动新增的连接没有这个标记。 */
    desktopIntegration?: boolean;
};

/** 桌面版一键接入只支持 Claude Code 和 Codex。 */
export type AgentIntegrationKind = "claude" | "codex";

/** 本机 agent 配置与技能的当前状态；由桌面后端读取用户目录得到。 */
export type AgentIntegration = {
    kind: AgentIntegrationKind;
    name: string;
    detected: boolean;
    connected: boolean;
    skillInstalled: boolean;
    /** 上一次接入或断开没有清理完旧凭据，需要再操作一次。 */
    needsRetry: boolean;
};

export type AgentClientCli = {
    path: string;
    available: boolean;
    installCommand: string;
    /** 托管服务支持连接，外部工具所在电脑仍需另行安装程序。 */
    requiresLocalInstall?: boolean;
};

export type AgentClientList = {
    clients: AgentClient[];
    cli: AgentClientCli;
    /** 仅桌面形态返回；Web/服务端没有一键接入。 */
    integrations?: AgentIntegration[];
};

/**
 * 桌面端按客户端类型返回命令或配置。托管服务仅返回配置，令牌通过环境变量提供。
 */
export type AgentClientSetup = {
    kind: AgentClientKind;
    title: string;
    command?: string;
    json?: string;
};

export type AgentClientRegistration = {
    client: AgentClient;
    token: string;
    setup: AgentClientSetup;
};

async function manual<T>(send: (config: HttpRequestConfig) => Promise<T>): Promise<T> {
    if (isNativeDesktopRuntime()) return send({});
    const ticket = await ensureAgentUiSession();
    try {
        return await send({ headers: { "X-Beeftv-Ui-Session": ticket } });
    } catch (error) {
        // 登记可能已生效。只更换下次操作的票据，不能重放创建或撤销。
        if (error instanceof ApiError && error.reason === "assistant_ui_session_expired") resetAgentUiSession();
        throw error;
    }
}

export function listAgentClients(signal?: AbortSignal) {
    return manual(config => http.get<AgentClientList>("/agent-clients", { ...config, signal }));
}

export function createAgentClient(body: { kind: AgentClientKind; mode?: AgentClientMode; label?: string }, signal?: AbortSignal) {
    const payload = { kind: body.kind, ...(body.mode ? { mode: body.mode } : {}), ...(body.label ? { label: body.label } : {}) };
    return manual(config => http.post<AgentClientRegistration>("/agent-clients", payload, { ...config, signal }));
}

export async function revokeAgentClient(id: string) {
    const result = await manual(config => http.delete<{ revoked: boolean }>(`/agent-clients/${encodeURIComponent(id)}`, config));
    if (result?.revoked !== true) throw new Error("未能确认连接已断开，请刷新后核对");
    return result;
}

/** 桌面版一键接入：后端负责写入用户级配置和画布技能。 */
export function connectAgentIntegration(kind: AgentIntegrationKind) {
    return http.post<{ integration: AgentIntegration }>("/agent-clients/integrations", { kind });
}

/** 桌面版一键断开：先切断访问，再尽量移除对方里的 BeefTV 条目。 */
export function disconnectAgentIntegration(kind: AgentIntegrationKind) {
    return http.delete<{ integration: AgentIntegration; warning?: string }>(`/agent-clients/integrations/${encodeURIComponent(kind)}`);
}
