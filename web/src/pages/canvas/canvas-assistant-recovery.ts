import type { AssistantHistory } from "@/services/api/agent-assistant";

export type PendingAssistantRecovery = {
    sessionId: string | null;
    knownTurnIds: string[];
    text: string;
    selectedNodeIds: string[];
    turnId?: string;
};

/** Only a new, unambiguous receipt in the sending session can settle a lost stream. */
export function findRecoveredAssistantTurn(pending: PendingAssistantRecovery | null, history: AssistantHistory) {
    if (!pending?.sessionId || pending.sessionId !== history.sessionId) return undefined;
    const known = new Set(pending.knownTurnIds);
    const fresh = history.turns.filter((turn) => !known.has(turn.turnId) && (!pending.turnId || turn.turnId === pending.turnId));
    if (fresh.length !== 1) return undefined;
    const turn = fresh[0];
    if (turn.userText !== pending.text || JSON.stringify([...(turn.selectedNodeIds || [])].sort()) !== JSON.stringify([...pending.selectedNodeIds].sort())) return undefined;
    return turn;
}

export function isAssistantRequestAborted(error: unknown): boolean {
    if (error instanceof DOMException && error.name === "AbortError") return true;
    if (typeof error !== "object" || error === null) return false;
    const candidate = error as { code?: unknown; name?: unknown };
    return candidate.code === "ERR_CANCELED" || candidate.name === "CanceledError";
}

export function readStoredAssistantProposals(readItem: (key: string) => string | null, storageKey: string): Set<string> {
    try {
        const raw = readItem(storageKey);
        const parsed = raw ? (JSON.parse(raw) as unknown) : null;
        return new Set(Array.isArray(parsed) ? parsed.filter((item): item is string => typeof item === "string") : []);
    } catch {
        return new Set();
    }
}
