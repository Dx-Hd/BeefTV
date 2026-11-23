import { runArtCritiquePipeline } from "../../src/lib/art-critique/pipeline.ts";

const scene = { imageType: "landscape", style: [], subjects: [], intendedFocus: "风景", compositionType: [], lightingType: [], mood: "平静", estimatedIntent: "空间感", sceneDepth: "medium" };
const suggestion = { goal: "改善平衡", actions: ["调整左侧"], preserve: ["保留主体"], expectedEffect: "视觉更平衡" };
const responses = {
    analyze_art_scene: { scene },
    review_art_composition: { candidates: [{ id: "c1", checkId: "visual-balance", kind: "issue", category: "composition", title: "画面失衡", observation: "左侧重量明显", reason: "影响视觉平衡", evidence: ["左侧占据画面"], severity: 0.8, confidence: 0.9, targetDescription: "左侧" }] },
    review_art_color: { candidates: [] },
    review_art_lighting: { candidates: [] },
    review_art_structure: { candidates: [] },
    aggregate_art_critique: { summary: "需要调整", strengths: ["主体清楚"], issues: [{ id: "i1", category: "composition", title: "画面失衡", explanation: "左侧过重", severity: "high", confidence: 0.9, targetDescription: "左侧", suggestion, sourceCandidateIds: ["c1"] }], options: [] },
    ground_art_critique_issues: { targets: [{ issueId: "i1", target: { type: "box", points: [{ x: 0.1, y: 0.1 }, { x: 0.4, y: 0.6 }] }, groundingConfidence: 0.9 }] },
    verify_art_critique: { decisions: [{ issueId: "i1", verdict: "confirmed", confidence: 0.9, reason: "证据清楚" }] },
    generate_art_edit_prompts: { prompts: [{ issueId: "i1", editPrompt: "只调整左侧布局并保留主体。" }] },
};

export async function captureArtCritiqueContracts(texts, responseSet = responses, output) {
    const stages = {};
    const report = await runArtCritiquePipeline({ textModel: "fixture" }, { dataUrl: "resource:fixture", title: "fixture", sourceFingerprint: "fixture" }, {
        requestStage: async ({ messages, tool, toolName }) => {
            stages[toolName] = { system: messages[0].content, tool };
            if (texts) texts[toolName] = messages[1].content[0].text;
            return { content: JSON.stringify(responseSet[toolName]), toolCalls: [] };
        },
    });
    if (output) output.report = { ...report, createdAt: "2026-01-01T00:00:00Z" };
    return { version: "2026-08-v1", stages };
}

export async function captureMultiArtCritiqueFixture() {
    const secondCandidate = { id: "c2", checkId: "palette", kind: "issue", category: "color", title: "色彩过重", observation: "右侧颜色突出", reason: "干扰视觉层次", evidence: ["右侧色块明显"], severity: 0.6, confidence: 0.85, targetDescription: "右侧色块" };
    const secondSuggestion = { goal: "平衡色彩", actions: ["降低右侧饱和度"], preserve: ["保留主体色调"], expectedEffect: "视觉更统一" };
    const secondIssue = { id: "i2", category: "color", title: "色彩过重", explanation: "右侧过于鲜艳", severity: "medium", confidence: 0.85, targetDescription: "右侧色块", suggestion: secondSuggestion, sourceCandidateIds: ["c2"] };
    const secondTarget = { type: "box", points: [{ x: 0.6, y: 0.2 }, { x: 0.9, y: 0.7 }] };
    const optionCandidate = { id: "c3", checkId: "light-direction", kind: "option", category: "lighting", title: "柔和光线", observation: "光线比较锐利", reason: "可尝试另一种氛围", evidence: ["边缘光比较明显"], severity: 0.3, confidence: 0.8, targetDescription: "主体" };
    const option = { id: "o1", category: "lighting", title: "柔和光线", explanation: "可以尝试柔和光线", confidence: 0.8, suggestion: { goal: "调整氛围", actions: ["柔化边缘光"], preserve: ["保留主体"], expectedEffect: "气氛柔和" }, sourceCandidateIds: ["c3"] };
    const multi = {
        ...responses,
        review_art_color: { candidates: [secondCandidate] },
        review_art_lighting: { candidates: [optionCandidate] },
        aggregate_art_critique: { ...responses.aggregate_art_critique, issues: [secondIssue, ...responses.aggregate_art_critique.issues], options: [option] },
        ground_art_critique_issues: { targets: [{ issueId: "i2", target: secondTarget, groundingConfidence: 0.85 }, ...responses.ground_art_critique_issues.targets] },
        verify_art_critique: { decisions: [{ issueId: "i2", verdict: "uncertain", confidence: 0.8, reason: "可能属于风格" }, ...responses.verify_art_critique.decisions] },
        generate_art_edit_prompts: { prompts: [{ issueId: "i2", editPrompt: "仅降低右侧色块饱和度。" }, ...responses.generate_art_edit_prompts.prompts] },
    };
    const texts = {}, output = {};
    await captureArtCritiqueContracts(texts, multi, output);
    return { texts, responses: multi, report: output.report };
}

export async function captureOptionArtCritiqueFixture() {
    const optionCandidate = { id: "c3", checkId: "light-direction", kind: "option", category: "lighting", title: "柔和光线", observation: "光线比较锐利", reason: "可尝试另一种氛围", evidence: ["边缘光比较明显"], severity: 0.3, confidence: 0.8, targetDescription: "主体" };
    const option = { id: "o1", category: "lighting", title: "柔和光线", explanation: "可以尝试柔和光线", confidence: 0.8, suggestion: { goal: "调整氛围", actions: ["柔化边缘光"], preserve: ["保留主体"], expectedEffect: "气氛柔和" }, sourceCandidateIds: ["c3"] };
    const optionOnly = { ...responses, review_art_composition: { candidates: [] }, review_art_lighting: { candidates: [optionCandidate] }, aggregate_art_critique: { summary: "可尝试不同氛围", strengths: ["主体清楚"], issues: [], options: [option] } };
    const texts = {}, output = {};
    await captureArtCritiqueContracts(texts, optionOnly, output);
    return { texts, responses: optionOnly, report: output.report };
}

if (import.meta.main) {
    const texts = {};
    const contract = await captureArtCritiqueContracts(texts);
    await Bun.write(new URL("../../../backend/internal/team/art_critique_contract.json", import.meta.url), `${JSON.stringify(contract, null, 2)}\n`);
    await Bun.write(new URL("../../../backend/internal/team/art_critique_test_texts.json", import.meta.url), `${JSON.stringify(texts, null, 2)}\n`);
    await Bun.write(new URL("../../../backend/internal/team/art_critique_test_multi.json", import.meta.url), `${JSON.stringify(await captureMultiArtCritiqueFixture(), null, 2)}\n`);
    await Bun.write(new URL("../../../backend/internal/team/art_critique_test_option.json", import.meta.url), `${JSON.stringify(await captureOptionArtCritiqueFixture(), null, 2)}\n`);
}
