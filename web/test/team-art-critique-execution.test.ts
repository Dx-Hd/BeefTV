import { expect, test } from "bun:test";
import { executeTeamArtCritique, type TeamArtCritiqueJournal, type TeamArtCritiqueQuote, type TeamArtCritiqueReceipt, type TeamArtCritiqueStageRequest, type TeamArtCritiqueTransport } from "../src/services/team-art-critique-execution";
import { endTeamCanvasSession, startTeamCanvasSession, type TeamCanvasSession } from "../src/services/team-canvas-session";
import { setActiveUserScope } from "../src/lib/user-scope";

const digest = "a".repeat(64);
const scene = { imageType: "landscape", style: [], subjects: [], intendedFocus: "风景", compositionType: [], lightingType: [], mood: "平静", estimatedIntent: "空间感", sceneDepth: "medium" };

function session(role: "editor" | "viewer" = "editor") {
    const current = startTeamCanvasSession({ session: "fixture-session", member: { id: "member", teamId: "team", login: "fixture", displayName: "测试", role, active: true } }, "canvas");
    setActiveUserScope(current.scope, { persist: false });
    return current;
}

function fixture(current: TeamCanvasSession) {
    const attempts = new Map<string, string>();
    const receipts = new Map<string, { request: string; receipt: TeamArtCritiqueReceipt }>();
    const submitted: string[] = [];
    const confirmed: string[] = [];
    const resumed: string[] = [];
    let inFlight = 0;
    let maximum = 0;
    let behavior: "normal" | "disconnect-received" | "disconnect-missing" | "disconnect-ready" = "normal";
    let resultFor = (stage: string): unknown => stage === "analyze_art_scene" ? { scene } : { candidates: [] };
    const received = (request: TeamArtCritiqueStageRequest, confirmation: string): TeamArtCritiqueReceipt => ({ state: "received", operationId: request.operationId, stage: request.stage, confirmation, resourceId: "image", contentSha256: digest, canvasRevision: request.canvasRevision, configRevision: 1, response: { content: "", toolCalls: [{ id: request.stage, type: "function", function: { name: request.stage, arguments: JSON.stringify(resultFor(request.stage)) } }] } });
    const journal: TeamArtCritiqueJournal = {
        attempted: async (key) => attempts.get(key) ?? null,
        markAttempted: async (key, confirmation) => { attempts.set(key, confirmation); },
    };
    const transport: TeamArtCritiqueTransport = {
        lookup: async (_session, _runId, request) => {
            const found = receipts.get(request.operationId);
            if (found && found.request !== JSON.stringify(request)) throw new Error("原调用请求已变化");
            return found?.receipt ?? { state: "missing" };
        },
        quote: async (_session, request): Promise<TeamArtCritiqueQuote> => ({
            operationId: request.operationId, canvasId: request.canvasId, canvasRevision: request.canvasRevision,
            nodeId: request.nodeId, sourceNodeId: request.sourceNodeId, resourceId: "image", contentSha256: digest,
            configRevision: 1, pricing: { modelKey: request.modelKey, stage: request.stage, rateRevision: 1, points: 5 }, confirmation: digest,
        }),
        submit: async (_session, _runId, request, quote) => {
            submitted.push(request.stage);
            inFlight += 1;
            maximum = Math.max(maximum, inFlight);
            await Promise.resolve();
            inFlight -= 1;
            const receipt = received(request, quote.confirmation);
            if (behavior === "disconnect-ready") receipts.set(request.operationId, { request: JSON.stringify(request), receipt: { state: "ready", operationId: request.operationId, stage: request.stage, confirmation: quote.confirmation } });
            else if (behavior !== "disconnect-missing") receipts.set(request.operationId, { request: JSON.stringify(request), receipt });
            if (behavior !== "normal") { behavior = "normal"; throw new Error("模拟断线"); }
            return receipt;
        },
        resume: async (_session, _runId, request) => {
            resumed.push(request.stage);
            const item = receipts.get(request.operationId);
            if (!item || item.request !== JSON.stringify(request) || item.receipt.state !== "ready") throw new Error("原批改调用不可恢复");
            const result = received(request, item.receipt.confirmation);
            receipts.set(request.operationId, { request: JSON.stringify(request), receipt: result });
            return result;
        },
    };
    const input = {
        session: current, runId: "run", nodeId: "critique", sourceNodeId: "source", resourceId: "image", canvasRevision: 1,
        modelKey: "fixture::vision", maxOutputTokens: 100, title: "测试", sourceFingerprint: "source", signal: new AbortController().signal,
        confirm: async (quote: TeamArtCritiqueQuote) => { confirmed.push(quote.pricing.stage); return true; }, transport, journal,
    };
    return { input, submitted, confirmed, resumed, receipts, attempts, maximum: () => maximum, setBehavior: (value: typeof behavior) => { behavior = value; }, setResult: (value: typeof resultFor) => { resultFor = value; } };
}

