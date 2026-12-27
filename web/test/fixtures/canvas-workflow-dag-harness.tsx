import { App } from "antd";
import { useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { ReusableWorkflowNode } from "@/components/canvas/nodes/reusable-workflow-node";
import { createWorkflowInstance } from "@/lib/canvas/reusable-workflow-instance";
import { useCanvasWorkflowInstances } from "@/pages/canvas/use-canvas-workflow-instances";
import type { CanvasConnection, CanvasNodeData } from "@/types/canvas";

function Fixture() {
    const [nodes, setNodes] = useState<CanvasNodeData[]>(() => {
        const saved = sessionStorage.getItem("fixture-intent");
        if (saved) return JSON.parse(saved);
        return createWorkflowInstance({
            id: "template", revision: 1, name: "本地测试", description: "", createdAt: "", updatedAt: "",
            definition: { version: 1, nodes: [{ id: "scene", title: "镜头", role: "operation", operationId: "generate.image", operationVersion: 1, mediaType: "image" }], edges: [], outputNodeIds: ["scene"] },
        }, { x: 0, y: 0 }).nodes;
    });
    const nodesRef = useRef(nodes);
    nodesRef.current = nodes;
    const connectionsRef = useRef<CanvasConnection[]>([]);
    const [error, setError] = useState("");
    const actions = useCanvasWorkflowInstances({
        canvasId:"test", nodes, nodesRef, setNodes, connectionsRef, setConnections: () => {}, readOnly:false,
        getCanvasCenter: () => ({ x: 0, y: 0 }), focusNode: () => {}, onError: setError,
        persist: async () => { sessionStorage.setItem("fixture-intent", JSON.stringify(nodesRef.current)); return true; },
    });
    return <>
        <ReusableWorkflowNode node={nodes.find(n => n.metadata?.reusableWorkflow)!} nodes={nodes} readOnly={false}
            onAction={actions.action} onValue={actions.setValue} onUploadBusy={actions.uploadBusy} onError={setError} />
        <output>{error}</output>
    </>;
}

createRoot(document.getElementById("root")!).render(<App><Fixture /></App>);
