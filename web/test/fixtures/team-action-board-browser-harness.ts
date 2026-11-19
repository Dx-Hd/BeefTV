import localforage from "localforage";
import { setActiveUserScope } from "@/lib/user-scope";
import { executeTeamActionBoards } from "@/pages/canvas/team-canvas-action-boards";
import { readTeamCanvasProject } from "@/services/team-canvas-repository";
import { loadTeamCanvasCatalog, teamCanvasCatalog } from "@/services/team-canvas-models";
import { startTeamCanvasSession } from "@/services/team-canvas-session";
import { teamCanvasIntentKey } from "@/services/team-canvas-generation";
import { recordCanvasDocumentBase, useCanvasStore } from "@/stores/canvas/use-canvas-store";
import { teamCanvasModelConfig } from "@/stores/use-config-store";
import type { CanvasConnection, CanvasNodeData } from "@/types/canvas";

const fixture = (window as any).actionFixture as { token: string; teamId: string; memberId: string; role: "editor" | "viewer"; canvasId: string };
const auth = { session: fixture.token, member: { id: fixture.memberId, teamId: fixture.teamId, login: "fixture", displayName: "Fixture", role: fixture.role, active: true } };
const session = startTeamCanvasSession(auth, fixture.canvasId);
setActiveUserScope(session.scope, { persist: false });
const status = document.getElementById("status")!;

async function setup() {
    const project = await readTeamCanvasProject(session, session.canvasId);
    useCanvasStore.setState({ projects: [project] });
    recordCanvasDocumentBase(project, session.scope);
    await loadTeamCanvasCatalog(session);
    if (teamCanvasCatalog(session).status !== "ready") throw new Error("团队模型目录不可用");
    const config = teamCanvasModelConfig(teamCanvasCatalog(session));
    const nodesRef = { current: project.nodes };
    const connectionsRef = { current: project.connections };
    (window as any).switchActionScope = () => {
        setActiveUserScope("other-team", { persist: false });
        useCanvasStore.setState({ projects: [{ ...project, title: "其他团队同编号画布", nodes: [], connections: [] }] });
    };
    (window as any).restoreActionScope = () => {
        setActiveUserScope(session.scope, { persist: false });
        useCanvasStore.setState({ projects: [project] });
        recordCanvasDocumentBase(project, session.scope);
    };
    (window as any).currentActionCanvas = () => useCanvasStore.getState().openProject(session.canvasId);
    (window as any).holdActionIntentRead = () => {
        const original = localforage.getItem;
        let release!: () => void;
        const gate = new Promise<void>((resolve) => { release = resolve; });
        (window as any).actionIntentHeld = false;
        (window as any).releaseActionIntentRead = () => { localforage.getItem = original; release(); };
        localforage.getItem = (async (key: string) => {
            const value = await original.call(localforage, key);
            if (key === teamCanvasIntentKey(session) && value) {
                (window as any).actionIntentHeld = true;
                await gate;
            }
            return value;
        }) as typeof localforage.getItem;
    };
    document.getElementById("generate")!.addEventListener("click", () => {
        void (async () => {
            status.textContent = "working";
            const result = await executeTeamActionBoards({
                session, scriptNodeId: "script", config, nodesRef, connectionsRef,
                setNodes: (value) => { nodesRef.current = typeof value === "function" ? value(nodesRef.current) : value as CanvasNodeData[]; },
                setConnections: (value) => { connectionsRef.current = typeof value === "function" ? value(connectionsRef.current) : value as CanvasConnection[]; },
                signal: new AbortController().signal,
                confirm: async (quote) => {
                    (window as any).lastActionQuote = quote;
                    status.textContent = `quote:${quote.totalPoints}`;
                    return new Promise<boolean>((resolve) => { (window as any).answerActionQuote = resolve; });
                },
            });
            status.textContent = result.recovered ? "recovered" : result.submitted ? "submitted" : "cancelled";
        })().catch((error: unknown) => { status.textContent = `error:${error instanceof Error ? error.message : String(error)}`; });
    });
    status.textContent = "ready";
}

void setup().catch((error: unknown) => { status.textContent = `setup-error:${error instanceof Error ? error.message : String(error)}`; });
