import { create } from "zustand";
import { getTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import type { TeamWorkflowRun } from "@/services/api/team-canvas-workflow-runs";

export type TeamWorkflowState = {
    phase: "loading" | "idle" | "working" | "ready" | "error";
    run?: TeamWorkflowRun;
    review?: boolean;
    error?: string;
};

const initial: TeamWorkflowState = { phase: "loading" };
const inactive: TeamWorkflowState = { phase: "idle" };
const sessions = new WeakMap<TeamCanvasSession, number>();
let nextSession = 0;
const key = (session: TeamCanvasSession, instanceId: string) => {
    if (!sessions.has(session)) sessions.set(session, ++nextSession);
    return JSON.stringify([sessions.get(session), session.auth.member.teamId, session.auth.member.id, session.canvasId, instanceId]);
};

type State = { entries: Record<string, TeamWorkflowState>; set(session: TeamCanvasSession, instanceId: string, value: TeamWorkflowState): void };
const useWorkflowState = create<State>((set) => ({ entries: {}, set: (session, instanceId, value) => set((current) => ({ entries: { ...current.entries, [key(session, instanceId)]: value } })) }));

export function useTeamWorkflowState(instanceId: string | undefined) {
    const session = getTeamCanvasSession();
    return useWorkflowState((state) => session && instanceId ? state.entries[key(session, instanceId)] || initial : inactive);
}

export function teamWorkflowState(session: TeamCanvasSession, instanceId: string) {
    return useWorkflowState.getState().entries[key(session, instanceId)] || initial;
}

export function setTeamWorkflowState(session: TeamCanvasSession, instanceId: string, value: TeamWorkflowState) {
    useWorkflowState.getState().set(session, instanceId, value);
}

export function teamWorkflowLocked(instanceId: string | undefined) {
    const session = getTeamCanvasSession();
    if (!session || !instanceId) return false;
    const state = teamWorkflowState(session, instanceId);
    return state.phase === "loading" || state.phase === "working" || state.phase === "error" || Boolean(state.review) || Boolean(state.run && ["waiting_confirmation", "waiting_next", "checking", "running"].includes(state.run.status));
}
