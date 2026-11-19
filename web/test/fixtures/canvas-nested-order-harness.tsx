import { createRoot } from "react-dom/client";

import "../../src/styles/globals.css";
import { CanvasNodeType, type CanvasNodeData } from "../../src/types/canvas";
import { NestedInteractionHarness } from "./team-canvas-nested-interaction-harness";

const nodes: CanvasNodeData[] = [
    { id: "text", type: CanvasNodeType.Text, title: "文本", parentId: "group", position: { x: 150, y: 180 }, width: 100, height: 100 },
    { id: "group", type: CanvasNodeType.Frame, title: "内层", parentId: "outer", position: { x: 130, y: 130 }, width: 300, height: 200 },
    { id: "outer", type: CanvasNodeType.Frame, title: "外层", position: { x: 50, y: 50 }, width: 600, height: 500 },
];

createRoot(document.getElementById("root")!).render(<NestedInteractionHarness initialNodes={nodes} />);
