import type { AgentClient, AgentClientKind, AgentClientMode, AgentClientRegistration, AgentClientSetup, AgentIntegration, AgentIntegrationKind } from "@/services/api/agent-clients";

export const agentClientKinds: AgentClientKind[] = ["codex", "claude", "claude-desktop", "cursor", "other"];

const kindLabels: Record<AgentClientKind, string> = {
    codex: "Codex",
    claude: "Claude Code",
    "claude-desktop": "Claude Desktop",
    cursor: "Cursor",
    other: "其他 MCP 客户端",
};

const kindSummaries: Record<AgentClientKind, string> = {
    codex: "在终端里连接 Codex。",
    claude: "在终端里连接 Claude Code。",
    "claude-desktop": "在 Claude 桌面应用里连接。",
    cursor: "在 Cursor 的配置里连接。",
    other: "支持 MCP 的工具都能连。",
};

const modeLabels: Record<AgentClientMode, string> = {
    "read-only": "旧版只读连接",
    "read-write": "全部创作工具",
};

const modeSummaries: Record<AgentClientMode, string> = {
    "read-only": "此连接保持只读；重新连接后可使用全部创作工具。",
    "read-write": "可使用 BeefTV 的全部创作工具，操作审批由连接的 Agent 负责。",
};

export function agentClientKindLabel(kind: AgentClientKind | string) {
    return kindLabels[kind as AgentClientKind] || "其他 MCP 客户端";
}

export function agentClientKindSummary(kind: AgentClientKind) {
    return kindSummaries[kind];
}

export function agentClientModeLabel(mode: AgentClientMode | string, hosted = false) {
    if (hosted) return mode === "read-only" ? "只读" : mode === "read-write" ? "读写" : "权限未知";
    return modeLabels[mode as AgentClientMode] || modeLabels["read-only"];
}

export function agentClientModeSummary(mode: AgentClientMode, hosted = false) {
    if (hosted) return mode === "read-only"
        ? "允许工具读取当前工作区的内容，不能修改或提交生成任务。"
        : "允许工具修改、删除工作区内容和提交生成任务。生成按所选渠道计费，请在外部工具中确认每次付费操作。";
    return modeSummaries[mode];
}

export type AgentClientSetupBlock = {
    /** 待粘贴的整段内容；凭证只存在于这里，页面不再单独展示。 */
    text: string;
    format: "command" | "json" | "toml";
    instruction: string;
};

const COMMAND_INSTRUCTION = "粘贴到终端运行；Windows 请使用 PowerShell。连接时请保持 BeefTV 开启。";

const configInstructions: Record<AgentClientKind, string> = {
    codex: "粘贴到你使用的工具的 MCP 配置文件里。",
    claude: "粘贴到你使用的工具的 MCP 配置文件里。",
    "claude-desktop": "打开 Claude Desktop 的设置 → 开发者 → 编辑配置，将 beeftv 项合并到 mcpServers，保留已有服务，然后完全退出并重新打开 Claude。连接时请保持 BeefTV 开启。",
    cursor: "粘贴到 ~/.cursor/mcp.json。",
    other: "粘贴到你使用的工具的 MCP 配置文件里。",
};

/**
 * codex / claude 给一条终端命令，cursor / other 给一段配置。
 * 后端只会给出其中一种；若与类型不一致，按实际给到的那一种展示，避免页面空白。
 */
export function agentClientSetupBlock(setup: AgentClientSetup | undefined): AgentClientSetupBlock | null {
    if (!setup) return null;
    const command = setup.command?.trim() || "";
    const json = setup.json?.trim() || "";
    const prefersCommand = setup.kind === "codex" || setup.kind === "claude";
    const text = prefersCommand ? command || json : json || command;
    if (!text) return null;
    const format: "command" | "json" = text === command ? "command" : "json";
    return { text, format, instruction: format === "command" ? COMMAND_INSTRUCTION : configInstructions[setup.kind] || configInstructions.other };
}

const hostedInstructions: Record<AgentClientKind, string> = {
    codex: "将下方 TOML 合并到 Codex 的 ~/.codex/config.toml，再重启 Codex。",
    claude: "在 Claude Code 的用户配置中合并下方 mcpServers 项，保留已有服务，然后重启 Claude Code。",
    "claude-desktop": "打开 Claude Desktop 的设置 → 开发者 → 编辑配置，合并 mcpServers 中的 beefTV 项，保留已有服务，再完全退出并重新打开 Claude。",
    cursor: "将 mcpServers 中的 beefTV 项合并到 ~/.cursor/mcp.json，再启用该服务。",
    other: "将 mcpServers 中的 beefTV 项合并到所用工具的 MCP 配置，再启用该服务。",
};

