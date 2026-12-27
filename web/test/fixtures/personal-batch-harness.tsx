import { useCallback, useEffect, useRef, useState, type Dispatch, type SetStateAction } from "react";
import { createRoot } from "react-dom/client";
import { App } from "antd";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";

import { useCanvasGeneration } from "@/pages/canvas/use-canvas-generation";
import { useCanvasGenerationExecutor } from "@/pages/canvas/use-canvas-generation-executor";
import { useCanvasGenerationBatches } from "@/pages/canvas/use-canvas-generation-batches";
import { useCanvasStore } from "@/stores/canvas/use-canvas-store";
import { createCanvasPageUiStore } from "@/stores/canvas/use-canvas-page-ui-store";
import { createModelChannel, defaultConfig, useConfigStore } from "@/stores/use-config-store";
import { useUserStore } from "@/stores/use-user-store";
import { setWorkspaceCapabilitySnapshot } from "@/services/workspace-mode";
import { canvasNodeFailureView } from "@/lib/canvas/canvas-node-failure-view";
import { unsubmittedBatchTarget } from "@/pages/canvas/canvas-personal-batch";
import { resetInterruptedGeneration } from "@/lib/canvas/canvas-project-generation";
import { createLocalCanvasProject, openLocalCanvasProjectFromBackend, persistCanvasDocument } from "@/services/local-workspace-repository";
import { CanvasNodeType, type CanvasNodeData, type CanvasConnection, type CanvasProject } from "@/types/canvas";

const params = new URLSearchParams(location.search);
const origin = params.get("upstream")!;
if (!/^http:\/\/127\.0\.0\.1:\d+\/v1$/.test(origin)) throw new Error("需要隔离的模型模拟服务");
const count = Number(params.get("count"));
const channel = createModelChannel({ id: "local-qa", name: "回环测试", apiKey: "fixture-local-only", baseUrl: origin, interfaceType: "openai-image", models: ["fixture-image"] });
const model = "local-qa::fixture-image";
const ui = createCanvasPageUiStore();
const client = new QueryClient({defaultOptions:{ queries: { retry: false } }});

