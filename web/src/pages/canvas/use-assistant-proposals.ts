import { useCallback, useRef, useState } from "react";
import { scopedLocalStorage } from "@/lib/user-scope";
import { confirmAssistantScriptProposal, rejectAssistantScriptProposal, type AssistantScriptProposal, type AssistantTurn } from "@/services/api/agent-assistant";
import { readStoredAssistantProposals } from "./canvas-assistant-recovery";

const PROPOSAL_STORAGE_KEY = "canvas:assistant-proposals";
const PROPOSAL_MEMORY = 200;

/** 同意与谢绝分别记录，避免刷新后重复询问。 */
export function dismissedProposalKey(proposalId: string) {
    return `${proposalId}:skipped`;
}

const readStoredProposals = () => readStoredAssistantProposals((key) => scopedLocalStorage.getItem(key), PROPOSAL_STORAGE_KEY);

type Options = {
    enabled: boolean;
    activeCanvasRef: { readonly current: string };
    runFor: (canvasId: string) => { sessionId: string | null; turns: AssistantTurn[] };
    rerenderIfActive: (canvasId: string) => void;
    loadHistory: (canvasId: string, sessionId?: string) => Promise<unknown>;
};

export function useAssistantProposals({ enabled, activeCanvasRef, runFor, rerenderIfActive, loadHistory }: Options) {
    const [handledProposals, setHandledProposals] = useState<Set<string>>(readStoredProposals);
    const [runningScriptProposalIds, setRunningScriptProposalIds] = useState<ReadonlySet<string>>(() => new Set());
    const [scriptProposalFeedback, setScriptProposalFeedback] = useState<Record<string, string>>({});

    const rememberProposal = useCallback((key: string) => {
        setHandledProposals((current) => {
            if (current.has(key)) return current;
            const next = new Set(current);
            next.add(key);
            const kept = [...next].slice(-PROPOSAL_MEMORY);
            scopedLocalStorage.setItem(PROPOSAL_STORAGE_KEY, JSON.stringify(kept));
            return new Set(kept);
        });
    }, []);
    const markProposalHandled = useCallback((proposalId: string) => rememberProposal(proposalId), [rememberProposal]);
    const markProposalDismissed = useCallback((proposalId: string) => rememberProposal(dismissedProposalKey(proposalId)), [rememberProposal]);

    const scriptDecisions = useRef(new Set<string>());
    const runScriptProposal = useCallback(async (proposal: AssistantScriptProposal, turnId: string, decision: boolean | "reject" = false) => {
        if (!enabled || scriptDecisions.current.has(proposal.proposalId)) return;
        const targetCanvas = activeCanvasRef.current;
        if (proposal.canvasId !== targetCanvas || proposal.turnId !== turnId) return;
        scriptDecisions.current.add(proposal.proposalId);
        setRunningScriptProposalIds((prev) => {
            const next = new Set(prev);
            next.add(proposal.proposalId);
            return next;
        });
        setScriptProposalFeedback((prev) => {
            if (!prev[proposal.proposalId]) return prev;
            const next = { ...prev };
            delete next[proposal.proposalId];
            return next;
        });
        try {
            const res = decision === "reject"
                ? await rejectAssistantScriptProposal(targetCanvas, turnId, proposal.proposalId)
                : await confirmAssistantScriptProposal(targetCanvas, turnId, proposal.proposalId, decision);
            rememberProposal(decision === "reject" ? dismissedProposalKey(proposal.proposalId) : proposal.proposalId);
            const current = runFor(targetCanvas);
            if (proposal.sessionId && current.sessionId !== proposal.sessionId) return;
            current.turns = current.turns.map((turn) =>
                turn.turnId === turnId
                    ? {
                          ...turn,
                          scriptProposals: (turn.scriptProposals || []).map((item) =>
                              item.proposalId === proposal.proposalId ? res.proposal : item,
                          ),
                      }
                    : turn,
            );
            rerenderIfActive(targetCanvas);
            await loadHistory(targetCanvas, current.sessionId ?? undefined);
        } catch (error) {
            const msg = error instanceof Error ? error.message : "未能保存脚本操作，请稍后重试。";
            setScriptProposalFeedback((prev) => ({ ...prev, [proposal.proposalId]: msg }));
        } finally {
            scriptDecisions.current.delete(proposal.proposalId);
            setRunningScriptProposalIds((prev) => {
                const next = new Set(prev);
                next.delete(proposal.proposalId);
                return next;
            });
        }
    }, [activeCanvasRef, enabled, loadHistory, rememberProposal, rerenderIfActive, runFor]);

    return {
        handledProposals,
        markProposalHandled,
        markProposalDismissed,
        runScriptProposal,
        runningScriptProposalIds,
        scriptProposalFeedback,
    };
}
