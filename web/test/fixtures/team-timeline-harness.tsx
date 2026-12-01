import { App } from "antd";
import { createRoot } from "react-dom/client";
import { CanvasTimelineDialog } from "../../src/components/canvas/canvas-timeline-dialog";
import { CanvasTimelineReadOnlyDialog } from "../../src/components/canvas/canvas-timeline-readonly-dialog";
import { exportTimelineToMp4, saveTimelineExportBlob } from "../../src/lib/timeline/timeline-export";
import { endTeamCanvasSession, getTeamCanvasSession, startTeamCanvasSession } from "../../src/services/team-canvas-session";
import type { TeamRole } from "../../src/services/api/team";
import type { CanvasNodeData } from "../../src/types/canvas";
import type { TimelineProject } from "../../src/types/timeline";

const params = new URLSearchParams(location.search);
const role = (params.get("role") || "editor") as TeamRole;
const team = params.get("team") !== "0";
const invalid = params.has("invalid");
const auth = (value: TeamRole, token = "fixture-token") => ({ session: token, member: { id: "member", teamId: "team", login: "fixture", displayName: "测试", role: value, active: true, createdAt: "" } });
if (team && !params.has("unready")) startTeamCanvasSession(auth(role), "canvas");
const node = { id: "v", type: "video", title: "团队成片", metadata: {}, position: { x: 0, y: 0 }, width: 320, height: 180 } as CanvasNodeData;
const source = { nodeId: "v", fileName: "input-0.mp4", durationMs: 1000, storageKey: team ? (invalid ? "local:unconfirmed" : "resource:fixture") : undefined, url: team ? (invalid ? "https://invalid.example/foreign.mp4" : "/api/resources/fixture/file") : "data:video/mp4;base64,AQ==" };
const timeline: TimelineProject = { version: 2, durationMs: 1000, tracks: [{ id: "video", kind: "video", label: "视频", order: 0 }], clips: [{ id: "v", nodeId: "v", trackId: "video", kind: "video", startMs: 0, durationMs: 1000, directMedia: { id: "v", kind: "video", title: "素材", storageKey: source.storageKey, url: source.url } }] };
const receipt = { created: 0, nativeSaved: 0, output: 0, error: "", done: false, workers: 0, terminated: 0, commands: 0, gate: "", reached: false, release: undefined as (() => void) | undefined };
const root = createRoot(document.getElementById("root")!);
Object.assign(window, { teamTimeline: {
    receipt,
    switchSession: () => { const current = getTeamCanvasSession(); if (current) endTeamCanvasSession(current); startTeamCanvasSession(auth(role, "replacement-token"), "canvas-2"); },
    gate: (phase: string) => { receipt.gate = phase; receipt.reached = false; },
    release: () => { receipt.release?.(); receipt.release = undefined; receipt.gate = ""; },
    native: () => { (window as any).go = { main: { DesktopApp: { SaveOwnedArtifact: async () => { receipt.nativeSaved++; return true; } } } }; },
    saveLarge: async () => { receipt.error = ""; try { const saved = await saveTimelineExportBlob("large.mp4", new Blob([new Uint8Array(100 * 1024 * 1024)]), getTeamCanvasSession()); if (saved === "saved") receipt.output++; } catch (error) { receipt.error = (error as Error).message; } },
    saveSwitch: async () => {
        const original = getTeamCanvasSession();
        const blob = new Blob(["fake"]);
        Object.defineProperty(blob, "arrayBuffer", { value: async () => { receipt.reached = true; await new Promise<void>((resolve) => { receipt.release = resolve; }); return new Uint8Array([1]).buffer; } });
        try { await saveTimelineExportBlob("video.mp4", blob, original); } catch (error) { receipt.error = (error as Error).message; }
        receipt.done = true;
    },
    run: async () => { receipt.error = ""; receipt.done = false; try { receipt.output = (await exportTimelineToMp4(timeline, [source])).size; } catch (error) { receipt.error = (error as Error).message; } receipt.done = true; },
} });
if (params.has("readonly")) root.render(<App><CanvasTimelineReadOnlyDialog open title="团队成片" nodes={[]} timeline={timeline} onClose={() => root.unmount()} /></App>);
else if (params.has("ui")) root.render(<App><CanvasTimelineDialog node={node} nodes={[]} timeline={timeline} open onClose={() => root.unmount()} onSave={() => {}} onSaveSubtitles={() => {}} onUploadLocalFiles={async () => []} onCreateAssembledNode={async () => { receipt.created++; return node; }} /></App>);