async function start() {
    await useCanvasStore.persist.rehydrate();
    setWorkspaceCapabilitySnapshot({ contractVersion: 1, profile: "local", capabilities: { providerCalls: true, localAssets: true, canvasDelta: true, canvasBatches: true, backendResources: true } });
    useConfigStore.setState({ config: { ...defaultConfig, channels: [channel], model, imageModel: model, count: "1" } });
    useUserStore.setState(state => ({ features: { ...state.features, customChannelsEnabled: true }, runtimeLimits: { ...state.runtimeLimits, activeTaskLimit: 3 } }));
    let projectId = params.get("project");
    if (projectId) {
        await openLocalCanvasProjectFromBackend(projectId);
    } else {
        const nodes: CanvasNodeData[] = [{ id: "board", type: CanvasNodeType.Script, title: "分镜", width: 420, height: 360, position: { x: 0, y: 0 }, metadata: {} }];
        const connections: CanvasConnection[] = [];
        for (let i=0; i<count; i++) {
            const prompt = `shot ${i} at the lake`;
            nodes.push({ id: "shot-"+i, type: CanvasNodeType.Image, title: prompt, width: 320, height: 180, position: { x: 500, y: i*230 },
                metadata: { model, status: "idle", composerContent: prompt, prompt, size: "1:1" } });
            connections.push({ id: "edge-"+i, fromNodeId: "board", toNodeId: "shot-"+i, relation: "storyboard-output", storyboardRowId: String(i) });
        }
        projectId = (await createLocalCanvasProject("测试", undefined, { nodes, connections })).id;
    }
    const doc = useCanvasStore.getState().openProject(projectId);
    if (!doc) throw new Error("没有找到画布");
    createRoot(document.getElementById("root")!).render(<App><QueryClientProvider client={client}><Harness project={doc} /></QueryClientProvider></App>);
}
function Harness({project}: {project:CanvasProject}) {
    const projectId = project.id;
    const [nodes, update] = useState(() => resetInterruptedGeneration(project.nodes));
    const nodesRef = useRef(nodes);
    const [connections, setConnections] = useState(project.connections);
    const connectionsRef = useRef(connections);
    connectionsRef.current = connections;
    const setNodes = useCallback<Dispatch<SetStateAction<CanvasNodeData[]>>>(value => {
        if (typeof value === "function") return update(current => (nodesRef.current = value(current)));
        nodesRef.current = value;
        update(value);
    }, []);
    const readLiveCanvasContent = useCallback(() => ({ nodes: nodesRef.current, connections: connectionsRef.current, chatSessions: [], activeChatId: undefined }), []);
    const { startGenerationRequest, finishGenerationRequest, bindGenerationTask, applyGenerationTaskResult, setRunningNodeId } = useCanvasGeneration({
        projectId, projectLoaded: true, nodes, nodesRef, setNodes, readLiveCanvasContent,
    });
    const handleGenerateNode = useCanvasGenerationExecutor({
        pageUi: ui, projectId, addedSkills: [], assets: [], nodesRef, connectionsRef, setNodes, setConnections, setRunningNodeId,
        startGenerationRequest, finishGenerationRequest, bindGenerationTask, applyGenerationTaskResult,
    });
    const actions = useCanvasGenerationBatches({projectId, projectLoaded: true, nodes, nodesRef, setNodes, handleGenerateNode, bindGenerationTask, applyGenerationTaskResult});
    useEffect(() => {
        useCanvasStore.getState().updateProject(projectId, { nodes, connections });
    }, [projectId, nodes, connections]);
    const batch = nodes.find(n => n.id === "board")?.metadata?.generationBatches?.at(-1);
    const media = nodes.filter(n => n.metadata?.storageKey && n.metadata?.status === "success").length;
    const problems = nodes.map(n => n.metadata?.errorDetails || n.metadata?.generationPreflightError).filter(Boolean).slice(0, 2);
    return <>
        <output data-qa="state">{JSON.stringify({ projectId, media, problems, connections:connections.length, batch:batch?.id,
            server: batch?.server, status:batch?.status,
            failedStates: batch?.items.filter(i=>i.status==="failed").slice(0,2).map(i=>{
                const target = nodes.find(n=>n.id===i.nodeId);
                const meta = target?.metadata;
                const view = target ? canvasNodeFailureView(target) : undefined;
                return { node:i.nodeId, status:meta?.status, taskStatus:meta?.taskStatus, state:meta?.generationSubmissionState,
                    taskMatch:i.taskId===meta?.taskId, taskBound:Boolean(i.taskId), batchMatch:batch.id===meta?.taskBatchId,
                    unsent:unsubmittedBatchTarget(batch,i,target), shared:meta?.isBatchRoot, uncertain:i.submissionUncertain,
                    blocked:view?.regenerateBlocked, confirm:view?.regenerateConfirm, hasMedia:!!(meta?.content||meta?.storageKey),
                    opMatch:meta?.taskClientOperationId===`batch:${batch.id}:${i.id}:${i.retryCount}`,
                    code:meta?.taskErrorCode, reason:meta?.taskOutcome?.reason, disposition:meta?.taskOutcome?.regenerate };
            }), accepted:batch?.items.filter(i => i.taskId).length, failed:batch?.items.filter(i => i.status === "failed").length })}</output>
        <button onClick={() => actions.enqueueGenerationBatch("board", "storyboard_image", nodes.slice(1).map((n,i) => ({ rowId: String(i), nodeId: n.id })), { concurrency: 2 })}>开始批次</button>
        <button onClick={() => batch && actions.toggleBatchPause("board", batch.id)}>暂停或继续</button>
        <button onClick={() => batch && actions.retryFailedBatchItems("board", batch.id)}>重试失败项</button>
        <button onClick={async () => {
            delete document.body.dataset.saved;
            await persistCanvasDocument(projectId, readLiveCanvasContent());
            document.body.dataset.saved = "yes";
        }}>保存</button>
    </>;
}
void start().catch(error => {document.body.textContent=String(error);throw error});