test("团队批改复用个人多阶段解析但逐次确认和串行提交", async () => {
    const current = session();
    try {
        const f = fixture(current);
        const report = await executeTeamArtCritique(f.input);
        expect(report.scene?.imageType).toBe("landscape");
        expect(f.submitted).toEqual(["analyze_art_scene", "review_art_composition", "review_art_color", "review_art_lighting", "review_art_structure"]);
        expect(f.confirmed).toEqual(f.submitted);
        expect(f.maximum()).toBe(1);
    } finally { endTeamCanvasSession(current); }
});

test("包含问题的完整九阶段均单独确认并串行执行", async () => {
    const current = session();
    try {
        const f = fixture(current);
        const suggestion = { goal: "改善平衡", actions: ["调整左侧"], preserve: ["保留主体"], expectedEffect: "视觉更平衡" };
        f.setResult(stage => {
            if (stage === "analyze_art_scene") return { scene };
            if (stage === "review_art_composition") return { candidates: [{ id: "c1", checkId: "visual-balance", kind: "issue", category: "composition", title: "画面失衡", observation: "左侧重量明显", reason: "影响视觉平衡", evidence: ["左侧主体占据大部分画面"], severity: 0.8, confidence: 0.9, targetDescription: "左侧" }] };
            if (stage === "aggregate_art_critique") return { summary: "需要调整", strengths: ["主体清楚"], issues: [{ id: "i1", category: "composition", title: "画面失衡", explanation: "左侧过重", severity: "high", confidence: 0.9, targetDescription: "左侧", suggestion, sourceCandidateIds: ["c1"] }], options: [] };
            if (stage === "ground_art_critique_issues") return { targets: [{ issueId: "i1", target: { type: "global", points: [] }, groundingConfidence: 0.9 }] };
            if (stage === "verify_art_critique") return { decisions: [{ issueId: "i1", verdict: "confirmed", confidence: 0.9, reason: "证据清楚" }] };
            if (stage === "generate_art_edit_prompts") return { prompts: [{ issueId: "i1", editPrompt: "只调整左侧布局并保留主体。" }] };
            return { candidates: [] };
        });
        const report = await executeTeamArtCritique(f.input);
        expect(f.submitted).toEqual(["analyze_art_scene", "review_art_composition", "review_art_color", "review_art_lighting", "review_art_structure", "aggregate_art_critique", "ground_art_critique_issues", "verify_art_critique", "generate_art_edit_prompts"]);
        expect(f.confirmed).toEqual(f.submitted);
        expect(f.maximum()).toBe(1);
        expect(report.issues[0].editPrompt).toContain("调整左侧");
    } finally { endTeamCanvasSession(current); }
});

test("断线后仅取回原回执，不会重复购买", async () => {
    const current = session();
    try {
        const f = fixture(current);
        f.setBehavior("disconnect-received");
        await expect(executeTeamArtCritique(f.input)).rejects.toThrow("模拟断线");
        expect(f.submitted).toEqual(["analyze_art_scene"]);
        const report = await executeTeamArtCritique(f.input);
        expect(report.scene?.imageType).toBe("landscape");
        expect(f.submitted.filter((stage) => stage === "analyze_art_scene")).toHaveLength(1);
        expect(f.confirmed.filter((stage) => stage === "analyze_art_scene")).toHaveLength(1);
    } finally { endTeamCanvasSession(current); }
});

test("已确认但尚未发送的原阶段可以安全恢复", async () => {
    const current = session();
    try {
        const f = fixture(current);
        f.setBehavior("disconnect-ready");
        await expect(executeTeamArtCritique(f.input)).rejects.toThrow("模拟断线");
        expect(f.submitted).toEqual(["analyze_art_scene"]);
        const report = await executeTeamArtCritique(f.input);
        expect(report.scene?.imageType).toBe("landscape");
        expect(f.resumed).toEqual(["analyze_art_scene"]);
        expect(f.confirmed.filter((stage) => stage === "analyze_art_scene")).toHaveLength(1);
        expect(f.submitted.filter((stage) => stage === "analyze_art_scene")).toHaveLength(1);
    } finally { endTeamCanvasSession(current); }
});

test("待发送阶段确认信息不符或状态未知时不会恢复发送", async () => {
    for (const state of ["mismatch", "unknown"] as const) {
        const current = session();
        try {
            const f = fixture(current);
            f.setBehavior("disconnect-ready");
            await expect(executeTeamArtCritique(f.input)).rejects.toThrow("模拟断线");
            const saved = f.receipts.get("run:analyze_art_scene")!;
            if (saved.receipt.state !== "ready") throw new Error("合成回执无效");
            if (state === "mismatch") saved.receipt.confirmation = "b".repeat(64);
            else saved.receipt = { state: "unknown", operationId: saved.receipt.operationId, stage: saved.receipt.stage };
            await expect(executeTeamArtCritique(f.input)).rejects.toThrow(state === "mismatch" ? "确认信息不匹配" : "尚未确认结果");
            expect(f.resumed).toEqual([]);
            expect(f.submitted).toEqual(["analyze_art_scene"]);
        } finally { endTeamCanvasSession(current); }
    }
});

