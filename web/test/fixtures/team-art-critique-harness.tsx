import { createRoot } from "react-dom/client";
import { App } from "antd";
import { AiArtCritiqueModal } from "@/components/canvas/art-critique/ai-art-critique-modal";
import { ART_CRITIQUE_NODE_TYPE, artCritiqueSourceFingerprint } from "@/lib/art-critique/contracts";
import { setActiveUserScope } from "@/lib/user-scope";
import { startTeamCanvasSession } from "@/services/team-canvas-session";
import { createModelChannel, defaultConfig, useConfigStore } from "@/stores/use-config-store";
import { usePluginStore } from "@/stores/use-plugin-store";
import { recordCanvasDocumentBase, useCanvasStore, type CanvasProject } from "@/stores/canvas/use-canvas-store";
import { useUserStore } from "@/stores/use-user-store";
import { CanvasNodeType, type CanvasNodeData } from "@/types/canvas";
import "@/styles/globals.css";

const params = new URLSearchParams(location.search);
setActiveUserScope("synthetic-critique", { persist: false });
useUserStore.setState((state) => ({ ...state, features: { ...state.features, customChannelsEnabled: true } }));
const channel = createModelChannel({ id: "fixture", name: "Fixture", baseUrl: location.origin + "/upstream", apiKey: "fixture", interfaceType: "chat-completion", models: ["vision"] });
useConfigStore.getState().replaceConfig({ ...defaultConfig, channels: [channel], model: "fixture::vision", textModel: "fixture::vision", textModels: ["fixture::vision"], models: ["fixture::vision"] });
usePluginStore.getState().setRuntimeStatuses({ "ai-art-critique": "enabled" });
const session = params.has("active") ? startTeamCanvasSession({ session: "fixture", member: { id: "member", teamId: "team", login: "fixture", displayName: "测试", role: "editor", active: true } }, "canvas") : undefined;
if (session) setActiveUserScope(session.scope, { persist: false });

const image: CanvasNodeData = { id: "image", type: CanvasNodeType.Image, title: "测试图片", position: { x: 0, y: 0 }, width: 320, height: 200, metadata: { storageKey: "resource:fixture-image" } };
const fingerprint = artCritiqueSourceFingerprint(image);
const node: CanvasNodeData = { id: "critique", type: ART_CRITIQUE_NODE_TYPE, title: "批改", position: { x: 0, y: 0 }, width: 560, height: 420, metadata: params.has("prior") ? { artCritique: { schemaVersion: 1, status: "failed", executionRunId: "previous-run", lastRunModel: "fixture::vision", sourceFingerprint: fingerprint, report: { schemaVersion: 1, summary: "既有批改报告", strengths: [], issues: [], sourceFingerprint: fingerprint, createdAt: "2026-01-01T00:00:00Z" } } } : {} };
if (session) {
    const project: CanvasProject = { id: "canvas", revision: 1, title: "合成画布", createdAt: "2026-01-01", updatedAt: "2026-01-01", nodes: [image, node], connections: [{ id: "edge", fromNodeId: "image", toNodeId: "critique" }], chatSessions: [], activeChatId: null, backgroundMode: "dots", showImageInfo: false, viewport: { x: 0, y: 0, k: 1 }, directorScenes: [] };
    useCanvasStore.setState({ projects: [project] });
    recordCanvasDocumentBase(project, session.scope);
}
const state = { updates: 0, running: 0 };
Object.assign(window, { __critiqueFixture: state });
createRoot(document.getElementById("root")!).render(<App><AiArtCritiqueModal canvasId="canvas" onCheckpoint={async () => { if (session) throw new Error("团队批改不应写入个人画布"); }} node={node} upstreamNodes={[image]} open onClose={() => {}} startRequestId={params.has("auto") ? "start" : undefined} onUpdateState={() => { state.updates++; }} onRunningChange={() => { state.running++; }} /></App>);
