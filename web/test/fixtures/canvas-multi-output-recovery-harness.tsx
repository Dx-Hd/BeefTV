import { useCallback, useEffect, useRef, useState, type Dispatch, type SetStateAction } from "react";
import { createRoot } from "react-dom/client";
import { App } from "antd";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { useCanvasGeneration } from "@/pages/canvas/use-canvas-generation";
import { resetInterruptedGeneration } from "@/lib/canvas/canvas-project-generation";
import { useCanvasStore } from "@/stores/canvas/use-canvas-store";
import type { CanvasNodeData } from "@/types/canvas";
import type { GenerationTask } from "@/services/api/task-center";

const projectId = "canvas-a";
const now = "2026-12-22T00:00:00Z";
await useCanvasStore.persist.rehydrate();
useCanvasStore.setState({ projects: [{ id:projectId, title:projectId, nodes:[], connections:[], chatSessions:[], activeChatId:null,
    viewport:{x:0,y:0,k:1},createdAt:now,updatedAt:now }] });

function Harness() {
    const [nodes, edit] = useState<CanvasNodeData[]>([]);
    const nodesRef = useRef(nodes);
    const setNodes = useCallback<Dispatch<SetStateAction<CanvasNodeData[]>>>(value => {
        if (typeof value === "function") return edit(current => (nodesRef.current = value(current)));
        nodesRef.current = value;
        edit(value);
    }, []);
    const readLiveCanvasContent = useCallback(() => ({nodes:nodesRef.current, connections:[],chatSessions:[],activeChatId:null}), []);
    const generation = useCanvasGeneration({projectId, projectLoaded:true,nodes,nodesRef,setNodes,readLiveCanvasContent});
    useEffect(() => {
        useCanvasStore.getState().updateProject(projectId,{nodes});
    },[nodes]);
    useEffect(() => {
        Object.assign(window, { candidateHarness: {
            remoteLoad(items:CanvasNodeData[]) {
                setNodes(resetInterruptedGeneration([...nodesRef.current.filter(n => !items.some(m => m.id === n.id)), ...items]));
            },
            refreshMerge(items:CanvasNodeData[]) { setNodes(items); },
            regenerate(id:string) { generation.startGenerationRequest(id,id,id,new AbortController()); },
            retrieve(task:GenerationTask) {return generation.retrieveTaskResult(task);},
            snapshot() { return {nodes:nodesRef.current}; },
        } });
    },[generation,setNodes]);
    return null;
}
createRoot(document.getElementById("root")!).render(<QueryClientProvider client={new QueryClient()}><App><Harness /></App></QueryClientProvider>);