/** 只展示当前站点签发给本次客户端的配置，令牌只能作为环境变量传入。 */
export function hostedAgentSetup(
    registration: AgentClientRegistration,
    kind: AgentClientKind,
    mode: AgentClientMode,
    site: string,
    apiBase: string,
): AgentClientSetupBlock | null {
    const { client, setup, token } = registration;
    if (!client || client.kind !== kind || client.mode !== mode || typeof client.id !== "string" || !/^[A-Za-z0-9._:-]{1,128}$/u.test(client.id)) return null;
    if (!setup?.json || setup.kind !== kind || setup.command || typeof token !== "string" || !/^[!-~]{1,4096}$/u.test(token)) return null;
    try {
        const origin = new URL(site);
        const api = new URL(apiBase, origin);
        const loopback = ["localhost", "127.0.0.1", "[::1]"].includes(api.hostname);
        if (api.origin !== origin.origin || (api.protocol !== "https:" && !(loopback && api.protocol === "http:"))) return null;
        if (api.username || api.password || api.search || api.hash || !api.pathname.endsWith("/api")) return null;
        const server = JSON.parse(setup.json)?.mcpServers?.beefTV;
        const args = ["--api-base", api.href, "--client-id", client.id];
        if (server?.command !== "beeftv-mcp" || JSON.stringify(server.args) !== JSON.stringify(args)
            || server.env?.BEEFTV_CLIENT_TOKEN !== token || args.some(arg => arg.includes(token))) return null;
        // 重建允许的字段，避免复制无关启动项、环境变量或可执行命令。
        const env = { BEEFTV_CLIENT_TOKEN: token };
        const text = kind === "codex"
            ? ['[mcp_servers.beefTV]', 'command = "beeftv-mcp"', `args = ${JSON.stringify(args)}`, "", "[mcp_servers.beefTV.env]", `BEEFTV_CLIENT_TOKEN = ${JSON.stringify(token)}`].join("\n")
            : JSON.stringify({ mcpServers: { beefTV: { command: "beeftv-mcp", args, env } } }, null, 2);
        return { text, format: kind === "codex" ? "toml" : "json", instruction: hostedInstructions[kind] };
    } catch {
        // 解析失败的原文可能含有令牌，不能回显或进入日志。
        return null;
    }
}

export function agentClientVerified(client: AgentClient) {
    const usedAt = Date.parse(client.lastUsedAt ?? "");
    const createdAt = Date.parse(client.createdAt);
    return Number.isFinite(usedAt) && usedAt > 0 && (!Number.isFinite(createdAt) || usedAt >= createdAt);
}

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

/** 最近使用：没用过要说没用过，不要显示一个假的时间。 */
export function agentClientLastUsedLabel(lastUsedAt: string | null | undefined, now: number = Date.now()) {
    if (!lastUsedAt) return "还没用过";
    const used = Date.parse(lastUsedAt);
    if (!Number.isFinite(used)) return "还没用过";
    const elapsed = now - used;
    if (elapsed < MINUTE) return "刚刚";
    if (elapsed < HOUR) return `${Math.floor(elapsed / MINUTE)} 分钟前`;
    if (elapsed < DAY) return `${Math.floor(elapsed / HOUR)} 小时前`;
    if (elapsed < 30 * DAY) return `${Math.floor(elapsed / DAY)} 天前`;
    return new Intl.DateTimeFormat("zh-CN", { year: "numeric", month: "long", day: "numeric" }).format(used);
}

export function agentClientDisplayLabel(client: AgentClient) {
    return client.label?.trim() || agentClientKindLabel(client.kind);
}

export function agentIntegrationKindLabel(kind: AgentIntegrationKind) {
    return kind === "claude" ? kindLabels.claude : kindLabels.codex;
}

/** 状态只说明本机事实：没检测到、已接入或还没接入。 */
export function agentIntegrationStatusLabel(integration: AgentIntegration) {
    if (integration.needsRetry) return "需要重试";
    if (integration.connected) return "已接入";
    return integration.detected ? "未接入" : "未检测到";
}

export type AgentIntegrationAction = "connect" | "disconnect" | "unavailable";

export function agentIntegrationAction(integration: AgentIntegration): AgentIntegrationAction {
    // A connected config can outlive the agent installation; always let the
    // user remove what BeefTV wrote. Retry also starts by cleaning up.
    if (integration.needsRetry || integration.connected) return "disconnect";
    return integration.detected ? "connect" : "unavailable";
}

/** 一行说清接入会发生什么、未检测到该怎么办、断开能恢复什么。 */
export function agentIntegrationHint(integration: AgentIntegration) {
    const name = integration.name || agentIntegrationKindLabel(integration.kind);
    if (integration.needsRetry) return "上一次没有清理完连接。再点一次断开即可重试。";
    if (integration.connected && !integration.detected) return `已接入，但这次没有检测到 ${name}。重新打开或重新安装 ${name} 后就会生效。`;
    if (!integration.detected) return `没有检测到 ${name} 的命令行。安装后打开一次，再回到这里。`;
    if (integration.connected && !integration.skillInstalled) return "已接入，但使用说明没有写入。请检查对应技能目录里是否已有同名内容。";
    if (integration.connected) return `已接入。打开 ${name} 就能使用 BeefTV 画布。`;
    return `接入后会在 ${name} 里添加 BeefTV，并装好一份画布使用说明。`;
}
