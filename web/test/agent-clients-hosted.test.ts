import { afterEach, expect, test } from "bun:test";

import { agentClientModeLabel, agentClientModeSummary, agentClientVerified, hostedAgentSetup } from "@/pages/agents/agent-client-presentation";
import { resetAgentUiSession } from "@/services/api/agent-assistant";
import { createAgentClient, listAgentClients, revokeAgentClient, type AgentClientKind, type AgentClientRegistration } from "@/services/api/agent-clients";
import { apiBaseURL, apiClient, configureApiRuntime } from "@/services/api/request";

const original = apiClient.defaults.adapter;
const previousBase = apiBaseURL;
afterEach(() => {
    resetAgentUiSession();
    apiClient.defaults.adapter = original;
    configureApiRuntime(previousBase);
});

const site = "https://local.invalid/agents";
const endpoint = "https://local.invalid/api";
const token = "one-time-client-credential";
const args = ["--api-base", endpoint, "--client-id", "r1"];
const server = { command: "beeftv-mcp", args, env: { BEEFTV_CLIENT_TOKEN: token } };

function registration(kind: AgentClientKind, entry = server): AgentClientRegistration {
    return {
        client: { id: "r1", label: "外部工具", kind, mode: "read-only", createdAt: "2026-10-01T03:00:00Z", lastUsedAt: null },
        token, setup: { kind, title: "接入", json: JSON.stringify({ mcpServers: { beefTV: entry } }) },
    };
}

test("托管管理使用 UI 票据，过期后由下次用户操作换新，未知写入结果不重放", async () => {
    configureApiRuntime("/api");
    const calls: Array<{ url: string; method?: string; ticket: unknown; body?: unknown }> = [];
    let issued = 0;
    let fail = true;
    let revoked = false;
    apiClient.defaults.adapter = async config => {
        const url = config.url || "";
        const body = typeof config.data === "string" ? JSON.parse(config.data) : config.data;
        const ok = (data: unknown, code = 0, reason = "") => ({ status: 200, statusText: "OK", headers: {}, config, data: { code, data, reason, msg: code ? "expired" : "ok" } });
        if (url === "/assistant/ui-session") {
            issued++;
            return ok({ token: "ticket-" + issued, expiresAt: new Date(Date.now() + 360000).toISOString() });
        }
        calls.push({ url, method: config.method, ticket: config.headers.get("X-Beeftv-Ui-Session"), body });
        if (config.method === "get") return ok({ clients: [], cli: { available: true, requiresLocalInstall: true, installCommand: "", path: "beeftv-mcp" } });
        if (config.method === "delete") return ok({ revoked });
        if (fail) return ok(null, 403, "assistant_ui_session_expired");
        return ok(registration("codex"));
    };
    expect((await listAgentClients()).cli.requiresLocalInstall).toBe(true);
    await expect(createAgentClient({ kind: "codex", mode: "read-write" })).rejects.toMatchObject({ reason: "assistant_ui_session_expired" });
    expect(issued).toBe(1);
    expect(calls).toHaveLength(2);
    expect(calls[1]).toMatchObject({ body: { kind: "codex", mode: "read-write" }, ticket: "ticket-1" });
    fail = false;
    await createAgentClient({ kind: "codex", mode: "read-only" });
    expect(calls[2]).toMatchObject({ ticket: "ticket-2", body: { mode: "read-only" } });
    await expect(revokeAgentClient("r1")).rejects.toThrow("未能确认");
    revoked = true;
    await revokeAgentClient("r1");
    expect(calls.at(-1)).toMatchObject({ method: "delete", url: "/agent-clients/r1", ticket: "ticket-2" });
    expect(issued).toBe(2);
    expect(calls[0].ticket).toBe("ticket-1");
    expect(JSON.stringify(calls)).not.toContain(token);
});

test("托管模式生成可以解析的 Codex TOML，其余客户端用 JSON，凭据仅在 env 内", () => {
    for (const kind of ["codex", "claude", "claude-desktop", "cursor", "other"] as const) {
        const item = registration(kind);
        const block = hostedAgentSetup(item, kind, "read-only", site, "/api");
        expect(block?.format).toBe(kind === "codex" ? "toml" : "json");
        const config = block!.format === "toml" ? Bun.TOML.parse(block!.text).mcp_servers : JSON.parse(block!.text).mcpServers;
        expect(config).toEqual({ beefTV: server });
        expect(block!.text.split(token)).toHaveLength(2);
    }
    expect(agentClientModeLabel("read-only", true)).toBe("只读");
    expect(agentClientModeSummary("read-write", true)).toContain("计费");
});

test("不复制跨站、明文远端、错客户端、授权升级或混入命令行令牌的接入内容", () => {
    const parse = (value: AgentClientRegistration) => hostedAgentSetup(value, "codex", "read-only", site, "/api");
    const item = registration("codex");
    for (const changed of [
        { ...server, command: "unexpected" },
        { ...server, args: [...args, token] },
        { ...server, args: ["--api-base", "https://other.invalid/api", "--client-id", "r1"] },
        { ...server, args: ["--api-base", endpoint, "--client-id", "wrong"] },
        { ...server, env: { BEEFTV_CLIENT_TOKEN: "wrong" } },
    ]) expect(parse(registration("codex", changed))).toBeNull();
    expect(parse({ ...item, client: { ...item.client, mode: "read-write" } })).toBeNull();
    expect(parse({ ...item, setup: { ...item.setup, command: "untrusted" } })).toBeNull();
    expect(hostedAgentSetup(item, "codex", "read-only", "http://local.invalid", "/api")).toBeNull();
    expect(hostedAgentSetup(item, "codex", "read-only", "https://other.invalid", endpoint)).toBeNull();
});

test("只有当前登记之后的有效访问时间才能证明连接已验证", () => {
    const { client } = registration("codex");
    for (const lastUsedAt of [null, "", "not-a-time", "2026-10-01T01:00:00Z"]) {
        expect(agentClientVerified({ ...client, lastUsedAt })).toBe(false);
    }
    expect(agentClientVerified({ ...client, lastUsedAt: "2026-10-01T03:10:00Z" })).toBe(true);
});
