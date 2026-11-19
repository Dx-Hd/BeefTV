import { expect, test } from "bun:test";
import { streamAgentChat } from "@/services/api/agent-assistant";
import { matchesTeamAssistantQuote, type TeamAssistantQuote } from "@/services/api/team-assistant";
import { endTeamCanvasSession, startTeamCanvasSession } from "@/services/team-canvas-session";
import { teamAssistantMediaModelError } from "@/services/team-assistant-model";
import type { TeamSession } from "@/services/api/team-member";

const turnId = "a".repeat(48);
const sessionId = "durable:11111111-2222-3333-4444-555555555555";
const quote: TeamAssistantQuote = { turnId, sessionId, callId: `durable:${"b".repeat(64)}`, modelKey: "fixture::model", points: 7,
    canvasRevision: 1, maxOutputTokens: 80, configRevision: 2, rateRevision: 3 };

function team(role: "editor" | "viewer") {
    return startTeamCanvasSession({ session: "synthetic-token", member: { id: "member", teamId: "team", role, active: true } } as TeamSession, "canvas");
}

test("团队回合仅发送到团队地址并绑定报价和历史会话", async () => {
    const session = team("editor");
    const previous = globalThis.fetch;
    const calls: string[] = [];
    globalThis.fetch = async (input, init) => {
        const path = String(input);
        calls.push(path);
        expect(new Headers(init?.headers).get("Authorization")).toBe("Bearer synthetic-token");
        if (path === "/api/team/assistant/turns") return Response.json({ code: 0, data: { turnId } });
        if (path === "/api/team/assistant/chat") {
            const body = JSON.parse(String(init?.body));
            expect(body).toMatchObject({ canvasId: "canvas", turnId, sessionId, modelKey: "fixture::model", permissionMode: "read-only",
                references: [{ kind: "asset", id: "asset" }], attachments: [{ resourceId: "resource", assetId: "asset", kind: "image", name: "fixture.png" }] });
            return new Response([
                JSON.stringify({ type: "team_model_quote", quote }),
                JSON.stringify({ type: "turn_end", turnId, sessionId, reply: "完成", toolCalls: [], cancelled: false, error: null }),
            ].join("\n") + "\n");
        }
        throw new Error(`unexpected path ${path}`);
    };
    try {
        let seenTurn = "", seenQuote: TeamAssistantQuote | null = null;
        await streamAgentChat("canvas", "分析当前画布", { onTeamTurn: id => { seenTurn = id; }, onTeamModelQuote: value => { seenQuote = value; } },
            { sessionId, requestId: "request", modelKey: "fixture::model", permissionMode: "read-only", references: [{ kind: "asset", id: "asset" }],
                attachments: [{ resourceId: "resource", assetId: "asset", kind: "image", name: "fixture.png", mimeType: "image/png", bytes: 12, purpose: "analysis" }] });
        expect(seenTurn).toBe(turnId);
        expect(seenQuote).toEqual(quote);
        expect(matchesTeamAssistantQuote(seenQuote, turnId, sessionId)).toBe(true);
        expect(matchesTeamAssistantQuote(seenQuote, "other-turn", sessionId)).toBe(false);
        expect(matchesTeamAssistantQuote(seenQuote, turnId, "other-session")).toBe(false);
        expect(calls).toEqual(["/api/team/assistant/turns", "/api/team/assistant/chat"]);
        await streamAgentChat("canvas", "", {}, { sessionId, requestId: "attachment-only", modelKey: "fixture::model", permissionMode: "read-only",
            references: [{ kind: "asset", id: "asset" }], attachments: [{ resourceId: "resource", assetId: "asset", kind: "image", name: "fixture.png", mimeType: "image/png", bytes: 12, purpose: "analysis" }] });
        expect(calls).toEqual(["/api/team/assistant/turns", "/api/team/assistant/chat", "/api/team/assistant/turns", "/api/team/assistant/chat"]);
    } finally { globalThis.fetch = previous; endTeamCanvasSession(session); }
});

test("包含音频的当前输入和历史要求兼容模型", () => {
    const audio = { resourceId: "resource", kind: "audio" as const, name: "fixture.wav", mimeType: "audio/wav", bytes: 100, purpose: "analysis" as const };
    expect(teamAssistantMediaModelError("fixture::gemini-fixture", [audio], [])).toBe("");
    expect(teamAssistantMediaModelError("fixture::text-fixture", [audio], [])).toContain("支持原生音频");
    expect(teamAssistantMediaModelError("fixture::text-fixture", [], [{ attachments: [audio] }])).toContain("新建对话");
});

test("查看者及不支持的团队技能不会发起模型回合", async () => {
    const previous = globalThis.fetch;
    let calls = 0;
    globalThis.fetch = async () => { calls++; throw new Error("unexpected request"); };
    const viewer = team("viewer");
    try {
        await expect(streamAgentChat("canvas", "分析", {}, { sessionId, requestId: "request", modelKey: "fixture::model" })).rejects.toThrow();
        expect(calls).toBe(0);
    } finally { endTeamCanvasSession(viewer); }
    const editor = team("editor");
    try {
        await expect(streamAgentChat("canvas", "分析", {}, { sessionId, requestId: "request", modelKey: "fixture::model", skills: [{ skillId: "skill", versionId: "v1", contentHash: "hash" }] })).rejects.toThrow();
        expect(calls).toBe(0);
    } finally { endTeamCanvasSession(editor); globalThis.fetch = previous; }
});
