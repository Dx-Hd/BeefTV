import { App } from "antd";
import { useEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";

import { setActiveUserScope } from "@/lib/user-scope";
import { useTeamUpscale } from "@/pages/canvas/use-team-upscale";
import { recoverTask } from "@/services/api/task-center";
import type { TeamSession } from "@/services/api/team-member";
import { startTeamCanvasSession } from "@/services/team-canvas-session";
import { useCanvasStore, type CanvasProject } from "@/stores/canvas/use-canvas-store";
import { CanvasNodeType, type CanvasConnection, type CanvasNodeData } from "@/types/canvas";

const auth = { session: "fixture-session", member: { id: "member", teamId: "team", role: "editor", active: true, login: "fixture", displayName: "fixture" } } as TeamSession;
const session = startTeamCanvasSession(auth, "canvas");
setActiveUserScope(session.scope, { persist: false });
const output: CanvasNodeData = { id: "output", type: CanvasNodeType.Image, title: "超分结果", position: { x: 0, y: 0 }, width: 100, height: 100, metadata: { taskId: "task" } };
const processor: CanvasNodeData = { id: "processor", type: CanvasNodeType.Upscale, title: "超分", position: { x: 0, y: 0 }, width: 100, height: 100, metadata: {} };
const sources: CanvasNodeData[] = ["source-1", "source-2"].map(id => ({ id, type: CanvasNodeType.Image, title: id, position: { x: 0, y: 0 }, width: 100, height: 100, metadata: {} }));
const project = { id: "canvas", title: "画布", revision: 3, nodes: [output], connections: [], chatSessions: [], activeChatId: null, createdAt: "", updatedAt: "", backgroundMode: "grid", showImageInfo: false, viewport: { x: 0, y: 0, k: 1 }, directorScenes: [] } as CanvasProject;
useCanvasStore.setState({ projects: [project], hydrated: true });

function Harness() {
    const [nodes, setNodes] = useState([output]);
    const [connections, setConnections] = useState<CanvasConnection[]>([]);
    const nodesRef = useRef(nodes);
    const connectionsRef = useRef(connections);
    const { recoverTeamUpscaleNode, startTeamUpscaleBatch } = useTeamUpscale({
        projectId: "canvas", projectLoaded: true, nodesRef, connectionsRef, setNodes, setConnections,
        readLiveCanvasContent: () => ({ nodes: nodesRef.current, connections: connectionsRef.current, chatSessions: [], activeChatId: null }),
        saveCanvasProject: async () => true,
        retrieveTaskResult: async task => { await recoverTask(task.id); },
    });
    useEffect(() => {
        const fixture = {
            run: async (missing = false) => {
                try { await recoverTeamUpscaleNode(missing ? { ...output, metadata: {} } : output); return "retrieved"; }
                catch (error) { return error instanceof Error ? `${error.name}:${error.message}` : String(error); }
            },
            runBatch: async (empty = false) => {
                try { await startTeamUpscaleBatch(processor, empty ? [] : sources); return "done"; }
                catch (error) { return error instanceof Error ? `${error.name}:${error.message}` : String(error); }
            },
            switchAwayAndBack: () => { setActiveUserScope("fixture-away", { persist: false }); setActiveUserScope(session.scope, { persist: false }); },
        };
        (window as unknown as { upscaleHookFixture: typeof fixture }).upscaleHookFixture = fixture;
    }, [recoverTeamUpscaleNode, startTeamUpscaleBatch]);
    return <main>ready</main>;
}
createRoot(document.getElementById("root")!).render(<App><Harness /></App>);
