import { App } from "antd";
import { useState } from "react";
import { createRoot } from "react-dom/client";
import { CanvasTranscriptionControls } from "@/components/canvas/canvas-transcription-controls";
import { CanvasSubtitleDialog } from "@/components/canvas/canvas-subtitle-dialog";
import { defaultConfig } from "@/stores/use-config-store";
import { getActiveUserScope, setActiveUserScope, setWorkspaceStorageScope } from "@/lib/user-scope";
import type { CanvasNodeData } from "@/types/canvas";
import { endTeamCanvasSession, getTeamCanvasSession, startTeamCanvasSession } from "@/services/team-canvas-session";
import { useCanvasStore, type CanvasProject } from "@/stores/canvas/use-canvas-store";
import type { TeamSession } from "@/services/api/team-member";
import type { SrtEntry } from "@/types/timeline";

type Fixture = { editor: TeamSession; other: TeamSession; viewer: TeamSession; foreign: TeamSession; canvasId: string; nodeId: string; resourceId: string; assetId?: string; kind?: "audio" | "video" };
const fixture = await fetch("/__transcription_fixture").then((response) => response.json()) as Fixture;
const params = new URLSearchParams(location.search);
const role = params.get("role") || "editor";
const showDialog = params.has("dialog");
const node = { id: fixture.nodeId, type: fixture.kind || "audio", title: "测试音频", position: { x: 0, y: 0 }, width: 200, height: 100, metadata: { storageKey: `resource:${fixture.resourceId}`, assetId: fixture.assetId || "fixture-audio-asset" } } as CanvasNodeData;
useCanvasStore.setState({ projects: [{ id: fixture.canvasId, revision: 1, title: "测试画布", nodes: [node], connections: [], chatSessions: [], activeChatId: null, createdAt: "", updatedAt: "", backgroundMode: "dots", showImageInfo: false, viewport: { x: 0, y: 0, k: 1 }, directorScenes: [] } as CanvasProject] });
if (role !== "personal") {
    const session = startTeamCanvasSession(role === "viewer" ? fixture.viewer : role === "other" ? fixture.other : role === "foreign" ? fixture.foreign : fixture.editor, fixture.canvasId);
    setWorkspaceStorageScope(session.scope, { persist: false });
}

function FixtureApp() {
    const [open, setOpen] = useState(true);
    const [running, setRunning] = useState(false);
    const [entries, setEntries] = useState<SrtEntry[]>([]);
    const [version, setVersion] = useState(0);
    const switchMember = (auth: TeamSession) => {
        const current = getTeamCanvasSession();
        if (current) endTeamCanvasSession(current);
        const next = startTeamCanvasSession(auth, fixture.canvasId);
        setWorkspaceStorageScope(next.scope, { persist: false });
        setEntries([]);
        setVersion((value) => value + 1);
    };
    return <App>
        <button onClick={() => setOpen((value) => !value)}>{open ? "关闭字幕" : "打开字幕"}</button>
        <button onClick={() => switchMember(fixture.other)}>切换成员</button>
        <button onClick={() => switchMember(fixture.editor)}>恢复成员</button>
        <button onClick={() => switchMember(fixture.editor)}>同成员重登</button>
        <button onClick={() => { const scope = getActiveUserScope(); setActiveUserScope(`${scope}-other`, { persist: false }); setActiveUserScope(scope, { persist: false }); }}>切换作用域再返回</button>
        <button onClick={() => setEntries([])}>清空结果</button>
        <button onClick={() => useCanvasStore.setState((state) => ({ projects: state.projects.map((project) => ({ ...project, nodes: project.nodes.map((item) => ({ ...item, title: "画布已变化" })) })) }))}>修改画布</button>
        <button onClick={() => useCanvasStore.setState((state) => ({ projects: state.projects.map((project) => ({ ...project, nodes: project.nodes.map((item) => ({ ...item, title: "测试音频" })) })) }))}>恢复画布</button>
        <output data-testid="entries">{JSON.stringify(entries)}</output>
        <output data-testid="running">{String(running)}</output>
        {showDialog ? <CanvasSubtitleDialog key={version} node={node} open={open} projectId={fixture.canvasId} config={defaultConfig} onClose={() => setOpen(false)} onSave={(_id, patch) => setEntries(patch.subtitleEntries || [])} /> : open && <CanvasTranscriptionControls key={version} projectId={fixture.canvasId} nodeId={fixture.nodeId} resourceId={fixture.resourceId} disabled={running} onRunningChange={setRunning} onResult={setEntries} />}
    </App>;
}

createRoot(document.getElementById("root")!).render(<FixtureApp />);
