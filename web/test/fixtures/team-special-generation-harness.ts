import { acquireTeamDrawingOperation } from "@/lib/canvas/canvas-drawing-guard";
import { DRAWING_DOCUMENTS_STORE_NAME, localForageInstance } from "@/lib/localforage-storage";
import { mediaConversionSourceFingerprint } from "@/lib/media-conversion/contracts";
import { getActiveUserScope, setActiveUserScope } from "@/lib/user-scope";
import { executeTeamCanvasGeneration } from "@/pages/canvas/team-canvas-generation-executor";
import { saveTeamCanvas, teamCanvas, teamMemberMe } from "@/services/api/team-member";
import { teamCanvasGeneration } from "@/services/team-canvas-generation";
import { loadTeamCanvasCatalog, teamCanvasCatalog } from "@/services/team-canvas-models";
import { startTeamCanvasSession } from "@/services/team-canvas-session";
import { teamCanvasModelConfig } from "@/stores/use-config-store";
import type { CanvasConnection, CanvasNodeData } from "@/types/canvas";

const receipt = { error: "", done: false, confirming: false, submitted: false, result: "", locked: "" };
let confirmResult: ((value: boolean) => void) | undefined;
let releaseDrawing: (() => void) | undefined;
let nodesRef: { current: CanvasNodeData[] }, connectionsRef: { current: CanvasConnection[] };
let start: () => void;

async function init(token: string, canvasId: string) {
    const member = await teamMemberMe(token);
    const session = startTeamCanvasSession({ session: token, member }, canvasId);
    setActiveUserScope(session.scope, { persist: false });
    await loadTeamCanvasCatalog(session);
    const config = teamCanvasModelConfig(teamCanvasCatalog(session));
    const initial = await teamCanvas(token, canvasId);
    let revision = initial.revision!;
    nodesRef = { current: structuredClone(initial.nodes!) };
    connectionsRef = { current: structuredClone(initial.connections!) };
    const source = nodesRef.current.find((node) => node.id === "source")!;
    const conversion = nodesRef.current.find((node) => node.id === "conversion")!;
    source.metadata = { ...source.metadata, content: "blob:http://fixture/preview" };
    conversion.metadata = { ...conversion.metadata, mediaConversion: { ...conversion.metadata!.mediaConversion!, sourceFingerprint: mediaConversionSourceFingerprint(source) } };
    const ports = {
        generate: teamCanvasGeneration.generate,
        persist: async (_id: string, patch: { nodes: CanvasNodeData[]; connections: CanvasConnection[] }) => {
            const response = await saveTeamCanvas(token, canvasId, revision, { title: "派生引用测试", nodes: patch.nodes, connections: patch.connections });
            revision = response.document.revision!;
        },
        project: () => ({ revision }),
        sync: async () => {},
    };
    start = () => {
        receipt.error = ""; receipt.done = false; receipt.confirming = false;
        void executeTeamCanvasGeneration({ session, nodeId: "target", mode: "video", prompt: "合成测试", config, nodesRef, connectionsRef, setNodes: () => {}, setConnections: () => {}, signal: new AbortController().signal,
            confirm: async () => { receipt.confirming = true; return new Promise<boolean>((resolve) => { confirmResult = resolve; }); },
        }, ports).then((result) => { receipt.submitted = result.submitted; receipt.result = JSON.stringify(result); }).catch((error) => { receipt.error = error instanceof Error ? error.message : String(error); }).finally(() => { receipt.done = true; });
    };
}

Object.assign(window, { specialGeneration: {
    init, receipt,
    start: () => start(),
    confirm: (value: boolean) => { confirmResult?.(value); confirmResult = undefined; },
    holdDrawing: async () => { releaseDrawing = await acquireTeamDrawingOperation("fixture-canvas"); },
    releaseDrawing: () => { releaseDrawing?.(); releaseDrawing = undefined; },
    tryDrawing: async () => { try { const release = await acquireTeamDrawingOperation("fixture-canvas"); release(); receipt.locked = "unexpected success"; } catch (error) { receipt.locked = (error as Error).message; } },
    setDraft: async (dirty: boolean) => { const store = localForageInstance(DRAWING_DOCUMENTS_STORE_NAME); const key = `${getActiveUserScope()}:fixture-canvas:fixture-drawing`; if (dirty) await store.setItem(key, { version: 3, draft: { document: {}, generation: 1 } }); else await store.removeItem(key); },
    sourceFingerprint: () => ({ source: nodesRef.current.find((node) => node.id === "source")?.metadata?.content, fingerprint: nodesRef.current.find((node) => node.id === "conversion")?.metadata?.mediaConversion?.sourceFingerprint }),
} });