test("素材字节或模型配置变化时不继续购买后续阶段", async () => {
    for (const changed of ["content", "config"] as const) {
        const current = session();
        try {
            const f = fixture(current);
            const quote = f.input.transport.quote;
            f.input.transport.quote = async (...args) => {
                const value = await quote(...args);
                if (args[1].stage !== "analyze_art_scene") {
                    if (changed === "content") value.contentSha256 = "b".repeat(64);
                    else value.configRevision += 1;
                }
                return value;
            };
            await expect(executeTeamArtCritique(f.input)).rejects.toThrow("素材或模型配置已变化");
            expect(f.submitted).toEqual(["analyze_art_scene"]);
            expect(f.confirmed).toEqual(["analyze_art_scene"]);
        } finally { endTeamCanvasSession(current); }
    }
});

test("原回执的确认信息变化时不能恢复或重复购买", async () => {
    const current = session();
    try {
        const f = fixture(current);
        f.setBehavior("disconnect-received");
        await expect(executeTeamArtCritique(f.input)).rejects.toThrow("模拟断线");
        const saved = f.receipts.get("run:analyze_art_scene")!;
        if (saved.receipt.state !== "received") throw new Error("合成回执无效");
        saved.receipt.confirmation = "b".repeat(64);
        await expect(executeTeamArtCritique(f.input)).rejects.toThrow("确认信息不匹配");
        expect(f.submitted).toEqual(["analyze_art_scene"]);
    } finally { endTeamCanvasSession(current); }
});

test("回执缺失或发送未知时停止后续阶段，恢复时不重发", async () => {
    const current = session();
    try {
        const f = fixture(current);
        f.setBehavior("disconnect-missing");
        await expect(executeTeamArtCritique(f.input)).rejects.toThrow("模拟断线");
        await expect(executeTeamArtCritique(f.input)).rejects.toThrow("不能重复提交");
        expect(f.submitted).toEqual(["analyze_art_scene"]);
    } finally { endTeamCanvasSession(current); }
});

test("拒绝积分确认不会提交任何阶段", async () => {
    const current = session();
    try {
        const f = fixture(current);
        await expect(executeTeamArtCritique({ ...f.input, confirm: async () => false })).rejects.toThrow("已取消");
        expect(f.submitted).toEqual([]);
        expect(f.attempts.size).toBe(0);
    } finally { endTeamCanvasSession(current); }
});

test("作用域切出再切回后旧确认不能提交", async () => {
    const current = session();
    const f = fixture(current);
    let notify!: () => void;
    let release!: (accepted: boolean) => void;
    const waiting = new Promise<void>((resolve) => { notify = resolve; });
    const approval = new Promise<boolean>((resolve) => { release = resolve; });
    const run = executeTeamArtCritique({ ...f.input, confirm: async () => { notify(); return approval; } });
    await waiting;
    try {
        setActiveUserScope("other-scope", { persist: false });
        setActiveUserScope(current.scope, { persist: false });
        release(true);
        await expect(run).rejects.toMatchObject({ name: "AbortError" });
        expect(f.submitted).toEqual([]);
        expect(f.attempts.size).toBe(0);
    } finally { endTeamCanvasSession(current); }
});

test("同一成员重新登录后旧确认不能提交", async () => {
    const current = session();
    const f = fixture(current);
    let notify!: () => void;
    let release!: (accepted: boolean) => void;
    const waiting = new Promise<void>((resolve) => { notify = resolve; });
    const approval = new Promise<boolean>((resolve) => { release = resolve; });
    const run = executeTeamArtCritique({ ...f.input, confirm: async () => { notify(); return approval; } });
    await waiting;
    endTeamCanvasSession(current);
    const replacement = session();
    try {
        release(true);
        await expect(run).rejects.toMatchObject({ name: "AbortError" });
        expect(f.submitted).toEqual([]);
        expect(f.attempts.size).toBe(0);
    } finally { endTeamCanvasSession(replacement); }
});

test("请求返回前重新登录只允许恢复原回执", async () => {
    const current = session();
    const f = fixture(current);
    let notify!: () => void;
    let release!: () => void;
    const received = new Promise<void>((resolve) => { notify = resolve; });
    const waiting = new Promise<void>((resolve) => { release = resolve; });
    const submit = f.input.transport.submit;
    f.input.transport.submit = async (...args) => {
        const receipt = await submit(...args);
        notify();
        await waiting;
        return receipt;
    };
    const run = executeTeamArtCritique(f.input);
    await received;
    endTeamCanvasSession(current);
    const replacement = session();
    try {
        release();
        await expect(run).rejects.toMatchObject({ name: "AbortError" });
        expect(f.submitted).toEqual(["analyze_art_scene"]);
        await executeTeamArtCritique({ ...f.input, session: replacement });
        expect(f.submitted.filter((stage) => stage === "analyze_art_scene")).toHaveLength(1);
        expect(f.submitted).toHaveLength(5);
    } finally { endTeamCanvasSession(replacement); }
});

test("查看者无法启动团队批改", async () => {
    const current = session("viewer");
    try {
        const f = fixture(current);
        await expect(executeTeamArtCritique(f.input)).rejects.toThrow("成员权限无效");
        expect(f.submitted).toEqual([]);
    } finally { endTeamCanvasSession(current); }
});
